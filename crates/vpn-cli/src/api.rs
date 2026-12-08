//! Story 4.12: HTTP API 客户端。
//!
//! 用 reqwest 封装服务端 REST API：
//! - `login` / `refresh` / `logout`
//! - `register_peer` / `heartbeat`
//! - `download_config`
//!
//! 统一处理 [`ApiResponse`] 信封解包（code==0 取 data，否则映射为
//! [`CliError::Api`]），access token 过期（code 1002 / HTTP 401）时自动用
//! refresh token 刷新一次并重试请求。
//!
//! 设计上把「信封解包」这一纯逻辑（[`unwrap_envelope`]）从 IO 中剥离，便于单测；
//! 网络层用 `wiremock` 做端到端验证（见 tests/）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::HeaderValue;
use serde::de::DeserializeOwned;
use serde::Serialize;
use vpn_api_types::{
    auth::{
        ChangePasswordRequest, FeishuAuthConfigResponse, FeishuAuthPollRequest,
        FeishuAuthPollResponse, FeishuAuthPollStatus, FeishuAuthStartResponse, LoginRequest,
        LoginResponse, LogoutRequest, RefreshRequest, RefreshResponse,
    },
    group::MyAccessGroupDto,
    peer::{
        PeerHeartbeatRequest, PeerHeartbeatResponse, PeerRegisterRequest, PeerRegisterResponse,
    },
    ApiResponse,
};
use vpn_obfs::ClockOffset;

use crate::cluster::{Candidates, GatewayChoice, GatewayQuality, Selection};
use crate::error::{CliError, CliResult};

/// 纯逻辑：把已反序列化的 [`ApiResponse`] 信封解包为 `data`。
///
/// - `code == 0`：返回 `data`（若 `data` 为 `None` 视为解码错误）。
/// - `code != 0`：映射为 [`CliError::Api`]。
///
/// 该函数不涉及 IO，便于单测错误码映射与成功取值逻辑。
pub fn unwrap_envelope<T>(resp: ApiResponse<T>) -> CliResult<T> {
    if resp.code == 0 {
        resp.data
            .ok_or_else(|| CliError::Decode("成功响应缺少 data 字段".to_string()))
    } else {
        Err(CliError::Api {
            code: resp.code,
            message: resp.message,
        })
    }
}

/// 纯逻辑：把响应文本解析为信封并解包。便于单测「无网络」路径。
///
/// 注意：服务端对「无返回数据」的成功响应（如 logout / heartbeat）会发送
/// `data: null`。对此类响应，若 `code == 0` 且 `data` 为 `None`，则尝试从
/// `null` 反序列化目标类型 `T`（对 `()` / `Option<_>` 成立），从而正确解包
/// 单元类型的成功响应。
pub fn parse_and_unwrap<T: DeserializeOwned>(body: &str) -> CliResult<T> {
    let envelope: ApiResponse<T> = serde_json::from_str(body)?;
    if envelope.code == 0 && envelope.data.is_none() {
        // 成功但无 data：对单元类型从 null 恢复。
        return serde_json::from_value::<T>(serde_json::Value::Null).map_err(|_| {
            CliError::Decode("成功响应缺少 data 字段，且目标类型非单元类型".to_string())
        });
    }
    unwrap_envelope(envelope)
}

/// 已认证会话的 token 状态。
#[derive(Debug, Clone, Default)]
pub struct Tokens {
    /// 当前 access token（Bearer）。
    pub access_token: Option<String>,
    /// refresh token（用于刷新 access token）。
    pub refresh_token: Option<String>,
    /// Conservative refresh deadline derived from the server-provided TTL.
    pub access_refresh_at: Option<Instant>,
}

/// Comma-separated control origins advertised by active/standby controllers.
pub const CONTROL_URLS_HEADER: &str = "x-vpn-control-urls";
/// Generation of the controller that answered; a lower one is a stale primary.
pub const CONTROLLER_EPOCH_HEADER: &str = "x-vpn-controller-epoch";
const MAX_CONTROL_ORIGINS: usize = 8;

/// Persists the control origins a server advertised, so a restarted client
/// can still reach a promoted standby while the configured origin is down.
pub trait ControlUrlStore: Send + Sync {
    fn load(&self, server: &str) -> Vec<String>;
    fn save(&self, server: &str, urls: &[String]);
}

/// The configured origin first, then origins learned from the server.
#[derive(Debug, Default)]
struct Controls {
    origins: Vec<String>,
    active: usize,
    epoch: Option<u64>,
}

/// HTTP API 客户端。
pub struct ApiClient {
    base_url: String,
    controls: Mutex<Controls>,
    control_store: Option<Arc<dyn ControlUrlStore>>,
    http: reqwest::Client,
    tokens: Mutex<Tokens>,
    refresh_lock: tokio::sync::Mutex<()>,
    device_key: Option<HeaderValue>,
    cluster_seen: AtomicBool,
    clock: ClockOffset,
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or_default()
}

/// Install the TLS crypto provider required by this client before any HTTP
/// stack in the process can choose a different rustls provider.
///
/// Desktop applications must call this during process startup, before Tauri
/// plugins are initialized. Calling it again is harmless when AWS-LC is
/// already active, but returns an error if another provider won the global
/// rustls race.
pub fn install_tls_crypto_provider() -> CliResult<()> {
    if let Some(provider) = rustls::crypto::CryptoProvider::get_default() {
        if provider_supports_required_key_exchange(provider) {
            return Ok(());
        }
        return Err(CliError::Other(
            "TLS 密码学后端已被其他组件提前初始化".to_string(),
        ));
    }

    if rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .is_ok()
    {
        return Ok(());
    }

    // Another thread may have installed the same provider between the first
    // `get_default` and `install_default` calls.
    if rustls::crypto::CryptoProvider::get_default()
        .is_some_and(|provider| provider_supports_required_key_exchange(provider))
    {
        Ok(())
    } else {
        Err(CliError::Other("无法初始化 TLS 密码学后端".to_string()))
    }
}

fn provider_supports_required_key_exchange(provider: &rustls::crypto::CryptoProvider) -> bool {
    provider
        .kx_groups
        .iter()
        .any(|group| group.name() == rustls::NamedGroup::X25519MLKEM768)
}

impl ApiClient {
    /// 创建客户端。`base_url` 形如 `https://vpn.example.com`（不含末尾 `/`）。
    pub fn new(base_url: impl Into<String>) -> CliResult<Self> {
        // reqwest 的 `rustls-tls` 默认使用 ring，而部分企业网络会重置不包含
        // X25519MLKEM768 的 TLS ClientHello。vpn-cli 已经通过 WireGuard 依赖
        // aws-lc-rs；在创建首个 HTTP 客户端前将其注册为 rustls provider，
        // 既复用现有密码学后端，也保留 X25519/P-256 等传统回退。
        install_tls_crypto_provider()?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("too many redirects");
                }
                if attempt.previous().first().is_some_and(|origin| {
                    origin.origin() != attempt.url().origin()
                        || !attempt.url().username().is_empty()
                        || attempt.url().password().is_some()
                }) {
                    return attempt.stop();
                }
                attempt.follow()
            }))
            .user_agent(concat!("vpn-cli/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let base_url = normalize_base_url(base_url.into());
        validate_control_origin(&base_url)?;
        if base_url.starts_with("http://") {
            tracing::warn!("HTTP 控制面明文传输账号、令牌和密钥，请仅在可信网络中使用");
        }
        Ok(Self::with_http(base_url, http))
    }

    /// 以给定 reqwest client 构造（便于注入超时配置 / 测试）。
    pub fn with_http(base_url: impl Into<String>, http: reqwest::Client) -> Self {
        let base_url = normalize_base_url(base_url.into());
        Self {
            controls: Mutex::new(Controls {
                origins: vec![base_url.clone()],
                ..Controls::default()
            }),
            control_store: None,
            base_url,
            http,
            tokens: Mutex::new(Tokens::default()),
            refresh_lock: tokio::sync::Mutex::new(()),
            device_key: None,
            cluster_seen: AtomicBool::new(false),
            clock: ClockOffset::new(),
        }
    }

    /// Gateway identity is sent only to the explicitly configured control origin.
    pub fn with_device_key(mut self, key: &str) -> CliResult<Self> {
        let secure = reqwest::Url::parse(&self.base_url).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        });
        if secure {
            if key.len() != 64
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(CliError::Invalid("本机 VPN 设备凭证无效".into()));
            }
            let mut header = HeaderValue::from_str(key)
                .map_err(|_| CliError::Invalid("本机 VPN 设备凭证无效".into()))?;
            header.set_sensitive(true);
            self.device_key = Some(header);
        }
        Ok(self)
    }

    /// 设置已持有的 refresh token（例如从凭证存储恢复后）。
    pub fn set_refresh_token(&self, token: impl Into<String>) {
        let mut tokens = self.tokens.lock().unwrap();
        tokens.refresh_token = Some(token.into());
        tokens.access_token = None;
        tokens.access_refresh_at = None;
    }

    /// 当前 refresh token（用于持久化）。
    pub fn refresh_token(&self) -> Option<String> {
        self.tokens.lock().unwrap().refresh_token.clone()
    }

    /// 当前 access token。
    pub fn access_token(&self) -> Option<String> {
        self.tokens.lock().unwrap().access_token.clone()
    }

    /// Restore and keep persisting the control origins learned for this server.
    pub fn with_control_store(mut self, store: Arc<dyn ControlUrlStore>) -> Self {
        let saved = store.load(&self.base_url);
        self.merge_origins(&saved, false);
        self.control_store = Some(store);
        self
    }

    /// Seed control origins learned earlier (for example by another process).
    pub fn with_control_origins(self, origins: &[String]) -> Self {
        self.merge_origins(origins, false);
        self
    }

    /// Every control origin this client may use, the configured one first.
    pub fn control_origins(&self) -> Vec<String> {
        self.controls.lock().unwrap().origins.clone()
    }

    /// The origin that answered last.
    pub fn active_origin(&self) -> String {
        let controls = self.controls.lock().unwrap();
        controls.origins[controls.active].clone()
    }

    /// Accept only origins with the configured scheme (no HTTPS→HTTP downgrade).
    fn learned_origin(&self, raw: &str) -> Option<String> {
        let origin = normalize_base_url(raw.trim().to_owned());
        let https = self.base_url.starts_with("https://");
        (validate_control_origin(&origin).is_ok()
            && reqwest::Url::parse(&origin).is_ok_and(|url| url.path() == "/")
            && (!https || origin.starts_with("https://")))
        .then_some(origin)
    }

    /// Returns true when the stored list changed.
    fn merge_origins(&self, advertised: &[String], persist: bool) -> bool {
        let learned: Vec<String> = advertised
            .iter()
            .filter_map(|raw| self.learned_origin(raw))
            .collect();
        let changed = {
            let mut controls = self.controls.lock().unwrap();
            let active = controls.origins[controls.active].clone();
            let mut origins = vec![self.base_url.clone()];
            for origin in learned {
                if origins.len() < MAX_CONTROL_ORIGINS && !origins.contains(&origin) {
                    origins.push(origin);
                }
            }
            if origins == controls.origins {
                false
            } else {
                controls.active = origins.iter().position(|o| *o == active).unwrap_or(0);
                controls.origins = origins;
                true
            }
        };
        if changed && persist {
            if let Some(store) = &self.control_store {
                let origins = self.control_origins();
                store.save(&self.base_url, &origins[1..]);
            }
        }
        changed
    }

    fn response_epoch(headers: &reqwest::header::HeaderMap) -> Option<u64> {
        headers
            .get(CONTROLLER_EPOCH_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
    }

    /// Send to the last working origin; on connection failure, a gateway
    /// error from the ingress, or a stale controller, try the other origins.
    /// All origins are trusted equally: they were configured by the user or
    /// advertised by that server over the same authenticated channel.
    async fn send(
        &self,
        build: impl Fn(&str) -> reqwest::RequestBuilder,
    ) -> CliResult<reqwest::Response> {
        let (origins, start) = {
            let controls = self.controls.lock().unwrap();
            (controls.origins.clone(), controls.active)
        };
        let mut unavailable: Option<reqwest::Response> = None;
        let mut failure: Option<CliError> = None;
        for step in 0..origins.len() {
            let index = (start + step) % origins.len();
            match build(&origins[index]).send().await {
                Ok(response) => {
                    let epoch = Self::response_epoch(response.headers());
                    let stale = {
                        let controls = self.controls.lock().unwrap();
                        matches!((controls.epoch, epoch), (Some(seen), Some(got)) if got < seen)
                    };
                    if stale {
                        failure.get_or_insert(CliError::Other("控制面代际过旧，已忽略".into()));
                        continue;
                    }
                    if matches!(response.status().as_u16(), 502..=504) {
                        unavailable.get_or_insert(response);
                        continue;
                    }
                    {
                        let mut controls = self.controls.lock().unwrap();
                        if index < controls.origins.len()
                            && controls.origins[index] == origins[index]
                        {
                            controls.active = index;
                        }
                        if epoch.is_some() {
                            controls.epoch = epoch.max(controls.epoch);
                        }
                    }
                    if index != start {
                        tracing::warn!(from = %origins[start], to = %origins[index], "控制面地址已切换");
                    }
                    if let Some(advertised) = response
                        .headers()
                        .get(CONTROL_URLS_HEADER)
                        .and_then(|value| value.to_str().ok())
                    {
                        let advertised: Vec<String> =
                            advertised.split(',').map(str::to_owned).collect();
                        self.merge_origins(&advertised, true);
                    }
                    return Ok(response);
                }
                Err(error) if error.is_connect() || error.is_timeout() => {
                    failure.get_or_insert(error.into());
                }
                Err(error) => return Err(error.into()),
            }
        }
        match (unavailable, failure) {
            (Some(response), _) => Ok(response),
            (None, Some(error)) => Err(error),
            (None, None) => Err(CliError::Other("没有可用的控制面地址".into())),
        }
    }

    // === 认证 ===

    /// 登录：成功后内部保存 access + refresh token。
    pub async fn login(&self, username: &str, password: &str) -> CliResult<LoginResponse> {
        let req = LoginRequest {
            username: username.to_string(),
            password: password.to_string(),
        };
        let started = Instant::now();
        let resp: LoginResponse = self.post_json_unauthed("/api/v1/auth/login", &req).await?;
        {
            let mut t = self.tokens.lock().unwrap();
            t.access_token = Some(resp.access_token.clone());
            t.refresh_token = Some(resp.refresh_token.clone());
            t.access_refresh_at = Some(refresh_deadline(started, resp.access_expires_in));
        }
        Ok(resp)
    }

    pub async fn feishu_config(&self) -> CliResult<FeishuAuthConfigResponse> {
        let resp = self
            .send(|origin| self.http.get(format!("{origin}/api/v1/auth/feishu/config")))
            .await?;
        parse_and_unwrap(&resp.text().await?)
    }

    pub async fn feishu_start(&self) -> CliResult<FeishuAuthStartResponse> {
        self.post_json_unauthed("/api/v1/auth/feishu/start", &())
            .await
    }

    pub async fn feishu_poll(&self, poll_token: &str) -> CliResult<FeishuAuthPollResponse> {
        let started = Instant::now();
        let response: FeishuAuthPollResponse = self
            .post_json_unauthed(
                "/api/v1/auth/feishu/poll",
                &FeishuAuthPollRequest {
                    poll_token: poll_token.to_string(),
                },
            )
            .await?;
        if matches!(response.status, FeishuAuthPollStatus::Complete) {
            if let Some(login) = &response.login {
                let mut tokens = self.tokens.lock().unwrap();
                tokens.access_token = Some(login.access_token.clone());
                tokens.refresh_token = Some(login.refresh_token.clone());
                tokens.access_refresh_at = Some(refresh_deadline(started, login.access_expires_in));
            }
        }
        Ok(response)
    }

    /// 修改当前登录用户的密码（需已认证）。成功后旧密码立即失效。
    pub async fn change_password(&self, old_password: &str, new_password: &str) -> CliResult<()> {
        let req = ChangePasswordRequest {
            old_password: old_password.to_string(),
            new_password: new_password.to_string(),
        };
        let _: () = self
            .post_json_authed("/api/v1/auth/change-password", &req)
            .await?;
        Ok(())
    }

    /// 用 refresh token 换取新的 access token，并更新内部状态。
    pub async fn refresh(&self) -> CliResult<RefreshResponse> {
        let _guard = self.refresh_lock.lock().await;
        self.refresh_unlocked().await
    }

    async fn refresh_unlocked(&self) -> CliResult<RefreshResponse> {
        let refresh_token = self
            .tokens
            .lock()
            .unwrap()
            .refresh_token
            .clone()
            .ok_or(CliError::NotLoggedIn)?;
        let started = Instant::now();
        let req = RefreshRequest { refresh_token };
        let resp: RefreshResponse = self
            .post_json_unauthed("/api/v1/auth/refresh", &req)
            .await?;
        let mut tokens = self.tokens.lock().unwrap();
        if tokens.refresh_token.as_deref() != Some(req.refresh_token.as_str()) {
            return Err(CliError::NotLoggedIn);
        }
        tokens.access_token = Some(resp.access_token.clone());
        tokens.access_refresh_at = Some(refresh_deadline(started, resp.access_expires_in));
        Ok(resp)
    }

    /// 注销当前 refresh token（服务端吊销）。
    pub async fn logout(&self) -> CliResult<()> {
        let refresh_token = self
            .tokens
            .lock()
            .unwrap()
            .refresh_token
            .clone()
            .ok_or(CliError::NotLoggedIn)?;
        let req = LogoutRequest { refresh_token };
        // logout 端点需要 Bearer（authed_routes）。
        let _: () = self.post_json_authed("/api/v1/auth/logout", &req).await?;
        let mut t = self.tokens.lock().unwrap();
        t.access_token = None;
        t.refresh_token = None;
        t.access_refresh_at = None;
        Ok(())
    }

    // === Peer 数据平面 ===

    /// 注册本设备，返回分配的 VPN IP + 服务端信息。
    pub async fn register_peer(
        &self,
        req: &PeerRegisterRequest,
    ) -> CliResult<PeerRegisterResponse> {
        self.post_json_authed("/api/v1/peers/register", req).await
    }

    /// 周期性心跳上报（每 30s）。返回服务端实时计算的 allowed_routes(P1.4:
    /// 组/网段变更后客户端据此增量更新路由,无需重连)。
    pub async fn heartbeat(&self, req: &PeerHeartbeatRequest) -> CliResult<PeerHeartbeatResponse> {
        // 旧服务端心跳返回 data:null（无 allowed_routes）。用 Option 容错解析：null → None →
        // 回退默认空响应；调用方据“空 allowed_routes = 无路由信息”跳过路由下发、不动隧道，
        // 避免对结构体从 null 反序列化失败被当作瞬时错误而卡在重连。
        let resp: Option<PeerHeartbeatResponse> = self
            .post_json_authed("/api/v1/peers/heartbeat", req)
            .await?;
        Ok(resp.unwrap_or_default())
    }

    pub fn cluster_seen(&self) -> bool {
        self.cluster_seen.load(Ordering::Relaxed)
    }

    pub(crate) async fn cluster_candidates(&self, key: &str) -> CliResult<Option<Candidates>> {
        if self.device_key.is_none() {
            return Ok(None);
        }
        let result = self
            .post_json_authed(
                "/api/v1/cluster/candidates",
                &serde_json::json!({
                    "wg_public_key": key,
                }),
            )
            .await;
        match result {
            Ok(candidates) => {
                self.cluster_seen.store(true, Ordering::Relaxed);
                Ok(Some(candidates))
            }
            Err(CliError::ClusterNotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn cluster_connect(
        &self,
        key: &str,
        choice: &GatewayChoice,
    ) -> CliResult<PeerRegisterResponse> {
        #[derive(Serialize)]
        struct Connect<'a> {
            #[serde(flatten)]
            selection: Selection<'a>,
            client_version: &'static str,
            capabilities: [&'static str; 1],
        }
        self.post_json_authed(
            "/api/v1/cluster/connect",
            &Connect {
                selection: choice.request(key),
                client_version: env!("CARGO_PKG_VERSION"),
                capabilities: ["obfs-v1"],
            },
        )
        .await
    }

    pub(crate) async fn cluster_confirm(
        &self,
        key: &str,
        choice: &GatewayChoice,
        quality: Option<&GatewayQuality>,
    ) -> CliResult<()> {
        #[derive(Serialize)]
        struct Confirm<'a> {
            #[serde(flatten)]
            selection: Selection<'a>,
            #[serde(skip_serializing_if = "Option::is_none")]
            quality: Option<&'a GatewayQuality>,
        }
        self.post_json_authed(
            "/api/v1/cluster/confirm",
            &Confirm {
                selection: choice.request(key),
                quality,
            },
        )
        .await
    }

    /// 下载客户端 .conf 配置（非信封，纯文本附件）。
    pub async fn download_config(&self) -> CliResult<String> {
        let access = self.fresh_access().await?;
        let do_req = |token: String| {
            self.send(move |origin| {
                self.http
                    .get(format!("{origin}/api/v1/peers/me/config"))
                    .bearer_auth(&token)
            })
        };
        let resp = do_req(access.clone()).await?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            // 刷新后重试一次，并复用并发请求已经刷新出的 token。
            self.refresh_after_rejection(&access).await?;
            let access = self.require_access()?;
            let resp = do_req(access).await?;
            return Ok(resp.error_for_status()?.text().await?);
        }
        Ok(resp.error_for_status()?.text().await?)
    }

    /// 当前用户的权限组及到期时间。旧服务端没有该端点(404 或回落到内嵌 SPA 的 HTML)
    /// 时返回 `None`,调用方应隐藏该信息而不是报错。
    pub async fn my_groups(&self) -> CliResult<Option<Vec<MyAccessGroupDto>>> {
        const PATH: &str = "/api/v1/auth/me/groups";
        let access = self.fresh_access().await?;
        let do_req = |token: String| {
            self.send(move |origin| self.http.get(format!("{origin}{PATH}")).bearer_auth(&token))
        };
        let mut resp = do_req(access.clone()).await?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            self.refresh_after_rejection(&access).await?;
            resp = do_req(self.require_access()?).await?;
        }
        let html = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("text/html")
            });
        if resp.status() == reqwest::StatusCode::NOT_FOUND || html {
            return Ok(None);
        }
        let text = resp.text().await?;
        parse_and_unwrap(&text).map(Some)
    }

    // === 内部 HTTP 辅助 ===

    async fn fresh_access(&self) -> CliResult<String> {
        let needs_refresh = || {
            self.tokens
                .lock()
                .unwrap()
                .access_refresh_at
                .is_some_and(|deadline| Instant::now() >= deadline)
        };
        if needs_refresh() {
            let _guard = self.refresh_lock.lock().await;
            if needs_refresh() {
                self.refresh_unlocked().await?;
            }
        }
        self.require_access()
    }

    async fn refresh_after_rejection(&self, rejected: &str) -> CliResult<()> {
        let _guard = self.refresh_lock.lock().await;
        if self.require_access()? == rejected {
            self.refresh_unlocked().await?;
        }
        Ok(())
    }

    /// 按控制面响应 `Date` 头估算的服务端时钟偏差，供混淆握手使用。
    ///
    /// 每次控制面请求（含 30 秒一次的心跳）都会刷新该值，已建立的隧道在下次握手时生效。
    pub fn server_clock(&self) -> ClockOffset {
        self.clock.clone()
    }

    fn observe_server_clock(&self, sent_ms: i64, headers: &reqwest::header::HeaderMap) {
        let Some(date_ms) = headers
            .get(reqwest::header::DATE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| chrono::DateTime::parse_from_rfc2822(value).ok())
            .map(|value| value.timestamp_millis())
        else {
            return;
        };
        let previous = self.clock.get_ms();
        let Some(offset) = self.clock.observe(date_ms, sent_ms, unix_ms()) else {
            return;
        };
        if offset != 0 && (offset - previous).abs() >= 2_000 {
            tracing::warn!(
                clock_offset_secs = offset / 1000,
                "本机时钟与服务端相差约 {} 秒，已按服务端时间校正混淆握手；建议开启系统自动校时",
                offset / 1000
            );
        } else if offset == 0 && previous != 0 {
            tracing::info!("本机时钟已与服务端一致，取消时钟校正");
        }
    }

    fn require_access(&self) -> CliResult<String> {
        self.tokens
            .lock()
            .unwrap()
            .access_token
            .clone()
            .ok_or(CliError::NotLoggedIn)
    }

    /// 无需鉴权的 POST（login / refresh）。
    async fn post_json_unauthed<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> CliResult<T> {
        let sent_ms = unix_ms();
        let resp = self
            .send(|origin| self.http.post(format!("{origin}{path}")).json(body))
            .await?;
        self.observe_server_clock(sent_ms, resp.headers());
        let text = resp.text().await?;
        parse_and_unwrap(&text)
    }

    /// 需 Bearer 鉴权的 POST，遇 token 过期自动刷新一次重试。
    async fn post_json_authed<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> CliResult<T> {
        let access = self.fresh_access().await?;
        match self.post_json_authed_once(path, body, &access).await {
            Err(e) if e.is_token_expired() => {
                // 刷新 access token 后重试一次。
                self.refresh_after_rejection(&access).await?;
                self.post_json_authed_once(path, body, &self.require_access()?)
                    .await
            }
            other => other,
        }
    }

    async fn post_json_authed_once<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        access: &str,
    ) -> CliResult<T> {
        let peer_request = path.starts_with("/api/v1/cluster/")
            || matches!(path, "/api/v1/peers/register" | "/api/v1/peers/heartbeat");
        let sent_ms = unix_ms();
        let resp = self
            .send(|origin| {
                let mut request = self
                    .http
                    .post(format!("{origin}{path}"))
                    .bearer_auth(access)
                    .json(body);
                if peer_request {
                    if let Some(key) = &self.device_key {
                        request = request
                            .header("X-Vpn-Device-Key", key.clone())
                            .timeout(Duration::from_secs(10));
                    }
                }
                request
            })
            .await?;
        self.observe_server_clock(sent_ms, resp.headers());
        let status = resp.status();
        let legacy_spa = status.is_success()
            && resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value
                        .split(';')
                        .next()
                        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
                });
        if path == "/api/v1/cluster/candidates"
            && (status == reqwest::StatusCode::NOT_FOUND || legacy_spa)
        {
            // Older servers route unknown API paths to their embedded SPA.
            return Err(CliError::ClusterNotFound);
        }
        if path == "/api/v1/cluster/connect" && status == reqwest::StatusCode::CONFLICT {
            return Err(CliError::GatewayPending);
        }
        let text = resp.text().await?;
        if path == "/api/v1/peers/register"
            && self.device_key.is_some()
            && status == reqwest::StatusCode::CONFLICT
            && serde_json::from_str::<ApiResponse<serde_json::Value>>(&text)
                .is_ok_and(|response| response.code == vpn_api_types::error_codes::VALIDATION_ERROR)
        {
            self.cluster_seen.store(true, Ordering::Relaxed);
            return Err(CliError::GatewayPending);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED
            && path.starts_with("/api/v1/cluster/")
            && serde_json::from_str::<ApiResponse<serde_json::Value>>(&text).is_err()
        {
            return Err(CliError::Api {
                code: vpn_api_types::error_codes::TOKEN_EXPIRED,
                message: "登录已过期".into(),
            });
        }
        parse_and_unwrap(&text)
    }
}

// Start from request dispatch so network latency cannot extend token validity.
fn refresh_deadline(started: Instant, ttl_secs: i64) -> Instant {
    let seconds = (ttl_secs.max(0) as u64).saturating_sub(60);
    started
        .checked_add(Duration::from_secs(seconds))
        .unwrap_or(started)
}

/// 规整 base_url：去掉末尾的 `/`，避免拼接出 `//`。
fn validate_control_origin(value: &str) -> CliResult<()> {
    let url = reqwest::Url::parse(value).map_err(|_| CliError::Invalid("服务端地址无效".into()))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(CliError::Invalid(
            "服务端地址须为 HTTP/HTTPS 源地址，不得包含凭据、查询参数或片段".into(),
        ));
    }
    Ok(())
}

fn normalize_base_url(mut url: String) -> String {
    while url.ends_with('/') {
        url.pop();
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cluster_detection_accepts_old_server_spa_fallback() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/cluster/candidates"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw("<!doctype html>", "text/html; charset=utf-8"),
            )
            .mount(&server)
            .await;
        let mut api = ApiClient::with_http(server.uri(), reqwest::Client::new());
        api.device_key = Some(HeaderValue::from_static("fixture"));
        api.tokens.lock().unwrap().access_token = Some("fixture".into());
        assert!(api
            .cluster_candidates("public-key")
            .await
            .unwrap()
            .is_none());
    }
    use vpn_api_types::error_codes;

    fn envelope_json<T: Serialize>(code: i32, message: &str, data: Option<T>) -> String {
        let env = ApiResponse {
            code,
            message: message.to_string(),
            data,
            timestamp: 1,
            request_id: "req".to_string(),
        };
        serde_json::to_string(&env).unwrap()
    }

    #[test]
    fn unwrap_success_returns_data() {
        let env: ApiResponse<i32> = ApiResponse::success(42, "r".into(), 1);
        assert_eq!(unwrap_envelope(env).unwrap(), 42);
    }

    #[test]
    fn unwrap_error_maps_to_api_error() {
        let env: ApiResponse<i32> = ApiResponse::error(
            error_codes::INVALID_CREDENTIALS,
            "bad".into(),
            "r".into(),
            1,
        );
        let err = unwrap_envelope(env).unwrap_err();
        match err {
            CliError::Api { code, message } => {
                assert_eq!(code, error_codes::INVALID_CREDENTIALS);
                assert_eq!(message, "bad");
            }
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[test]
    fn unwrap_success_missing_data_is_decode_error() {
        let env: ApiResponse<i32> = ApiResponse {
            code: 0,
            message: "success".into(),
            data: None,
            timestamp: 1,
            request_id: "r".into(),
        };
        assert!(matches!(unwrap_envelope(env), Err(CliError::Decode(_))));
    }

    #[test]
    fn parse_and_unwrap_login_response() {
        let body = envelope_json(
            0,
            "success",
            Some(LoginResponse {
                access_token: "atk".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            }),
        );
        let resp: LoginResponse = parse_and_unwrap(&body).unwrap();
        assert_eq!(resp.access_token, "atk");
        assert_eq!(resp.refresh_token, "rtk");
    }

    #[test]
    fn parse_and_unwrap_token_expired() {
        let body = envelope_json::<()>(error_codes::TOKEN_EXPIRED, "token 过期", None);
        let err = parse_and_unwrap::<()>(&body).unwrap_err();
        assert!(err.is_token_expired());
    }

    #[test]
    fn explicit_http_origin_and_identity_are_supported() {
        let client = ApiClient::new("http://vpn.example:8080/")
            .unwrap()
            .with_device_key(&"a".repeat(64))
            .unwrap();
        assert!(client.device_key.is_some());
        assert_eq!(
            ApiClient::new("http://vpn.example:8080/prefix")
                .unwrap()
                .base_url,
            "http://vpn.example:8080/prefix"
        );
        for bad in [
            "ftp://vpn.example",
            "http://user:pw@vpn.example",
            "http://vpn.example?q=1",
            "http://vpn.example#x",
        ] {
            assert!(ApiClient::new(bad).is_err());
        }
    }

    #[test]
    fn base_url_normalization() {
        assert_eq!(normalize_base_url("https://x.com/".into()), "https://x.com");
        assert_eq!(
            normalize_base_url("https://x.com///".into()),
            "https://x.com"
        );
        assert_eq!(normalize_base_url("https://x.com".into()), "https://x.com");
    }

    #[test]
    fn client_tracks_refresh_token() {
        let c = ApiClient::new("https://x.com").unwrap();
        assert_eq!(c.refresh_token(), None);
        c.set_refresh_token("rtk");
        assert_eq!(c.refresh_token(), Some("rtk".to_string()));
    }

    #[test]
    fn client_installs_post_quantum_aws_lc_provider() {
        install_tls_crypto_provider().unwrap();
        let _ = ApiClient::new("https://x.com").unwrap();
        let provider = rustls::crypto::CryptoProvider::get_default().unwrap();
        assert!(provider
            .kx_groups
            .iter()
            .any(|group| group.name() == rustls::NamedGroup::X25519MLKEM768));
    }
}
