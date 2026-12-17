//! Active/standby controller fencing.
//!
//! Exactly one controller may serve a replicated database. The database row
//! [`ACTIVE_KEY`] names the active node and a monotonically increasing epoch.
//! A standby restored from the replica refuses to start until an operator runs
//! `vpn-server promote`, which bumps the epoch. A former primary that comes
//! back with its stale database learns from its peers that a higher epoch is
//! active and refuses to serve (or exits if it was already running). Gateway
//! agents and clients carry the epoch so they never follow a stale primary.
//!
//! Without `VPN_CONTROLLER_NODE_ID` none of this is active and the server
//! behaves exactly as a single controller.

use std::time::Duration;

use anyhow::{bail, ensure, Context};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

pub const ACTIVE_KEY: &str = "controller_active_v1";
/// Comma-separated public control origins, advertised on every API response.
pub const URLS_HEADER: &str = "x-vpn-control-urls";
pub const EPOCH_HEADER: &str = "x-vpn-controller-epoch";
pub const STATUS_PATH: &str = "/api/v1/controller/status";
const PEER_TIMEOUT: Duration = Duration::from_secs(3);
const WATCH_INTERVAL: Duration = Duration::from_secs(10);
const MAX_URLS: usize = 8;
/// Exit status of a controller that is not (or no longer) the active one.
pub const EXIT_NOT_ACTIVE: i32 = 75;

#[derive(Debug, Clone)]
pub struct HaConfig {
    pub node_id: String,
    /// Other controllers' origins, checked for a newer active epoch.
    pub peers: Vec<String>,
    /// Public control origins clients may fail over to (this node included).
    pub control_urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRecord {
    pub node_id: String,
    pub epoch: u64,
    pub since: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub node_id: String,
    pub epoch: u64,
    pub active: bool,
}

fn valid_node_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Parse a comma-separated list of HTTP(S) origins (no path, query or credentials).
pub fn parse_origins(raw: &str) -> anyhow::Result<Vec<String>> {
    let mut origins = Vec::new();
    for item in raw
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let url = reqwest::Url::parse(item).with_context(|| format!("控制地址无效：{item}"))?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "控制地址必须是不含路径的 HTTP/HTTPS 源地址：{item}"
        );
        let origin = url.as_str().trim_end_matches('/').to_owned();
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    ensure!(origins.len() <= MAX_URLS, "控制地址最多 {MAX_URLS} 个");
    Ok(origins)
}

impl HaConfig {
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let Ok(node_id) = std::env::var("VPN_CONTROLLER_NODE_ID") else {
            return Ok(None);
        };
        ensure!(
            valid_node_id(&node_id),
            "VPN_CONTROLLER_NODE_ID 只能包含字母、数字和短横线，最多 32 字节"
        );
        let peers = parse_origins(&std::env::var("VPN_CONTROLLER_PEERS").unwrap_or_default())
            .context("VPN_CONTROLLER_PEERS 无效")?;
        let control_urls = parse_origins(&std::env::var("VPN_CONTROL_URLS").unwrap_or_default())
            .context("VPN_CONTROL_URLS 无效")?;
        Ok(Some(Self {
            node_id,
            peers,
            control_urls,
        }))
    }
}

pub async fn load(pool: &SqlitePool) -> anyhow::Result<Option<ActiveRecord>> {
    let raw: Option<String> = sqlx::query_scalar("SELECT value FROM system_config WHERE key=?")
        .bind(ACTIVE_KEY)
        .fetch_optional(pool)
        .await?;
    raw.map(|json| serde_json::from_str(&json).context("活动控制器记录已损坏"))
        .transpose()
}

async fn store(pool: &SqlitePool, record: &ActiveRecord) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO system_config(key,value,updated_at) VALUES(?,?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at")
        .bind(ACTIVE_KEY)
        .bind(serde_json::to_string(record)?)
        .bind(record.since)
        .execute(pool)
        .await?;
    Ok(())
}

/// Connection options for the controller database (single or replicated).
/// Litestream ships the WAL, so a replicated database must be in WAL mode; a
/// single controller benefits too: readers no longer block the once-a-second
/// gateway syncs and heartbeats, and `synchronous=NORMAL` is crash-safe in WAL
/// mode while avoiding an fsync per commit. WAL is persistent: an existing
/// rollback-journal database is converted on first open.
pub fn database_options(url: &str) -> anyhow::Result<sqlx::sqlite::SqliteConnectOptions> {
    use std::str::FromStr;
    Ok(sqlx::sqlite::SqliteConnectOptions::from_str(url)
        .with_context(|| format!("数据库地址无效：{url}"))?
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5)))
}

/// Reachable peers' status. Unreachable peers are skipped: with manual
/// promotion the operator is responsible for stopping a failed primary.
pub trait PeerProbe {
    fn status(&self, origin: &str) -> impl std::future::Future<Output = Option<Status>> + Send;
}

pub struct HttpPeers {
    client: reqwest::Client,
}

impl HttpPeers {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .use_rustls_tls()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(PEER_TIMEOUT)
                .build()?,
        })
    }
}

impl PeerProbe for HttpPeers {
    async fn status(&self, origin: &str) -> Option<Status> {
        let response = self
            .client
            .get(format!("{origin}{STATUS_PATH}"))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        response.json().await.ok()
    }
}

/// The highest-epoch active peer other than this node, if any.
async fn newest_active_peer(config: &HaConfig, probe: &impl PeerProbe) -> Option<Status> {
    let mut newest: Option<Status> = None;
    for origin in &config.peers {
        if let Some(status) = probe.status(origin).await {
            if status.active
                && status.node_id != config.node_id
                && newest.as_ref().is_none_or(|best| status.epoch > best.epoch)
            {
                newest = Some(status);
            }
        }
    }
    newest
}

/// Called before the controller serves anything.
pub async fn claim(
    pool: &SqlitePool,
    config: &HaConfig,
    probe: &impl PeerProbe,
) -> anyhow::Result<ActiveRecord> {
    let record = match load(pool).await? {
        None => {
            // First HA start on an existing single controller: it becomes epoch 1.
            let record = ActiveRecord {
                node_id: config.node_id.clone(),
                epoch: 1,
                since: chrono::Utc::now().timestamp_millis(),
            };
            store(pool, &record).await?;
            record
        }
        Some(record) if record.node_id == config.node_id => record,
        Some(record) => bail!(
            "本机 {} 不是活动控制器（数据库记录的活动节点为 {}，代际 {}）。确认原主已停止后，在本机执行 `vpn-server promote` 再启动",
            config.node_id,
            record.node_id,
            record.epoch
        ),
    };
    if let Some(peer) = newest_active_peer(config, probe).await {
        ensure!(
            peer.epoch < record.epoch,
            "控制器 {} 已以代际 {} 接管服务（本机代际 {}），拒绝启动以避免双主",
            peer.node_id,
            peer.epoch,
            record.epoch
        );
    }
    Ok(record)
}

/// `vpn-server promote`: make this node the active controller.
pub async fn promote(
    pool: &SqlitePool,
    config: &HaConfig,
    probe: &impl PeerProbe,
    force: bool,
) -> anyhow::Result<ActiveRecord> {
    if let Some(peer) = newest_active_peer(config, probe).await {
        ensure!(
            force,
            "控制器 {} 仍在以代际 {} 服务。先停止它；确认无法停止且已隔离时才可加 --force",
            peer.node_id,
            peer.epoch
        );
    }
    let previous = load(pool).await?;
    let epoch = previous
        .as_ref()
        .map_or(1, |record| record.epoch.saturating_add(1));
    let record = ActiveRecord {
        node_id: config.node_id.clone(),
        epoch,
        since: chrono::Utc::now().timestamp_millis(),
    };
    store(pool, &record).await?;
    Ok(record)
}

/// Returns once a peer reports a newer active epoch than ours.
pub async fn wait_until_superseded(
    config: &HaConfig,
    record: &ActiveRecord,
    probe: &impl PeerProbe,
    interval: Duration,
) -> Status {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Some(peer) = newest_active_peer(config, probe).await {
            if peer.epoch > record.epoch {
                return peer;
            }
        }
    }
}

/// Stop serving as soon as another controller has been promoted past us.
pub fn spawn_watch(config: HaConfig, record: ActiveRecord) {
    if config.peers.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let Ok(probe) = HttpPeers::new() else {
            tracing::error!("无法创建控制器对端探测客户端");
            return;
        };
        let peer = wait_until_superseded(&config, &record, &probe, WATCH_INTERVAL).await;
        tracing::error!(
            node = %config.node_id,
            epoch = record.epoch,
            peer = %peer.node_id,
            peer_epoch = peer.epoch,
            "本控制器已被更高代际接管，立即退出以避免双主"
        );
        std::process::exit(EXIT_NOT_ACTIVE);
    });
}

/// Runtime state shared with request handlers.
pub struct Controller {
    pub config: HaConfig,
    pub record: ActiveRecord,
    urls_header: Option<axum::http::HeaderValue>,
    epoch_header: axum::http::HeaderValue,
}

impl Controller {
    pub fn new(config: HaConfig, record: ActiveRecord) -> Self {
        let urls_header = (!config.control_urls.is_empty())
            .then(|| axum::http::HeaderValue::from_str(&config.control_urls.join(",")).ok())
            .flatten();
        let epoch_header = axum::http::HeaderValue::from(record.epoch);
        Self {
            config,
            record,
            urls_header,
            epoch_header,
        }
    }

    pub fn status(&self) -> Status {
        Status {
            node_id: self.config.node_id.clone(),
            epoch: self.record.epoch,
            active: true,
        }
    }

    pub fn decorate(&self, headers: &mut axum::http::HeaderMap) {
        if let Some(urls) = &self.urls_header {
            headers.insert(URLS_HEADER, urls.clone());
        }
        headers.insert(EPOCH_HEADER, self.epoch_header.clone());
    }
}

/// Node-local overrides for settings that are replicated in the database but
/// differ per controller host (the built-in gateway's public endpoints).
pub fn apply_node_overrides(
    network: &mut vpn_api_types::system::DataPlaneSettings,
) -> anyhow::Result<()> {
    if let Ok(endpoint) = std::env::var("VPN_NODE_VPN_ENDPOINT") {
        ensure!(
            endpoint_like(&endpoint),
            "VPN_NODE_VPN_ENDPOINT 必须是 主机:端口"
        );
        network.vpn.vpn_endpoint = endpoint;
    }
    if let Ok(endpoint) = std::env::var("VPN_NODE_OBFS_ENDPOINT") {
        ensure!(
            endpoint_like(&endpoint),
            "VPN_NODE_OBFS_ENDPOINT 必须是 主机:端口"
        );
        network.obfs.public_endpoint = endpoint;
    }
    Ok(())
}

fn endpoint_like(value: &str) -> bool {
    value.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
            && port.parse::<u16>().is_ok_and(|port| port != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, sync::Mutex};

    #[derive(Default)]
    struct FakePeers(Mutex<HashMap<String, Status>>);

    impl FakePeers {
        fn set(&self, origin: &str, node: &str, epoch: u64) {
            self.0.lock().unwrap().insert(
                origin.into(),
                Status {
                    node_id: node.into(),
                    epoch,
                    active: true,
                },
            );
        }
        fn down(&self, origin: &str) {
            self.0.lock().unwrap().remove(origin);
        }
    }

    impl PeerProbe for FakePeers {
        async fn status(&self, origin: &str) -> Option<Status> {
            self.0.lock().unwrap().get(origin).cloned()
        }
    }

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
        pool
    }

    async fn copy(pool: &SqlitePool) -> SqlitePool {
        // A replica is a byte-for-byte copy of the primary's database.
        let replica = super::tests::pool().await;
        if let Some(record) = load(pool).await.unwrap() {
            store(&replica, &record).await.unwrap();
        }
        replica
    }

    fn node(id: &str, peer: &str) -> HaConfig {
        HaConfig {
            node_id: id.into(),
            peers: vec![peer.into()],
            control_urls: vec![],
        }
    }

    const A: &str = "https://a.example";
    const B: &str = "https://b.example";

    #[tokio::test]
    async fn first_start_claims_epoch_one_and_restart_keeps_it() {
        let pool = pool().await;
        let peers = FakePeers::default();
        let a = node("a", B);
        let record = claim(&pool, &a, &peers).await.unwrap();
        assert_eq!((record.node_id.as_str(), record.epoch), ("a", 1));
        assert_eq!(claim(&pool, &a, &peers).await.unwrap(), record);
    }

    #[tokio::test]
    async fn standby_refuses_until_promoted_and_promotion_requires_a_stopped_primary() {
        let primary_db = pool().await;
        let peers = FakePeers::default();
        let (a, b) = (node("a", B), node("b", A));
        claim(&primary_db, &a, &peers).await.unwrap();
        peers.set(A, "a", 1);

        let standby_db = copy(&primary_db).await;
        let refused = claim(&standby_db, &b, &peers).await.unwrap_err();
        assert!(refused.to_string().contains("promote"), "{refused}");
        let busy = promote(&standby_db, &b, &peers, false).await.unwrap_err();
        assert!(busy.to_string().contains("仍在"), "{busy}");

        peers.down(A);
        let promoted = promote(&standby_db, &b, &peers, false).await.unwrap();
        assert_eq!((promoted.node_id.as_str(), promoted.epoch), ("b", 2));
        assert_eq!(claim(&standby_db, &b, &peers).await.unwrap(), promoted);
    }

    #[tokio::test]
    async fn returning_primary_with_stale_database_refuses_to_serve() {
        let primary_db = pool().await;
        let peers = FakePeers::default();
        let (a, b) = (node("a", B), node("b", A));
        claim(&primary_db, &a, &peers).await.unwrap();
        let standby_db = copy(&primary_db).await;
        let promoted = promote(&standby_db, &b, &peers, false).await.unwrap();
        peers.set(B, "b", promoted.epoch);

        let error = claim(&primary_db, &a, &peers).await.unwrap_err();
        assert!(error.to_string().contains("拒绝启动"), "{error}");
        // A peer that is unreachable cannot fence us: the runbook requires
        // stopping and disabling the old primary before promotion.
        peers.down(B);
        assert!(claim(&primary_db, &a, &peers).await.is_ok());
    }

    #[tokio::test]
    async fn running_primary_notices_it_was_superseded() {
        let primary_db = pool().await;
        let peers = FakePeers::default();
        let a = node("a", B);
        let record = claim(&primary_db, &a, &peers).await.unwrap();
        peers.set(B, "b", 1);
        let watch = wait_until_superseded(&a, &record, &peers, Duration::from_millis(5));
        tokio::pin!(watch);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut watch)
                .await
                .is_err(),
            "an equal epoch is not newer"
        );
        peers.set(B, "b", 2);
        let peer = tokio::time::timeout(Duration::from_secs(5), watch)
            .await
            .unwrap();
        assert_eq!(peer.epoch, 2);
    }

    #[tokio::test]
    async fn replicated_database_is_switched_to_wal() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}?mode=rwc", dir.path().join("vpn.db").display());
        // An existing single-controller database uses the rollback journal.
        let legacy = sqlx::sqlite::SqlitePoolOptions::new()
            .connect(&url)
            .await
            .unwrap();
        sqlx::query("PRAGMA journal_mode=DELETE")
            .execute(&legacy)
            .await
            .unwrap();
        legacy.close().await;

        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(database_options(&url).unwrap())
            .await
            .unwrap();
        pool.close().await;
        let reopened = sqlx::sqlite::SqlitePoolOptions::new()
            .connect(&url)
            .await
            .unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&reopened)
            .await
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn origins_are_validated_and_deduplicated() {
        assert_eq!(
            parse_origins(" https://a.example:8443/ , https://a.example:8443,http://10.0.0.1:8080")
                .unwrap(),
            ["https://a.example:8443", "http://10.0.0.1:8080"]
        );
        assert!(parse_origins("https://a.example/path").is_err());
        assert!(parse_origins("ftp://a.example").is_err());
        assert!(parse_origins("https://u:p@a.example").is_err());
        assert!(parse_origins("").unwrap().is_empty());
    }

    #[test]
    fn decorate_advertises_urls_and_epoch() {
        let controller = Controller::new(
            HaConfig {
                node_id: "a".into(),
                peers: vec![],
                control_urls: vec![A.into(), B.into()],
            },
            ActiveRecord {
                node_id: "a".into(),
                epoch: 3,
                since: 0,
            },
        );
        let mut headers = axum::http::HeaderMap::new();
        controller.decorate(&mut headers);
        assert_eq!(headers[URLS_HEADER], "https://a.example,https://b.example");
        assert_eq!(headers[EPOCH_HEADER], "3");
    }
}
