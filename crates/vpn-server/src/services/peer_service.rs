//! Peer 数据平面业务服务（Epic 4：注册 / 心跳 / 注销 / 配置下载 + 离线检测）。
//!
//! 持有服务端 WireGuard 状态：
//! - 服务端公钥（注册响应与客户端配置需要）
//! - `IpPool`（可变共享，置于 `tokio::sync::Mutex` 之后）
//! - `Arc<dyn WireGuardControl>`（本轮注入 Noop，真实后端留待真机集成）

use std::net::Ipv4Addr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

use base64::Engine;
use ipnet::Ipv4Net;
use tokio::sync::{Mutex, RwLock};
use uuid::Uuid;
use vpn_api_types::peer::{
    ClientDnsSettings, ObfsMode, ObfsTransport, PeerHeartbeatRequest, PeerRegisterRequest,
    PeerRegisterResponse,
};
use vpn_api_types::system::{
    ClientDnsMode, DnsNetworkSettings, LocalRouteBypassRule, NetworkSettings,
};
use vpn_core::{AppError, Result};
use vpn_wireguard::{
    generate_keypair, public_key_from_private, render_client_config, IpPool,
    KernelWireGuardControl, NoopWireGuardControl, WgMode, WgPeerConfig, WireGuardControl,
};
use zeroize::Zeroizing;

use crate::repositories::{
    peer_event_repo_sqlite::SqlitePeerEventRepository, peer_repo_sqlite::SqlitePeerRepository,
    system_config_repo_sqlite::SqliteSystemConfigRepository,
    user_group_repo_sqlite::SqliteUserGroupRepository, user_repo_sqlite::SqliteUserRepository,
};

/// system_config 中存储服务端 WG 私钥/公钥的 key。
pub const KEY_SERVER_WG_PRIVATE: &str = "server_wg_private_key";
pub const KEY_SERVER_WG_PUBLIC: &str = "server_wg_public_key";
/// system_config 中存储服务端 LAN 网段（逗号分隔 CIDR）的 key。
/// 运行时可经 admin 接口修改；存在则覆盖启动时的 `VPN_SERVER_ROUTES` 默认值。
pub const KEY_SERVER_ROUTES: &str = "server_routes";

/// 客户端配置下载里 PrivateKey 字段的占位符（服务端不持有客户端私钥）。
const CLIENT_PRIVATE_KEY_PLACEHOLDER: &str = "<在此填入客户端私钥>";

static ROUTE_POLICY_LOCK: OnceLock<Arc<Mutex<()>>> = OnceLock::new();

pub(crate) fn route_policy_lock() -> Arc<Mutex<()>> {
    ROUTE_POLICY_LOCK
        .get_or_init(|| Arc::new(Mutex::new(())))
        .clone()
}
/// PersistentKeepalive 秒数（穿越 NAT）。
const PERSISTENT_KEEPALIVE: u16 = 25;
/// 离线判定阈值：心跳超过该毫秒数未更新视为离线。
pub const OFFLINE_THRESHOLD_MS: i64 = 90_000;
/// 节点变更记录保留期（毫秒）：30 天，随离线扫描任务定期清理。
pub const EVENT_RETENTION_MS: i64 = 30 * 24 * 3600 * 1000;

#[derive(Debug, Clone, serde::Serialize)]
pub struct GatewayOfflineNotice {
    pub peer_id: String,
    pub user_id: String,
    pub device_name: String,
    pub vpn_ip: String,
    pub routed_subnets: Vec<String>,
    pub last_seen_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct HeartbeatResult {
    pub allowed_routes: Vec<String>,
    pub local_route_bypass: Vec<LocalRouteBypassRule>,
    pub recovered_gateway: Option<GatewayOfflineNotice>,
}

#[derive(Debug, Clone)]
pub struct OfflineScanResult {
    pub marked: u64,
    pub gateways: Vec<GatewayOfflineNotice>,
}

/// 校验并归一化客户端声明的 LAN 网段。
///
/// 每项必须是合法 IPv4 CIDR；归一化为网络地址形式（如 `192.168.10.5/24` → `192.168.10.0/24`）。
/// 非法项返回 [`AppError::Config`]。
pub(crate) fn normalize_subnets(subnets: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for s in subnets {
        let s = s.trim();
        if s.is_empty() {
            continue;
        }
        let net: Ipv4Net = s
            .parse()
            .map_err(|_| AppError::Validation(format!("非法的 LAN 网段 CIDR：{s}")))?;
        // 拒绝默认路由（0.0.0.0/0）：用户态/内核客户端按 allowed_route 加 `dev tun` 路由，
        // 缺少 endpoint 旁路时 0.0.0.0/0 会把发往服务端的 UDP 也卷进隧道形成回环，瘫痪连接。
        // 全隧道是独立特性（需 endpoint carve-out），尚未支持，这里直接拒绝以免误配。
        if net.prefix_len() == 0 {
            return Err(AppError::Validation(format!(
                "暂不支持全隧道网段（0.0.0.0/0）：{s}；请改用具体 LAN 网段"
            )));
        }
        let normalized = format!("{}/{}", net.network(), net.prefix_len());
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    Ok(out)
}

/// 逗号分隔的网段串 → 去空项的 Vec（peers.routed_subnets 等列存储的统一解析）。
fn parse_csv_subnets(csv: &str) -> Vec<String> {
    csv.split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn gateway_recovered_notice(
    peer: &crate::repositories::peer_repo_sqlite::PeerRow,
) -> Option<GatewayOfflineNotice> {
    if peer.status == "online" || peer.routed_subnets.is_empty() {
        return None;
    }
    Some(GatewayOfflineNotice {
        peer_id: peer.id.clone(),
        user_id: peer.user_id.clone(),
        device_name: peer.device_name.clone(),
        vpn_ip: peer.vpn_ip.clone(),
        routed_subnets: parse_csv_subnets(&peer.routed_subnets),
        last_seen_at: peer.last_seen_at,
    })
}

/// 宽松归一化 server_routes(env 默认值 / DB 种子两条路径共用)。
///
/// 逐项过 [`normalize_subnets`]:合法项归一化保留,非法项 / `0.0.0.0/0` 跳过并告警——
/// **不**让单个 typo 拖垮启动。关键安全意义:env 旁路若直接把 `0.0.0.0/0` 或任意网段种进
/// server_routes,会被 [`compute_allowed_routes`](PeerService::compute_allowed_routes) 当作
/// 未分组用户的允许集合,从而把所有站点 LAN 泄漏出去(甚至下发全隧道);这里统一兜住。
fn normalize_server_routes_lenient(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in raw {
        match normalize_subnets(std::slice::from_ref(r)) {
            Ok(v) => {
                for s in v {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            Err(e) => {
                tracing::warn!(route = %r, error = %e, "忽略非法 server_route(env/DB 种子)")
            }
        }
    }
    out
}

/// 已渲染的配置文件下载内容。
#[derive(Debug, Clone)]
pub struct PeerConfigDownload {
    pub filename: String,
    pub content: String,
}

#[derive(Clone)]
pub struct PeerService {
    pub peer_repo: SqlitePeerRepository,
    config_repo: SqliteSystemConfigRepository,
    /// 用户组仓库:注册时据此查成员所属组的可路由网段（访问控制）。
    user_group_repo: SqliteUserGroupRepository,
    /// 用户仓库:注册时读取该用户的终端数量上限（多终端模式）。
    user_repo: SqliteUserRepository,
    /// 变更记录仓库:OS / IP / Endpoint 等变化历史（节点健康监控）。
    pub event_repo: SqlitePeerEventRepository,
    control: Arc<dyn WireGuardControl>,
    ip_pool: Arc<Mutex<IpPool>>,
    subnet: Ipv4Net,
    server_endpoint: String,
    /// 服务端自身网关的网段（如所在 Docker 网络），下发给**未分组**客户端的默认 allowed_routes。
    /// 运行时可变（admin 后台编辑），变更持久化到 system_config。
    server_routes: Arc<RwLock<Vec<String>>>,
    /// 串行化 peer 注册/槽位接管与 admin 路由修改，避免数据库和 WireGuard
    /// 使用不同时间点的 routed_subnets 快照。
    peer_route_lock: Arc<Mutex<()>>,
    obfs_transport: Option<ObfsTransportSecret>,
    network_settings: Arc<RwLock<NetworkSettings>>,
    dns_settings: Arc<RwLock<DnsNetworkSettings>>,
    local_route_bypass: Arc<RwLock<Vec<LocalRouteBypassRule>>>,
    registration_blocked: Arc<AtomicBool>,
    cluster_routes: bool,
}

#[derive(Clone)]
struct ObfsTransportSecret {
    mode: ObfsMode,
    endpoint: String,
    psk: Zeroizing<String>,
    path_mtu: u16,
}

impl ObfsTransportSecret {
    fn dto(&self) -> ObfsTransport {
        ObfsTransport {
            protocol: "obfs-v1".to_string(),
            mode: self.mode,
            endpoint: self.endpoint.clone(),
            psk: self.psk.clone(),
            path_mtu: self.path_mtu,
        }
    }
}

impl PeerService {
    pub async fn traffic_counters(
        &self,
    ) -> Result<Option<Vec<vpn_api_types::traffic::TrafficCounter>>> {
        self.control.traffic_counters().await
    }

    /// 构造 PeerService。`ip_pool` 应已由调用方用 peers 表中已占用 IP 回填。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        peer_repo: SqlitePeerRepository,
        config_repo: SqliteSystemConfigRepository,
        user_group_repo: SqliteUserGroupRepository,
        user_repo: SqliteUserRepository,
        event_repo: SqlitePeerEventRepository,
        control: Arc<dyn WireGuardControl>,
        ip_pool: IpPool,
        server_endpoint: String,
        server_routes: Vec<String>,
    ) -> Self {
        let subnet = ip_pool.subnet();
        Self {
            peer_repo,
            config_repo,
            user_group_repo,
            user_repo,
            event_repo,
            control,
            ip_pool: Arc::new(Mutex::new(ip_pool)),
            subnet,
            server_endpoint,
            server_routes: Arc::new(RwLock::new(server_routes)),
            peer_route_lock: route_policy_lock(),
            obfs_transport: None,
            network_settings: Arc::new(RwLock::new(NetworkSettings::default())),
            dns_settings: Arc::new(RwLock::new(DnsNetworkSettings::default())),
            local_route_bypass: Arc::new(RwLock::new(Vec::new())),
            registration_blocked: Arc::new(AtomicBool::new(false)),
            cluster_routes: false,
        }
    }

    /// 共享管理员可更新的网络参数快照；仅影响之后的注册/重连响应。
    pub fn with_network_settings(mut self, settings: Arc<RwLock<NetworkSettings>>) -> Self {
        self.network_settings = settings;
        self
    }

    pub fn with_dns_settings(mut self, settings: Arc<RwLock<DnsNetworkSettings>>) -> Self {
        self.dns_settings = settings;
        self
    }

    pub fn with_local_route_bypass(
        mut self,
        rules: Arc<RwLock<Vec<LocalRouteBypassRule>>>,
    ) -> Self {
        self.local_route_bypass = rules;
        self
    }

    /// 子网已保存为待重启配置时禁止继续按旧地址池创建/恢复节点。
    pub fn with_registration_gate(mut self, gate: Arc<AtomicBool>) -> Self {
        self.registration_blocked = gate;
        self
    }

    /// 设置强制使用的 v1 混淆传输。启用后旧客户端注册会被明确拒绝。
    pub fn with_obfs_transport(mut self, config: Option<&crate::config::ObfsConfig>) -> Self {
        self.obfs_transport = config.map(|config| ObfsTransportSecret {
            mode: config.mode,
            endpoint: config.public_endpoint.clone(),
            psk: Zeroizing::new(
                base64::engine::general_purpose::STANDARD.encode(config.psk.as_ref()),
            ),
            path_mtu: config.path_mtu,
        });
        self
    }

    /// 当前服务端 LAN 网段（快照）。
    pub async fn server_routes(&self) -> Vec<String> {
        self.server_routes.read().await.clone()
    }

    /// 更新服务端 LAN 网段：校验/规整 CIDR → 持久化 system_config → 更新内存。
    ///
    /// 返回规整后的网段。变更对**新接入/重连**的客户端立即生效（其 `allowed_routes`
    /// 由 [`compute_allowed_routes`](Self::compute_allowed_routes) 实时计算）；
    /// 已连接的客户端需重连后才会拿到新网段。
    pub async fn set_server_routes(&self, subnets: &[String]) -> Result<Vec<String>> {
        let _guard = self.peer_route_lock.lock().await;
        let normalized = normalize_subnets(subnets)?;
        self.config_repo
            .set(KEY_SERVER_ROUTES, &normalized.join(","))
            .await?;
        *self.server_routes.write().await = normalized.clone();
        tracing::info!(routes = ?normalized, "服务端 LAN 网段已更新");
        Ok(normalized)
    }

    /// 数据库已由网络设置服务原子提交后，仅切换热更新内存快照。
    pub async fn apply_server_routes(&self, routes: Vec<String>) {
        *self.server_routes.write().await = routes;
    }

    /// 服务端 WireGuard 公钥（system info 展示）。
    pub fn server_public_key_str(&self) -> &str {
        self.server_public_key()
    }

    /// 服务端 endpoint（system info 展示）。
    pub fn server_endpoint(&self) -> &str {
        &self.server_endpoint
    }

    /// 当前实际对客户端开放的数据面 endpoint。
    pub fn public_data_endpoint(&self) -> &str {
        self.obfs_transport
            .as_ref()
            .map(|transport| transport.endpoint.as_str())
            .unwrap_or(&self.server_endpoint)
    }

    /// VPN 子网 CIDR（system info 展示）。
    pub fn vpn_subnet_cidr(&self) -> String {
        self.subnet_cidr()
    }

    fn server_public_key(&self) -> &str {
        self.control.server_public_key()
    }

    fn subnet_cidr(&self) -> String {
        self.subnet.to_string()
    }

    pub(crate) fn requires_obfs(&self) -> bool {
        self.obfs_transport.is_some()
    }

    pub fn with_cluster_routes(mut self, enabled: bool) -> Self {
        self.cluster_routes = enabled;
        self
    }

    pub async fn validate_cluster_routes(repo: &SqlitePeerRepository) -> Result<()> {
        let mut prefixes = std::collections::BTreeSet::new();
        for (_, _, csv) in repo.list_active_gateway_routes().await? {
            for subnet in parse_csv_subnets(&csv) {
                if !prefixes.insert(subnet.clone()) {
                    return Err(AppError::Config(format!(
                        "启用集群前需为站点网段 {subnet} 保留唯一设备归属"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn ensure_user_available(&self, user_id: &str) -> Result<()> {
        self.user_repo.ensure_available(user_id).await
    }

    /// Story 4.5 / 多终端模式：注册终端。
    ///
    /// 终端识别：先按 (user, wg_public_key) 匹配，再按 (user, device_name)（客户端
    /// 每次启动重新生成密钥对，跨重启只能靠设备名识别同一终端）。
    /// - 匹配到既有终端 → 复用其 vpn_ip，更新公钥/设备名/os_info；
    /// - 新终端且活跃数 < 用户 max_devices → 分配新 IP 插入；
    /// - 已达上限 → 接管**最久未活跃的不在线**终端（保持旧版"新设备顶掉旧设备"的
    ///   自助语义）；全部在线则拒绝，提示先下线一台或提升上限。
    pub async fn register(
        &self,
        user_id: &str,
        req: &PeerRegisterRequest,
    ) -> Result<PeerRegisterResponse> {
        self.register_device(user_id, req, true).await
    }

    pub(crate) async fn register_device(
        &self,
        user_id: &str,
        req: &PeerRegisterRequest,
        attach_local: bool,
    ) -> Result<PeerRegisterResponse> {
        self.user_repo.ensure_available(user_id).await?;
        if attach_local
            && self.obfs_transport.is_some()
            && !req.capabilities.iter().any(|value| value == "obfs-v1")
        {
            return Err(AppError::Validation(
                "服务端已强制启用 obfs-v1；当前客户端版本过旧，请升级客户端".to_string(),
            ));
        }
        let _route_guard = self.peer_route_lock.lock().await;
        self.user_repo.ensure_available(user_id).await?;
        if self.registration_blocked.load(Ordering::Acquire) {
            return Err(AppError::Validation(
                "VPN 虚拟子网已修改并等待服务端重启，重启完成前暂停节点注册".to_string(),
            ));
        }
        let peers = self.peer_repo.list_active_by_user(user_id).await?;
        let mut matched = peers
            .iter()
            .find(|peer| peer.wg_public_key == req.wg_public_key);
        if matched.is_none() {
            for peer in peers
                .iter()
                .filter(|peer| peer.device_name == req.device_name)
            {
                // A name can migrate an old slot, but cannot replace an
                // enrolled device (same-model phones often use the same name).
                if !self.cluster_routes
                    || !self
                        .peer_repo
                        .has_cluster_identity(&peer.id, &peer.wg_public_key)
                        .await?
                {
                    matched = Some(peer);
                    break;
                }
            }
        }
        let matched_existing = matched.is_some();

        // 复用槽位的目标终端：匹配到的既有终端，或达上限时被接管的离线终端。
        let target = match matched {
            Some(p) => Some(p.clone()),
            None => {
                let max_devices = self
                    .user_repo
                    .find_by_id(user_id)
                    .await?
                    .map(|u| u.max_devices)
                    .unwrap_or(1);
                if (peers.len() as i64) < max_devices {
                    None // 未达上限 → 全新终端，走分配新 IP 分支
                } else {
                    // 已达上限：接管最久未活跃的不在线终端（从未心跳的按 updated_at
                    // 计,保护刚注册还没打卡的终端）；全部在线则拒绝。
                    let evict = peers
                        .iter()
                        .filter(|p| p.status != "online")
                        .min_by_key(|p| p.last_seen_at.unwrap_or(p.updated_at));
                    match evict {
                        Some(p) => Some(p.clone()),
                        None => {
                            return Err(AppError::Validation(format!(
                                "已达终端数量上限（{max_devices}）且均在线；请先下线一台终端或联系管理员提升上限"
                            )))
                        }
                    }
                }
            }
        };

        let slot_takeover = !matched_existing && target.is_some();
        // 仅真正匹配到的既有终端继承 admin 配置。达到设备上限后的槽位接管
        // 代表新终端，必须从空路由开始，等待管理员重新授权。
        let old_pubkey = target.as_ref().map(|p| p.wg_public_key.clone());
        let target_id = target.as_ref().map(|p| p.id.clone());
        let old_routed_subnets = target
            .as_ref()
            .map(|p| parse_csv_subnets(&p.routed_subnets))
            .unwrap_or_default();
        let routed_subnets = if matched_existing {
            old_routed_subnets.clone()
        } else {
            Vec::new()
        };

        // 重连时保留 VPN 地址保护，并记录其他节点的重叠提示。
        if matched_existing {
            for warning in self
                .validate_site_routes(&routed_subnets, target_id.as_deref(), None)
                .await?
            {
                tracing::warn!(peer_id = ?target_id, warning, "站点网段重叠，继续注册");
            }
        }

        let vpn_ip: String = match target {
            Some(peer) => {
                // 复用既有 IP，更新注册信息（公钥冲突会返回 DuplicateResource）。
                self.peer_repo
                    .update_registration(
                        &peer.id,
                        &req.device_name,
                        &req.wg_public_key,
                        req.os_info.as_deref(),
                        req.client_version.as_deref(),
                        slot_takeover,
                    )
                    .await?;
                // 变更记录（节点健康监控）：设备名（槽位接管/改名）、OS、客户端版本。
                if peer.device_name != req.device_name {
                    self.record_event(
                        &peer.id,
                        user_id,
                        "device_name",
                        Some(&peer.device_name),
                        Some(&req.device_name),
                    )
                    .await;
                }
                if req.os_info.is_some() && peer.os_info != req.os_info {
                    self.record_event(
                        &peer.id,
                        user_id,
                        "os_info",
                        peer.os_info.as_deref(),
                        req.os_info.as_deref(),
                    )
                    .await;
                }
                if req.client_version.is_some() && peer.client_version != req.client_version {
                    self.record_event(
                        &peer.id,
                        user_id,
                        "client_version",
                        peer.client_version.as_deref(),
                        req.client_version.as_deref(),
                    )
                    .await;
                }
                peer.vpn_ip
            }
            None => {
                let ip = {
                    let mut pool = self.ip_pool.lock().await;
                    pool.allocate()?
                };
                let ip_str = ip.to_string();
                let id = Uuid::now_v7().to_string();
                match self
                    .peer_repo
                    .insert(
                        &id,
                        user_id,
                        &req.device_name,
                        &req.wg_public_key,
                        &ip_str,
                        req.os_info.as_deref(),
                        req.client_version.as_deref(),
                        "",
                    )
                    .await
                {
                    Ok(_) => {
                        // 新终端获得 VPN IP → 记一条 IP 记录（该终端 IP 历史的起点）。
                        self.record_event(&id, user_id, "vpn_ip", None, Some(&ip_str))
                            .await;
                        ip_str
                    }
                    Err(e) => {
                        // 插入失败（如公钥冲突）→ 归还刚分配的 IP，避免泄漏。
                        self.ip_pool.lock().await.release(ip);
                        return Err(e);
                    }
                }
            }
        };

        let vpn_ip_parsed: Ipv4Addr = vpn_ip
            .parse()
            .map_err(|e| AppError::Internal(Box::new(e)))?;
        if attach_local {
            self.configure_local_peer(&WgPeerConfig {
                public_key: req.wg_public_key.clone(),
                vpn_ip: vpn_ip_parsed,
                endpoint: None,
                allowed_subnets: routed_subnets.clone(),
            })
            .await?;
        }

        // 换公钥：摘除旧 wg peer，避免接口上残留持旧公钥（及其旧 allowed-ips）的幽灵 peer。
        if let Some(old) = &old_pubkey {
            if old != &req.wg_public_key {
                let _ = self.control.remove_peer(old).await;
            }
        }
        if slot_takeover && !old_routed_subnets.is_empty() {
            let removed = self
                .filter_releasable_routes(old_routed_subnets, target_id.as_deref(), None)
                .await?;
            if !removed.is_empty() {
                let _ = self.control.remove_routes(&removed).await;
            }
        }
        self.connection_config(user_id, vpn_ip, &routed_subnets)
            .await
    }

    pub(crate) async fn connection_config(
        &self,
        user_id: &str,
        vpn_ip: String,
        routed_subnets: &[String],
    ) -> Result<PeerRegisterResponse> {
        let dns_settings = self.dns_settings.read().await;
        let dns = if dns_settings.mode == ClientDnsMode::Disabled {
            None
        } else {
            Some(ClientDnsSettings {
                server: self
                    .subnet
                    .hosts()
                    .next()
                    .ok_or_else(|| AppError::Config("VPN 子网没有可用的 DNS 网关地址".into()))?
                    .to_string(),
                mode: dns_settings.mode,
            })
        };
        drop(dns_settings);
        Ok(PeerRegisterResponse {
            vpn_ip,
            server_public_key: self.server_public_key().to_string(),
            server_endpoint: self.server_endpoint.clone(),
            vpn_subnet: self.subnet_cidr(),
            // 客户端应路由：VPN 子网 + 组网段(或全局默认) + 其他站点的 LAN 网段。
            allowed_routes: self.compute_allowed_routes(user_id, routed_subnets).await?,
            transport: self.obfs_transport.as_ref().map(ObfsTransportSecret::dto),
            network_settings: Some(self.network_settings.read().await.clone()),
            local_route_bypass: self.local_route_bypass.read().await.clone(),
            dns,
        })
    }

    async fn configure_local_peer(&self, config: &WgPeerConfig) -> Result<()> {
        if !self
            .peer_repo
            .has_remote_lease(&config.vpn_ip.to_string())
            .await?
        {
            self.control.configure_peer(config).await?;
        }
        Ok(())
    }

    pub(crate) async fn attach_local_peer(
        &self,
        row: &crate::repositories::peer_repo_sqlite::PeerRow,
    ) -> Result<()> {
        self.configure_local_peer(&WgPeerConfig {
            public_key: row.wg_public_key.clone(),
            vpn_ip: row
                .vpn_ip
                .parse()
                .map_err(|error| AppError::Internal(Box::new(error)))?,
            endpoint: None,
            allowed_subnets: parse_csv_subnets(&row.routed_subnets),
        })
        .await
    }

    pub(crate) async fn detach_local_peer(
        &self,
        row: &crate::repositories::peer_repo_sqlite::PeerRow,
    ) -> Result<()> {
        self.control.remove_peer(&row.wg_public_key).await?;
        let subnets = self
            .filter_releasable_routes(parse_csv_subnets(&row.routed_subnets), Some(&row.id), None)
            .await?;
        self.control.remove_routes(&subnets).await
    }

    /// 计算客户端应导入隧道的网段（访问控制）：
    /// - 始终含 VPN 子网；
    /// - 用户**已分组** → 用本组配置的可路由网段（多组取并集；空集=仅放行 VPN 子网）；
    /// - 用户**未分组** → 回退全局 `server_routes`；
    /// - 站点网关 peer 自报的 LAN 网段**仅当落入上述允许集合内**（被某条允许网段覆盖或
    ///   等于）才叠加，受组/服务端路由约束——避免任意站点 LAN 无差别下发给所有客户端。
    ///   排除本机自报的、去重。
    async fn compute_allowed_routes(
        &self,
        user_id: &str,
        own_subnets: &[String],
    ) -> Result<Vec<String>> {
        let mut routes = vec![self.subnet_cidr()];
        // 组路由优先（访问控制，多组取并集）；无任何组回退全局 server_routes。
        let base: Vec<String> = match self.user_group_repo.routes_for_user(user_id).await? {
            Some(group_routes) => group_routes,
            None => self.server_routes.read().await.clone(),
        };
        // base 解析为网段集合，用于判定站点网关 LAN 是否落在该用户的允许范围内。
        let allow_nets: Vec<Ipv4Net> = base.iter().filter_map(|s| s.parse().ok()).collect();
        // 本网关自报 LAN 的网段形式，用于从组/服务端授权路由中做 CIDR 差集。
        // 例如组授权 /16、本网关 LAN 为其中 /24：仅排除该 /24，保留 /16 的其余部分，
        // 既避免本地 LAN 流量回灌隧道，也不会丢失访问其他站点的授权。
        let own_nets: Vec<Ipv4Net> = own_subnets.iter().filter_map(|s| s.parse().ok()).collect();
        for s in base {
            let Ok(net) = s.parse::<Ipv4Net>() else {
                if !own_subnets.contains(&s) && !routes.contains(&s) {
                    routes.push(s);
                }
                continue;
            };
            let fragments = own_nets.iter().fold(vec![net], |remaining, own| {
                remaining
                    .into_iter()
                    .flat_map(|candidate| Self::subtract_net(candidate, *own))
                    .collect()
            });
            for fragment in fragments {
                let route = fragment.to_string();
                if !routes.contains(&route) {
                    routes.push(route);
                }
            }
        }
        // 站点网关 LAN：仅当被允许集合覆盖时才下发（关闭“任意站点 LAN 泄漏给所有人”）。
        // 仅扫描声明了网段的网关 peer（list_active_gateway_routes），不再全表扫描所有活跃 peer。
        for (_pid, _uid, csv) in self.peer_repo.list_active_gateway_routes().await? {
            for s in csv.split(',').filter(|s| !s.is_empty()) {
                if own_subnets.iter().any(|o| o == s) || routes.iter().any(|r| r == s) {
                    continue;
                }
                if let Ok(net) = s.parse::<Ipv4Net>() {
                    if allow_nets.iter().any(|a| a.contains(&net)) {
                        routes.push(s.to_string());
                    }
                }
            }
        }
        Ok(routes)
    }

    /// 两个 IPv4 网段是否重叠（CIDR 性质：要么不相交，要么一方包含另一方）。
    fn nets_overlap(a: &Ipv4Net, b: &Ipv4Net) -> bool {
        a.contains(b) || b.contains(a)
    }

    /// 返回 `base - excluded` 的最小 CIDR 集合。
    fn subtract_net(base: Ipv4Net, excluded: Ipv4Net) -> Vec<Ipv4Net> {
        if !Self::nets_overlap(&base, &excluded) {
            return vec![base];
        }
        if excluded.contains(&base) {
            return Vec::new();
        }

        // 此时 base 严格包含 excluded；递归二分，只继续拆分包含 excluded 的那一半。
        base.subnets(base.prefix_len() + 1)
            .expect("base strictly contains excluded, so a longer prefix exists")
            .flat_map(|child| Self::subtract_net(child, excluded))
            .collect()
    }

    /// 从待删除的残留 OS 路由中剔除仍被**其他活跃网关 peer** 声明的网段。
    ///
    /// 防黑洞：force_removed 的网关让出某网段后可能被另一节点接管；当原网关重注册并缩减
    /// 网段时，若直接 `ip route del` 这些网段会删掉接管者正在用的路由。故按精确 CIDR 串
    /// 比对，凡仍被其他活跃网关声明者一律保留（不删）。`exclude_*`：排除“自己”。
    async fn filter_releasable_routes(
        &self,
        removed: Vec<String>,
        exclude_peer_id: Option<&str>,
        exclude_user_id: Option<&str>,
    ) -> Result<Vec<String>> {
        if removed.is_empty() {
            return Ok(removed);
        }
        let mut still_claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (pid, uid, csv) in self.peer_repo.list_active_gateway_routes().await? {
            if exclude_peer_id == Some(pid.as_str()) || exclude_user_id == Some(uid.as_str()) {
                continue;
            }
            for s in csv.split(',').filter(|s| !s.is_empty()) {
                still_claimed.insert(s.to_string());
            }
        }
        Ok(removed
            .into_iter()
            .filter(|s| !still_claimed.contains(s))
            .collect())
    }

    /// 保留 VPN 地址保护；其他节点的网段重叠只返回提示，不阻止保存或重连。
    async fn validate_site_routes(
        &self,
        new_subnets: &[String],
        exclude_peer_id: Option<&str>,
        exclude_user_id: Option<&str>,
    ) -> Result<Vec<String>> {
        if new_subnets.is_empty() {
            return Ok(Vec::new());
        }
        let news: Vec<Ipv4Net> = new_subnets.iter().filter_map(|s| s.parse().ok()).collect();
        // 站点网段不得落在 VPN 子网内部或等于 VPN 子网。VPN 子网的超网仍可放行:
        // 路由表和 wg allowed-ips 采用最长前缀匹配,更具体的 VPN 子网/客户端地址会优先命中。
        for n in &news {
            if self.subnet.contains(n) {
                return Err(AppError::Validation(format!(
                    "站点网段 {n} 落在 VPN 子网 {} 内,请改用 VPN 子网以外(或其超网)的网段",
                    self.subnet
                )));
            }
        }
        let mut warnings = Vec::new();
        for (pid, uid, csv) in self.peer_repo.list_active_gateway_routes().await? {
            if exclude_peer_id == Some(pid.as_str()) || exclude_user_id == Some(uid.as_str()) {
                continue;
            }
            for s in csv.split(',').filter(|s| !s.is_empty()) {
                if let Ok(other) = s.parse::<Ipv4Net>() {
                    for n in &news {
                        if self.cluster_routes && n == &other {
                            return Err(AppError::Conflict(format!(
                                "集群中的站点网段 {n} 已分配给节点 {pid}"
                            )));
                        }
                        if Self::nets_overlap(n, &other) {
                            let behavior = if n == &other {
                                "网段完全相同，后配置或重连的节点可能接管流量"
                            } else {
                                "按最长前缀匹配转发，更具体的网段优先"
                            };
                            warnings.push(format!(
                                "站点网段 {n} 与节点 {pid} 的 {other} 重叠；{behavior}"
                            ));
                        }
                    }
                }
            }
        }
        warnings.sort();
        warnings.dedup();
        Ok(warnings)
    }

    /// Story 4.6：心跳。无活跃 peer → PeerNotFound。
    ///
    /// 返回该节点**当前**应导入隧道的网段(按最新组/服务端/站点配置实时计算),供客户端
    /// 增量更新本地路由表——使组/网段变更无需重连即生效(P1.4)。
    pub async fn heartbeat(
        &self,
        user_id: &str,
        endpoint: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<String>> {
        // 本节点自报的站点 LAN(后续从 allowed_routes 中排除自己声明的)。
        let own = self
            .peer_repo
            .find_active_by_user(user_id)
            .await?
            .map(|p| parse_csv_subnets(&p.routed_subnets))
            .unwrap_or_default();
        self.heartbeat_with_own(user_id, endpoint, now_ms, &own)
            .await
    }

    /// [`heartbeat`] / [`heartbeat_checked`] 的共用内核:打卡 + 据已知自报网段算 allowed_routes。
    /// 调用方传入已查到的 `own`(自报站点 LAN),避免再查一次 peer 行(心跳是每 30s/每在线
    /// 客户端的热路径)。无活跃 peer → 打卡 affected==0 → PeerNotFound。
    async fn heartbeat_with_own(
        &self,
        user_id: &str,
        endpoint: Option<&str>,
        now_ms: i64,
        own: &[String],
    ) -> Result<Vec<String>> {
        let affected = self
            .peer_repo
            .touch_heartbeat(user_id, endpoint, now_ms)
            .await?;
        if affected == 0 {
            return Err(AppError::PeerNotFound);
        }
        self.compute_allowed_routes(user_id, own).await
    }

    /// Story 4.7：注销当前 user 的全部终端。无活跃 peer → PeerNotFound。
    pub async fn delete_me(&self, user_id: &str) -> Result<()> {
        let peers = self.peer_repo.list_active_by_user(user_id).await?;
        if peers.is_empty() {
            return Err(AppError::PeerNotFound);
        }
        for peer in &peers {
            self.control.remove_peer(&peer.wg_public_key).await?;
        }
        self.peer_repo.mark_deleted_by_user(user_id).await?;
        Ok(())
    }

    /// Story 4.7：渲染当前 user peer 的客户端配置文件。无活跃 peer → PeerNotFound。
    pub async fn render_config(&self, user_id: &str) -> Result<PeerConfigDownload> {
        let peer = self
            .peer_repo
            .find_active_by_user(user_id)
            .await?
            .ok_or(AppError::PeerNotFound)?;
        let client_ip: Ipv4Addr = peer
            .vpn_ip
            .parse()
            .map_err(|e| AppError::Internal(Box::new(e)))?;
        let dns = if self.dns_settings.read().await.mode == ClientDnsMode::Disabled {
            String::new()
        } else {
            self.subnet
                .hosts()
                .next()
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "10.8.0.1".to_string())
        };
        // 分隧道：路由 VPN 子网 + 其他站点 LAN 网段（排除本机自报的）。
        let own = peer
            .routed_subnets
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        let allowed_ips = self.compute_allowed_routes(user_id, &own).await?;
        let content = render_client_config(
            CLIENT_PRIVATE_KEY_PLACEHOLDER,
            client_ip,
            self.subnet.prefix_len(),
            &dns,
            self.server_public_key(),
            &self.server_endpoint,
            PERSISTENT_KEEPALIVE,
            &allowed_ips,
        );
        Ok(PeerConfigDownload {
            filename: "vpn.conf".to_string(),
            content,
        })
    }

    /// 离线检测：把心跳超过阈值的 online peer 标记为 offline。返回标记行数。
    /// 顺带治理变更记录保留期（删除超期历史，best-effort）。
    pub async fn scan_offline(&self, now_ms: i64) -> Result<u64> {
        Ok(self.scan_offline_with_gateways(now_ms).await?.marked)
    }

    /// 离线检测，并返回本轮刚离线的站点网关，用于事件通知。
    pub async fn scan_offline_with_gateways(&self, now_ms: i64) -> Result<OfflineScanResult> {
        let cutoff = now_ms - OFFLINE_THRESHOLD_MS;
        let gateways = self
            .peer_repo
            .list_stale_online_gateways(cutoff)
            .await?
            .into_iter()
            .map(|p| GatewayOfflineNotice {
                peer_id: p.id,
                user_id: p.user_id,
                device_name: p.device_name,
                vpn_ip: p.vpn_ip,
                routed_subnets: parse_csv_subnets(&p.routed_subnets),
                last_seen_at: p.last_seen_at,
            })
            .collect();
        let marked = self.peer_repo.mark_stale_offline(cutoff).await?;
        if let Err(e) = self
            .event_repo
            .prune_before(now_ms - EVENT_RETENTION_MS)
            .await
        {
            tracing::warn!(error = %e, "变更记录保留期清理失败（忽略）");
        }
        Ok(OfflineScanResult { marked, gateways })
    }

    /// 变更记录落库（best-effort：失败仅告警，不影响注册/心跳主流程）。
    async fn record_event(
        &self,
        peer_id: &str,
        user_id: &str,
        field: &str,
        old_value: Option<&str>,
        new_value: Option<&str>,
    ) {
        if let Err(e) = self
            .event_repo
            .insert(peer_id, user_id, field, old_value, new_value)
            .await
        {
            tracing::warn!(peer_id, field, error = %e, "变更记录写入失败（忽略）");
        }
    }

    /// 节点变更记录查询（admin：节点健康监控）。
    pub async fn list_events(
        &self,
        query: &vpn_api_types::peer::PeerEventQuery,
    ) -> Result<Vec<vpn_api_types::peer::PeerEventView>> {
        let limit = query.limit.unwrap_or(50).clamp(1, 200);
        let rows = self
            .event_repo
            .list(query.peer_id.as_deref(), limit)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| vpn_api_types::peer::PeerEventView {
                id: r.id,
                peer_id: r.peer_id,
                device_name: r.device_name,
                username: r.username,
                field: r.field,
                old_value: r.old_value,
                new_value: r.new_value,
                created_at: r.created_at,
            })
            .collect())
    }

    /// Story 5.5：心跳（admin 视角）。同 `heartbeat`，但若 peer 已被强制下线则拒绝。
    ///
    /// 多终端模式：请求带 `wg_public_key`（新客户端）时精确定位该终端打卡，并记录
    /// 客户端上报的健康指标（RTT / 丢包）与 endpoint 变化；不带（旧客户端）时退回
    /// 按用户打卡（该用户全部活跃终端一起打卡，单终端语义）。
    /// 强制下线后客户端下次心跳应失败，提示重新登录。
    pub async fn heartbeat_checked(
        &self,
        user_id: &str,
        req: &PeerHeartbeatRequest,
        now_ms: i64,
    ) -> Result<Vec<String>> {
        Ok(self
            .heartbeat_checked_with_notice(user_id, req, now_ms)
            .await?
            .allowed_routes)
    }

    pub async fn heartbeat_checked_with_notice(
        &self,
        user_id: &str,
        req: &PeerHeartbeatRequest,
        now_ms: i64,
    ) -> Result<HeartbeatResult> {
        self.user_repo.ensure_available(user_id).await?;
        // 与管理员热更新共用锁，避免一条响应混用保存前后的路由和排除规则。
        let _guard = self.peer_route_lock.lock().await;
        let endpoint = req.endpoint.as_deref();
        if let Some(pk) = req.wg_public_key.as_deref() {
            let peer = self
                .peer_repo
                .find_active_by_user_and_pubkey(user_id, pk)
                .await?
                .ok_or(AppError::PeerNotFound)?;
            if peer.status == "force_removed" {
                // 复用 TokenExpired（401）→ 客户端据此提示重新登录。
                return Err(AppError::TokenExpired);
            }
            // Endpoint 变化记录（漫游/出口切换；节点健康监控）。
            if endpoint.is_some() && peer.endpoint.as_deref() != endpoint {
                self.record_event(
                    &peer.id,
                    user_id,
                    "endpoint",
                    peer.endpoint.as_deref(),
                    endpoint,
                )
                .await;
            }
            let affected = self
                .peer_repo
                .touch_heartbeat_by_id(&peer.id, endpoint, req.rtt_ms, req.loss_pct, now_ms)
                .await?;
            if affected == 0 {
                return Err(AppError::PeerNotFound);
            }
            let own = parse_csv_subnets(&peer.routed_subnets);
            let allowed_routes = self.compute_allowed_routes(user_id, &own).await?;
            let recovered_gateway = gateway_recovered_notice(&peer);
            return Ok(HeartbeatResult {
                allowed_routes,
                local_route_bypass: self.local_route_bypass.read().await.clone(),
                recovered_gateway,
            });
        }
        // touch_heartbeat 的 SQL 排除 status='deleted'，但 force_removed 仍会被更新；
        // 故先显式检查活跃 peer 状态。这次查到的 peer 直接复用,避免 heartbeat 内再查一次。
        let peer = self.peer_repo.find_active_by_user(user_id).await?;
        if let Some(p) = &peer {
            if p.status == "force_removed" {
                return Err(AppError::TokenExpired);
            }
            // 旧客户端单终端语义下也记录 endpoint 变化。
            if endpoint.is_some() && p.endpoint.as_deref() != endpoint {
                self.record_event(&p.id, user_id, "endpoint", p.endpoint.as_deref(), endpoint)
                    .await;
            }
        }
        let recovered_gateway = peer.as_ref().and_then(gateway_recovered_notice);
        let own = peer
            .as_ref()
            .map(|p| parse_csv_subnets(&p.routed_subnets))
            .unwrap_or_default();
        let allowed_routes = self
            .heartbeat_with_own(user_id, endpoint, now_ms, &own)
            .await?;
        Ok(HeartbeatResult {
            allowed_routes,
            local_route_bypass: self.local_route_bypass.read().await.clone(),
            recovered_gateway,
        })
    }

    /// Story 5.5：admin 强制下线指定 peer。
    ///
    /// 从 WireGuard runtime 移除 + 把 peers.status 置为 'force_removed'。
    /// peer 不存在 → PeerNotFound。
    pub async fn force_remove(&self, peer_id: &str) -> Result<()> {
        let peer = self
            .peer_repo
            .find_by_id(peer_id)
            .await?
            .ok_or(AppError::PeerNotFound)?;
        self.control.remove_peer(&peer.wg_public_key).await?;
        self.peer_repo.mark_force_removed(peer_id).await?;
        Ok(())
    }

    /// admin 彻底删除指定 peer：摘除 WireGuard peer + 物理删库行 + **回收 VPN IP**。
    ///
    /// 与 [`force_remove`](Self::force_remove)（软删除，保留记录与 IP 占用）不同，
    /// 本方法让节点从列表彻底消失，且释放其 VPN IP 供后续节点复用。peer 不存在 →
    /// PeerNotFound。WireGuard 摘除为 best-effort（已 force_removed 的 peer 可能不在
    /// runtime，不应因此阻塞删除）。
    pub async fn purge(&self, peer_id: &str) -> Result<()> {
        let peer = self
            .peer_repo
            .find_by_id(peer_id)
            .await?
            .ok_or(AppError::PeerNotFound)?;
        // 已下线的 peer 可能已不在 runtime；忽略摘除错误以保证删除可完成。
        let _ = self.control.remove_peer(&peer.wg_public_key).await;
        self.peer_repo.delete_by_id(peer_id).await?;
        // 回收内存 IP 池中的占用（启动回填与 release 共同维护一致性）。
        if let Ok(ip) = peer.vpn_ip.parse::<Ipv4Addr>() {
            self.ip_pool.lock().await.release(ip);
        }
        Ok(())
    }

    /// 用户被**删除**时联动清理其节点:摘除 WireGuard peer + 物理删库 + 回收 VPN IP。
    /// 无活跃 peer 则静默成功(用户可能从未接入)。
    pub async fn purge_by_user(&self, user_id: &str) -> Result<()> {
        // 摘除全部活跃 peer 的 WireGuard runtime（best-effort，可能已不在 runtime）。
        for peer in self.peer_repo.list_active_by_user(user_id).await? {
            let _ = self.control.remove_peer(&peer.wg_public_key).await;
        }
        // 硬删该用户**全部** peer 行（含历史 'deleted' 软删行）并回收各自 IP。必须先于删除
        // users 行：peers.user_id -> users.id 外键无级联，残留任一 peer 行都会让删用户报外键冲突。
        let freed = self.peer_repo.delete_all_by_user(user_id).await?;
        if !freed.is_empty() {
            let mut pool = self.ip_pool.lock().await;
            for ip in &freed {
                if let Ok(p) = ip.parse::<Ipv4Addr>() {
                    pool.release(p);
                }
            }
            tracing::info!(
                user_id,
                count = freed.len(),
                "用户删除:已清除其全部节点并回收 IP"
            );
        }
        Ok(())
    }

    /// 用户被**禁用**时联动踢隧道:摘除 WireGuard peer + 标记 force_removed(保留记录与 IP)。
    /// 重新启用并重连后 force_removed 会被清除而恢复。无活跃 peer 则静默成功。
    /// 飞书状态限制需要可重试摘除，并与注册共用锁，避免刚摘除又被并发注册恢复。
    pub async fn force_remove_for_identity(&self, user_id: &str) -> Result<()> {
        let _guard = self.peer_route_lock.lock().await;
        for peer in self.peer_repo.list_active_by_user(user_id).await? {
            if peer.status == "force_removed" {
                continue;
            }
            self.control.remove_peer(&peer.wg_public_key).await?;
            self.peer_repo.mark_force_removed(&peer.id).await?;
        }
        Ok(())
    }

    pub async fn force_remove_by_user(&self, user_id: &str) -> Result<()> {
        for peer in self.peer_repo.list_active_by_user(user_id).await? {
            // best-effort 摘除：用户已在 update_status 中被禁用并吊销会话，WireGuard 摘除
            // 失败（接口已 down/权限/runtime 无此 peer）不应让禁用接口整体返回 500、
            // 造成“库里已禁用、API 却报错”的不一致。与 purge_by_user 保持一致。
            if let Err(e) = self.control.remove_peer(&peer.wg_public_key).await {
                tracing::warn!(user_id, error = %e, "用户禁用:摘除 WireGuard peer 失败（忽略，仍标记下线）");
            }
            self.peer_repo.mark_force_removed(&peer.id).await?;
            tracing::info!(user_id, peer_id = %peer.id, "用户禁用:已强制下线其节点");
        }
        Ok(())
    }

    /// admin 编辑指定 peer 的路由网段（异地组网）。
    ///
    /// 校验/归一化 CIDR → 持久化 → 重新下发 WireGuard 配置（更新 allowed-ips 与路由）。
    /// peer 不存在 → PeerNotFound；非法 CIDR → Config。
    pub async fn update_peer_routes(
        &self,
        peer_id: &str,
        subnets: &[String],
    ) -> Result<Vec<String>> {
        let _route_guard = self.peer_route_lock.lock().await;
        let peer = self
            .peer_repo
            .find_by_id(peer_id)
            .await?
            .ok_or(AppError::PeerNotFound)?;
        let normalized = normalize_subnets(subnets)?;
        let warnings = self
            .validate_site_routes(&normalized, Some(peer_id), None)
            .await?;
        let old_routed: Vec<String> = peer
            .routed_subnets
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        self.peer_repo
            .update_routed_subnets(peer_id, &normalized.join(","))
            .await?;
        // 重新下发到 WireGuard（仅对未删除/未强制下线的 peer 生效）。
        if peer.status != "deleted" && peer.status != "force_removed" {
            if let Ok(ip) = peer.vpn_ip.parse::<Ipv4Addr>() {
                self.configure_local_peer(&WgPeerConfig {
                    public_key: peer.wg_public_key,
                    vpn_ip: ip,
                    endpoint: None,
                    allowed_subnets: normalized.clone(),
                })
                .await?;
                // 缩减网段：删除被移除网段的残留 OS 路由（best-effort，避免黑洞）。
                // 保留仍被其他活跃网关接管的网段，避免删掉别人正在用的路由。
                let removed: Vec<String> = old_routed
                    .into_iter()
                    .filter(|s| !normalized.contains(s))
                    .collect();
                let removed = self
                    .filter_releasable_routes(removed, Some(peer_id), None)
                    .await?;
                if !removed.is_empty() {
                    let _ = self.control.remove_routes(&removed).await;
                }
            }
        }
        Ok(warnings)
    }

    /// Story 5.5：admin peer 列表（JOIN users）。
    pub async fn list_admin_peers(
        &self,
        query: &vpn_api_types::peer::AdminPeerQuery,
    ) -> Result<vpn_api_types::Page<vpn_api_types::peer::AdminPeerView>> {
        self.list_admin_peers_in(query, None).await
    }

    /// 节点页顶部计数卡片。直接复用列表的筛选与计数逻辑，保证与
    /// `list_admin_peers_in` 对应筛选的 `total` 一致；一次请求返回全部计数。
    pub async fn admin_peer_stats(&self) -> Result<vpn_api_types::peer::AdminPeerStats> {
        use crate::repositories::peer_repo_sqlite::AdminPeerFilter;
        let filter = |patch: fn(&mut AdminPeerFilter)| {
            let mut filter = AdminPeerFilter::default();
            patch(&mut filter);
            filter
        };
        let all = filter(|_| {});
        let online = filter(|f| f.status = Some("online".into()));
        let offline = filter(|f| f.status = Some("offline".into()));
        let site = filter(|f| f.site_gateway = Some("yes".into()));
        let (total, online, offline, site_gateway) = tokio::try_join!(
            self.peer_repo.count_admin(&all),
            self.peer_repo.count_admin(&online),
            self.peer_repo.count_admin(&offline),
            self.peer_repo.count_admin(&site),
        )?;
        Ok(vpn_api_types::peer::AdminPeerStats {
            total: total as u64,
            online: online as u64,
            offline: offline as u64,
            site_gateway: site_gateway as u64,
        })
    }

    /// 同 [`Self::list_admin_peers`]，`peer_ids` 为 Some 时只返回这些节点
    /// （按集群当前网关筛选时由调用方解析出的节点集合）。
    pub async fn list_admin_peers_in(
        &self,
        query: &vpn_api_types::peer::AdminPeerQuery,
        peer_ids: Option<&[String]>,
    ) -> Result<vpn_api_types::Page<vpn_api_types::peer::AdminPeerView>> {
        use crate::repositories::{
            peer_repo_sqlite::{AdminPeerFilter, AdminPeerOrder},
            SortDir,
        };
        let page = query.page.unwrap_or(1).max(1);
        let page_size = query.page_size.unwrap_or(20).clamp(1, 100);
        let filter = AdminPeerFilter {
            search: query.search.clone(),
            status: query.status.clone(),
            user_id: query.user_id.clone(),
            group_id: query.group_id.clone(),
            site_gateway: query.site_gateway.clone(),
            os: query.os.clone(),
            client_version: query.client_version.clone(),
            peer_ids: peer_ids.map(<[String]>::to_vec),
            last_seen_from: query.last_seen_from,
            last_seen_to: query.last_seen_to,
            created_from: query.created_from,
            created_to: query.created_to,
            order_by: AdminPeerOrder::parse(query.order_by.as_deref()),
            order_dir: SortDir::parse(query.order_dir.as_deref()),
            page,
            page_size,
        };
        let total = self.peer_repo.count_admin(&filter).await? as u64;
        let rows = self.peer_repo.list_admin(&filter).await?;
        let items = rows
            .into_iter()
            .map(|r| vpn_api_types::peer::AdminPeerView {
                id: r.id,
                user_id: r.user_id,
                username: r.username,
                email: r.email,
                device_name: r.device_name,
                wg_public_key: r.wg_public_key,
                vpn_ip: r.vpn_ip,
                endpoint: r.endpoint,
                os_info: r.os_info,
                last_seen_at: r.last_seen_at,
                status: r.status,
                created_at: r.created_at,
                routed_subnets: r
                    .routed_subnets
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect(),
                online_since: r.online_since,
                rtt_ms: r.rtt_ms,
                loss_pct: r.loss_pct,
                client_version: r.client_version,
                current_gateway_id: None,
                gateway_quality: None,
            })
            .collect();
        Ok(vpn_api_types::Page::new(items, total, page, page_size))
    }

    /// 服务端公钥（供 system_info 等只读展示用）。
    pub fn server_public_key_string(&self) -> String {
        self.server_public_key().to_string()
    }
}

/// 装配 PeerService（默认 Noop 后端，用于测试 / 无特权环境）。
pub async fn build_peer_service(
    peer_repo: SqlitePeerRepository,
    config_repo: &SqliteSystemConfigRepository,
    subnet: Ipv4Net,
    server_endpoint: String,
) -> Result<PeerService> {
    build_peer_service_with_backend(
        peer_repo,
        config_repo,
        subnet,
        server_endpoint,
        "noop",
        "wg0",
        51820,
        Vec::new(),
    )
    .await
}

/// 装配 PeerService，可选 WireGuard 后端。
///
/// `backend`：`"kernel"` 使用 Linux 内核 WireGuard（需内核 WG 模块 + root/CAP_NET_ADMIN + `wg`）；
/// `"userspace"` 使用用户态 `wireguard-go`（仅需 `/dev/net/tun`，适配无内核 WG 的老内核）；
/// 其余值（含 `"noop"`）使用无副作用的记账实现。
#[allow(clippy::too_many_arguments)]
pub async fn build_peer_service_with_backend(
    peer_repo: SqlitePeerRepository,
    config_repo: &SqliteSystemConfigRepository,
    subnet: Ipv4Net,
    server_endpoint: String,
    backend: &str,
    iface: &str,
    listen_port: u16,
    server_routes: Vec<String>,
) -> Result<PeerService> {
    // 1. load-or-generate 服务端 WG 密钥（私钥 + 公钥都需要）
    let (private_key, public_key) = match config_repo.get(KEY_SERVER_WG_PRIVATE).await? {
        Some(private) => {
            let public = public_key_from_private(&private)?;
            (private, public)
        }
        None => {
            let kp = generate_keypair();
            config_repo
                .set(KEY_SERVER_WG_PRIVATE, &kp.private_key)
                .await?;
            config_repo
                .set(KEY_SERVER_WG_PUBLIC, &kp.public_key)
                .await?;
            (kp.private_key, kp.public_key)
        }
    };

    // 2. 构造 IpPool 并用现存 peers 回填
    let mut ip_pool = IpPool::new(subnet);
    for ip_str in peer_repo.list_active_vpn_ips().await? {
        match ip_str.parse::<Ipv4Addr>() {
            Ok(ip) => ip_pool.mark_used(ip),
            Err(e) => {
                tracing::warn!(vpn_ip = %ip_str, error = %e, "peers 表中存在非法 vpn_ip，回填跳过")
            }
        }
    }

    // 3. 选择 WireGuard 后端 → 解析为按序尝试的 mode 列表：
    //    - "kernel"：仅内核 WireGuard（需内核模块）
    //    - "userspace"：仅用户态 wireguard-go（无内核模块亦可，适配老内核）
    //    - "auto"：先内核、失败回退用户态（现代机器走快的内核态，老内核自动降级）
    //    - 其余（含 "noop"）：无副作用记账实现
    let modes: &[WgMode] = match backend {
        "kernel" => &[WgMode::Kernel],
        "userspace" => &[WgMode::Userspace],
        "auto" => &[WgMode::Kernel, WgMode::Userspace],
        _ => &[],
    };
    let control: Arc<dyn WireGuardControl> = if !modes.is_empty() {
        let server_addr = ip_pool
            .server_addr()
            .ok_or_else(|| AppError::WireGuard("子网无可用服务端地址".to_string()))?;
        // 依次尝试各 mode，第一个成功即采用；最后一个仍失败则向上报错。
        let mut started: Option<(KernelWireGuardControl, WgMode)> = None;
        for (idx, &mode) in modes.iter().enumerate() {
            match KernelWireGuardControl::start(
                iface,
                &private_key,
                &public_key,
                server_addr,
                subnet.prefix_len(),
                listen_port,
                mode,
            )
            .await
            {
                Ok(kc) => {
                    started = Some((kc, mode));
                    break;
                }
                Err(e) if idx + 1 < modes.len() => {
                    tracing::warn!(?mode, error = %e, "WireGuard 后端启动失败，回退下一后端");
                }
                Err(e) => return Err(e),
            }
        }
        let (kc, mode) = started.expect("modes 非空且失败已处理");
        // 启动恢复：把已存在的 active peers 重新下发到接口
        for (pubkey, ip_str, subnets_csv) in peer_repo.list_active_peer_keys().await? {
            if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                let cfg = WgPeerConfig {
                    public_key: pubkey,
                    vpn_ip: ip,
                    endpoint: None,
                    allowed_subnets: subnets_csv
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .collect(),
                };
                if let Err(e) = kc.configure_peer(&cfg).await {
                    tracing::warn!(error = %e, "启动恢复 peer 配置失败");
                }
            }
        }
        tracing::info!(iface, ?mode, "使用 WireGuard 后端（真实隧道）");
        Arc::new(kc)
    } else {
        tracing::info!("使用 Noop WireGuard 后端（无真实隧道）");
        Arc::new(NoopWireGuardControl::new(public_key))
    };

    // 服务端 LAN 网段：DB 中持久化的值优先（admin 可运行时改）；缺省时用启动传入的
    // `VPN_SERVER_ROUTES` 默认值并落库一次作为初始种子。
    let effective_routes = match config_repo.get(KEY_SERVER_ROUTES).await? {
        // DB 中的值理应已由 set_server_routes 归一化,这里再过一遍兜底(幂等)。
        Some(csv) => {
            let raw: Vec<String> = csv
                .split(',')
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
            normalize_server_routes_lenient(&raw)
        }
        // 首次启动:用 VPN_SERVER_ROUTES 默认值,**归一化后**落库一次作为种子
        // (拒绝 0.0.0.0/0 与非法 CIDR,避免 env 旁路绕过校验)。
        None => {
            let normalized = normalize_server_routes_lenient(&server_routes);
            if !normalized.is_empty() {
                config_repo
                    .set(KEY_SERVER_ROUTES, &normalized.join(","))
                    .await?;
            }
            normalized
        }
    };

    let user_group_repo = SqliteUserGroupRepository::new(config_repo.pool().clone());
    let user_repo = SqliteUserRepository::new(config_repo.pool().clone());
    let event_repo = SqlitePeerEventRepository::new(config_repo.pool().clone());

    Ok(PeerService::new(
        peer_repo,
        config_repo.clone(),
        user_group_repo,
        user_repo,
        event_repo,
        control,
        ip_pool,
        server_endpoint,
        effective_routes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sqlx::SqlitePool;
    use std::str::FromStr;
    use vpn_wireguard::NoopWireGuardControl;

    async fn setup_pool() -> SqlitePool {
        let url = format!(
            "sqlite:file:peer_service_test_{}?mode=memory&cache=private",
            Uuid::new_v4()
        );
        let opts = SqliteConnectOptions::from_str(&url).unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();
        sqlx::query(
            r#"INSERT INTO users (id, username, email, password_hash, role, status, must_change_password, created_at, updated_at)
               VALUES ('user-1', 'alice', 'a@e.com', 'h', 'user', 'active', 0, 0, 0),
                      ('user-2', 'bob', 'b@e.com', 'h', 'user', 'active', 0, 0, 0)"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    fn service(pool: SqlitePool) -> PeerService {
        let pool_net: Ipv4Net = "10.8.0.0/24".parse().unwrap();
        let ip_pool = IpPool::new(pool_net);
        let control = Arc::new(NoopWireGuardControl::new("SERVER_PUB"));
        PeerService::new(
            SqlitePeerRepository::new(pool.clone()),
            SqliteSystemConfigRepository::new(pool.clone()),
            SqliteUserGroupRepository::new(pool.clone()),
            SqliteUserRepository::new(pool.clone()),
            SqlitePeerEventRepository::new(pool),
            control,
            ip_pool,
            "vpn.example.com:51820".to_string(),
            Vec::new(),
        )
    }

    #[tokio::test]
    async fn feishu_blocking_removes_bound_peer_but_preserves_unbound_manual_peer() {
        let pool = setup_pool().await;
        let svc = service(pool.clone());
        svc.register("user-1", &reg("PK1")).await.unwrap();
        svc.register("user-2", &reg("PK2")).await.unwrap();
        sqlx::query("INSERT INTO external_identities VALUES('feishu','union1','user-1',0)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO feishu_user_states(subject,app_id,status,blocked) VALUES('union1','app','frozen',1)").execute(&pool).await.unwrap();
        assert!(matches!(
            svc.register("user-1", &reg("PK1")).await,
            Err(AppError::AccountDisabled)
        ));
        assert!(matches!(
            svc.heartbeat_checked_with_notice("user-1", &hb(Some("PK1"), None), 1)
                .await,
            Err(AppError::AccountDisabled)
        ));
        svc.force_remove_for_identity("user-1").await.unwrap();
        assert_eq!(
            svc.peer_repo.list_active_by_user("user-1").await.unwrap()[0].status,
            "force_removed"
        );
        assert_ne!(
            svc.peer_repo.list_active_by_user("user-2").await.unwrap()[0].status,
            "force_removed"
        );
        svc.register("user-2", &reg("PK2")).await.unwrap();
        svc.heartbeat_checked_with_notice("user-2", &hb(Some("PK2"), None), 1)
            .await
            .unwrap();
        let keys = svc.peer_repo.list_active_peer_keys().await.unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].0, "PK2");
    }

    fn service_with_server_routes(pool: SqlitePool, routes: Vec<String>) -> PeerService {
        let ip_pool = IpPool::new("10.8.0.0/24".parse().unwrap());
        PeerService::new(
            SqlitePeerRepository::new(pool.clone()),
            SqliteSystemConfigRepository::new(pool.clone()),
            SqliteUserGroupRepository::new(pool.clone()),
            SqliteUserRepository::new(pool.clone()),
            SqlitePeerEventRepository::new(pool),
            Arc::new(NoopWireGuardControl::new("SERVER_PUB")),
            ip_pool,
            "vpn.example.com:51820".to_string(),
            routes,
        )
    }

    /// 心跳请求便捷构造（测试用）。
    fn hb(pk: Option<&str>, endpoint: Option<&str>) -> PeerHeartbeatRequest {
        PeerHeartbeatRequest {
            endpoint: endpoint.map(|s| s.to_string()),
            wg_public_key: pk.map(|s| s.to_string()),
            rtt_ms: None,
            loss_pct: None,
        }
    }

    #[tokio::test]
    async fn server_routes_propagate_to_client_allowed_routes() {
        let svc =
            service_with_server_routes(setup_pool().await, vec!["172.31.100.0/24".to_string()]);
        let resp = svc.register("user-1", &reg("PK1")).await.unwrap();
        assert!(resp.allowed_routes.contains(&"10.8.0.0/24".to_string()));
        assert!(resp.allowed_routes.contains(&"172.31.100.0/24".to_string()));
    }

    #[tokio::test]
    async fn network_settings_snapshot_propagates_to_new_registration() {
        let settings = Arc::new(RwLock::new(NetworkSettings {
            mode: vpn_api_types::system::NetworkMtuMode::Auto,
            default_mtu: 1340,
            min_mtu: 1280,
            max_mtu: 1400,
        }));
        let svc = service(setup_pool().await).with_network_settings(settings.clone());
        let first = svc.register("user-1", &reg("PK-MTU-1")).await.unwrap();
        assert_eq!(first.network_settings.as_ref().unwrap().default_mtu, 1340);

        settings.write().await.default_mtu = 1360;
        let reconnected = svc.register("user-1", &reg("PK-MTU-2")).await.unwrap();
        assert_eq!(
            reconnected.network_settings.as_ref().unwrap().default_mtu,
            1360
        );
    }

    #[tokio::test]
    async fn bypass_rules_reach_registration_and_both_heartbeat_variants_with_hot_clear() {
        let rules = vec![LocalRouteBypassRule {
            local_subnets: vec!["192.168.187.0/24".into()],
            excluded_routes: vec!["192.168.188.0/24".into()],
        }];
        let shared = Arc::new(RwLock::new(rules.clone()));
        let svc = service(setup_pool().await).with_local_route_bypass(shared.clone());
        let registered = svc.register("user-1", &reg("PK-LAN-1")).await.unwrap();
        assert_eq!(registered.local_route_bypass, rules);
        for public_key in [Some("PK-LAN-1"), None] {
            let heartbeat = svc
                .heartbeat_checked_with_notice("user-1", &hb(public_key, None), 100)
                .await
                .unwrap();
            assert_eq!(heartbeat.local_route_bypass, rules);
        }
        shared.write().await.clear();
        let heartbeat = svc
            .heartbeat_checked_with_notice("user-1", &hb(Some("PK-LAN-1"), None), 200)
            .await
            .unwrap();
        assert!(heartbeat.local_route_bypass.is_empty());
        let reconnected = svc.register("user-1", &reg("PK-LAN-1")).await.unwrap();
        assert!(reconnected.local_route_bypass.is_empty());
    }

    #[tokio::test]
    async fn pending_subnet_change_blocks_registration_until_restart() {
        let gate = Arc::new(AtomicBool::new(true));
        let svc = service(setup_pool().await).with_registration_gate(gate);
        let error = svc
            .register("user-1", &reg("PK-BLOCKED"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("等待服务端重启"));
        assert!(svc
            .peer_repo
            .list_active_by_user("user-1")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn group_routes_override_global_for_member() {
        let pool = setup_pool().await;
        // 建组 g1 = 192.168.50.0/24,把 user-1 放进组;user-2 不分组。
        let groups = SqliteUserGroupRepository::new(pool.clone());
        groups.insert("g1", "ops", "192.168.50.0/24").await.unwrap();
        groups
            .set_groups("user-1", &["g1".to_string()])
            .await
            .unwrap();

        // 全局默认 = 10.99.0.0/24。
        let svc = service_with_server_routes(pool, vec!["10.99.0.0/24".to_string()]);

        // 组成员:拿到组网段,**不含**全局默认;VPN 子网恒含。
        let r1 = svc.register("user-1", &reg("PKA")).await.unwrap();
        assert!(r1.allowed_routes.contains(&"10.8.0.0/24".to_string()));
        assert!(r1.allowed_routes.contains(&"192.168.50.0/24".to_string()));
        assert!(!r1.allowed_routes.contains(&"10.99.0.0/24".to_string()));

        // 未分组成员:回退全局默认,不含组网段。
        let r2 = svc.register("user-2", &reg("PKB")).await.unwrap();
        assert!(r2.allowed_routes.contains(&"10.99.0.0/24".to_string()));
        assert!(!r2.allowed_routes.contains(&"192.168.50.0/24".to_string()));
    }

    #[tokio::test]
    async fn purge_by_user_removes_peer_and_releases_ip() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PKX")).await.unwrap();
        assert!(svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .is_some());
        svc.purge_by_user("user-1").await.unwrap();
        assert!(svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .is_none());
        // IP 已回收:再次注册仍成功。
        let r = svc.register("user-1", &reg("PKY")).await.unwrap();
        assert!(!r.vpn_ip.is_empty());
    }

    #[tokio::test]
    async fn purge_by_user_without_peer_is_noop() {
        let svc = service(setup_pool().await);
        svc.purge_by_user("user-2").await.unwrap();
    }

    #[tokio::test]
    async fn force_remove_by_user_marks_force_removed() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PKZ")).await.unwrap();
        svc.force_remove_by_user("user-1").await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.status, "force_removed");
    }

    #[tokio::test]
    async fn set_server_routes_normalizes_persists_and_affects_new_registrations() {
        let svc = service(setup_pool().await);
        // 初始无服务端网段
        assert!(svc.server_routes().await.is_empty());
        // 设置（含需规整的主机位 + 去重）
        let saved = svc
            .set_server_routes(&[
                "192.168.50.10/24".to_string(),
                "192.168.50.0/24".to_string(),
            ])
            .await
            .unwrap();
        assert_eq!(saved, vec!["192.168.50.0/24".to_string()]);
        assert_eq!(
            svc.server_routes().await,
            vec!["192.168.50.0/24".to_string()]
        );
        // 新注册的客户端 allowed_routes 立即含新网段
        let resp = svc.register("user-1", &reg("PK1")).await.unwrap();
        assert!(resp.allowed_routes.contains(&"192.168.50.0/24".to_string()));
    }

    #[tokio::test]
    async fn set_server_routes_rejects_invalid_cidr() {
        let svc = service(setup_pool().await);
        let err = svc
            .set_server_routes(&["not-a-cidr".to_string()])
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[tokio::test]
    async fn obfs_enabled_rejects_client_without_capability() {
        let transport = crate::config::ObfsConfig {
            bind_addr: "127.0.0.1:47358".into(),
            public_endpoint: "vpn.example.com:47358".into(),
            mode: vpn_api_types::peer::ObfsMode::LowOverheadV1,
            path_mtu: 1500,
            psk: Zeroizing::new([7u8; 32]),
            max_sessions: 4096,
            new_sessions_per_ip_per_minute: 20,
            session_idle_secs: 180,
        };
        let svc = service(setup_pool().await).with_obfs_transport(Some(&transport));
        let mut request = reg("PK1");
        request.capabilities.clear();
        let error = svc.register("user-1", &request).await.unwrap_err();
        assert!(matches!(error, AppError::Validation(message) if message.contains("obfs-v1")));
    }

    fn reg(pk: &str) -> PeerRegisterRequest {
        PeerRegisterRequest {
            wg_public_key: pk.to_string(),
            device_name: "MBP".to_string(),
            os_info: Some("macOS".to_string()),
            client_version: None,
            capabilities: vec!["obfs-v1".to_string()],
        }
    }

    fn reg_named(pk: &str, device: &str) -> PeerRegisterRequest {
        PeerRegisterRequest {
            wg_public_key: pk.to_string(),
            device_name: device.to_string(),
            os_info: None,
            client_version: None,
            capabilities: vec!["obfs-v1".to_string()],
        }
    }

    async fn set_max_devices(pool: &SqlitePool, user_id: &str, n: i64) {
        sqlx::query("UPDATE users SET max_devices = ?1 WHERE id = ?2")
            .bind(n)
            .bind(user_id)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn dns_registration_payload_is_global_fixed_size_and_disabled_is_absent() {
        use vpn_api_types::system::{DnsForwardRule, DnsStaticRecord};

        let dns = Arc::new(RwLock::new(DnsNetworkSettings {
            mode: ClientDnsMode::Global,
            default_upstreams: vec!["223.5.5.5:53".into()],
            ..Default::default()
        }));
        let svc = service(setup_pool().await).with_dns_settings(dns.clone());
        let initial = svc.register("user-1", &reg("PK1")).await.unwrap();
        let expected = serde_json::json!({"server": "10.8.0.1", "mode": "global"});
        assert_eq!(
            serde_json::to_value(initial.dns.as_ref().unwrap()).unwrap(),
            expected
        );
        {
            let mut settings = dns.write().await;
            settings.forward_rules = (0..64)
                .map(|index| DnsForwardRule {
                    domain: format!("zone{index}.internal.example.com"),
                    upstreams: vec!["10.0.0.53:53".into()],
                })
                .collect();
            settings.static_records = (0..256)
                .map(|index| DnsStaticRecord {
                    name: format!("host{index}.internal.example.com"),
                    address: "10.0.0.10".parse().unwrap(),
                    ttl: 300,
                })
                .collect();
            assert!(settings.validate().is_ok());
        }
        let large = svc.register("user-1", &reg("PK1")).await.unwrap();
        assert_eq!(serde_json::to_value(large.dns.unwrap()).unwrap(), expected);
        assert_eq!(large.allowed_routes, initial.allowed_routes);
        dns.write().await.mode = ClientDnsMode::Disabled;
        let disabled = svc.register("user-1", &reg("PK1")).await.unwrap();
        assert!(disabled.dns.is_none());
        assert!(serde_json::to_value(disabled).unwrap().get("dns").is_none());
    }

    #[tokio::test]
    async fn multi_device_within_limit_gets_distinct_ips() {
        let pool = setup_pool().await;
        let svc = service(pool.clone());
        set_max_devices(&pool, "user-1", 2).await;
        let r1 = svc
            .register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        let r2 = svc
            .register("user-1", &reg_named("PK2", "iPhone"))
            .await
            .unwrap();
        assert_ne!(r1.vpn_ip, r2.vpn_ip);
        assert_eq!(
            svc.peer_repo
                .list_active_by_user("user-1")
                .await
                .unwrap()
                .len(),
            2
        );
        // 同名终端重注册（重启后换了公钥）→ 复用原 IP，不新占槽位。
        let r1b = svc
            .register("user-1", &reg_named("PK1b", "MBP"))
            .await
            .unwrap();
        assert_eq!(r1.vpn_ip, r1b.vpn_ip);
        assert_eq!(
            svc.peer_repo
                .list_active_by_user("user-1")
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn register_over_limit_takes_over_oldest_offline_device() {
        // 默认上限 1：新终端顶掉离线的旧终端（复用其 IP，保持旧版自助语义）。
        let svc = service(setup_pool().await);
        let r1 = svc
            .register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        let old_peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&old_peer.id, &["192.168.188.0/24".to_string()])
            .await
            .unwrap();
        let r2 = svc
            .register("user-1", &reg_named("PK2", "iPhone"))
            .await
            .unwrap();
        assert_eq!(r1.vpn_ip, r2.vpn_ip);
        assert!(!r2.allowed_routes.contains(&"192.168.188.0/24".to_string()));
        let peers = svc.peer_repo.list_active_by_user("user-1").await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].device_name, "iPhone");
        assert!(peers[0].routed_subnets.is_empty());
    }

    #[tokio::test]
    async fn register_over_limit_rejected_when_all_online() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        // 打卡使其在线 → 槽位不可被接管。
        svc.heartbeat_checked("user-1", &hb(Some("PK1"), None), 1000)
            .await
            .unwrap();
        let err = svc
            .register("user-1", &reg_named("PK2", "iPhone"))
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[tokio::test]
    async fn heartbeat_with_pubkey_touches_only_that_device() {
        let pool = setup_pool().await;
        let svc = service(pool.clone());
        set_max_devices(&pool, "user-1", 2).await;
        svc.register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        svc.register("user-1", &reg_named("PK2", "iPhone"))
            .await
            .unwrap();
        svc.heartbeat_checked("user-1", &hb(Some("PK1"), None), 1000)
            .await
            .unwrap();
        let peers = svc.peer_repo.list_active_by_user("user-1").await.unwrap();
        let mbp = peers.iter().find(|p| p.device_name == "MBP").unwrap();
        let phone = peers.iter().find(|p| p.device_name == "iPhone").unwrap();
        assert_eq!(mbp.status, "online");
        assert_eq!(phone.status, "offline");
        // 未注册的公钥打卡 → PeerNotFound（客户端据此重新注册）。
        let err = svc
            .heartbeat_checked("user-1", &hb(Some("PKX"), None), 2000)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::PeerNotFound));
    }

    #[tokio::test]
    async fn delete_me_removes_all_devices() {
        let pool = setup_pool().await;
        let svc = service(pool.clone());
        set_max_devices(&pool, "user-1", 2).await;
        svc.register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        svc.register("user-1", &reg_named("PK2", "iPhone"))
            .await
            .unwrap();
        svc.delete_me("user-1").await.unwrap();
        assert!(svc
            .peer_repo
            .list_active_by_user("user-1")
            .await
            .unwrap()
            .is_empty());
        assert!(svc.control.list_peers().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn heartbeat_stores_health_metrics_and_online_since() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        let req = PeerHeartbeatRequest {
            endpoint: Some("1.2.3.4:9".into()),
            wg_public_key: Some("PK1".into()),
            rtt_ms: Some(42),
            loss_pct: Some(5.0),
        };
        svc.heartbeat_checked("user-1", &req, 1000).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user_and_pubkey("user-1", "PK1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.rtt_ms, Some(42));
        assert_eq!(peer.loss_pct, Some(5.0));
        assert_eq!(peer.online_since, Some(1000));

        // 持续在线：online_since 保持首次上线时刻；指标更新。
        let req2 = PeerHeartbeatRequest {
            rtt_ms: Some(55),
            ..req.clone()
        };
        svc.heartbeat_checked("user-1", &req2, 31_000)
            .await
            .unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user_and_pubkey("user-1", "PK1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.online_since, Some(1000));
        assert_eq!(peer.rtt_ms, Some(55));

        // 离线扫描后 online_since 清空；重新上线则重置为新时刻。
        svc.scan_offline(31_000 + OFFLINE_THRESHOLD_MS + 1)
            .await
            .unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user_and_pubkey("user-1", "PK1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.status, "offline");
        assert_eq!(peer.online_since, None);
        svc.heartbeat_checked("user-1", &req, 200_000)
            .await
            .unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user_and_pubkey("user-1", "PK1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.online_since, Some(200_000));
    }

    #[tokio::test]
    async fn register_stores_client_version_and_records_events() {
        let svc = service(setup_pool().await);
        let req1 = PeerRegisterRequest {
            wg_public_key: "PK1".into(),
            device_name: "MBP".into(),
            os_info: Some("macOS 14".into()),
            client_version: Some("0.1.0".into()),
            capabilities: vec!["obfs-v1".to_string()],
        };
        svc.register("user-1", &req1).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.client_version.as_deref(), Some("0.1.0"));

        // 新终端 → 记 vpn_ip 事件。
        let q = vpn_api_types::peer::PeerEventQuery {
            peer_id: None,
            limit: None,
        };
        let events = svc.list_events(&q).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field, "vpn_ip");
        assert_eq!(events[0].new_value.as_deref(), Some(&*peer.vpn_ip));

        // OS 升级 + 版本升级 → 各记一条变更。
        let req2 = PeerRegisterRequest {
            os_info: Some("macOS 15".into()),
            client_version: Some("0.2.0".into()),
            ..req1
        };
        svc.register("user-1", &req2).await.unwrap();
        let events = svc.list_events(&q).await.unwrap();
        let fields: Vec<&str> = events.iter().map(|e| e.field.as_str()).collect();
        assert!(fields.contains(&"os_info"));
        assert!(fields.contains(&"client_version"));
        let os_ev = events.iter().find(|e| e.field == "os_info").unwrap();
        assert_eq!(os_ev.old_value.as_deref(), Some("macOS 14"));
        assert_eq!(os_ev.new_value.as_deref(), Some("macOS 15"));

        // 按 peer 过滤。
        let q_peer = vpn_api_types::peer::PeerEventQuery {
            peer_id: Some(peer.id.clone()),
            limit: Some(10),
        };
        assert_eq!(svc.list_events(&q_peer).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn heartbeat_endpoint_change_records_event() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        svc.heartbeat_checked("user-1", &hb(Some("PK1"), Some("1.1.1.1:1")), 1000)
            .await
            .unwrap();
        svc.heartbeat_checked("user-1", &hb(Some("PK1"), Some("1.1.1.1:1")), 2000)
            .await
            .unwrap();
        // 同 endpoint 重复心跳不重复记录；变更才记录。
        svc.heartbeat_checked("user-1", &hb(Some("PK1"), Some("2.2.2.2:2")), 3000)
            .await
            .unwrap();
        let q = vpn_api_types::peer::PeerEventQuery {
            peer_id: None,
            limit: None,
        };
        let endpoint_events: Vec<_> = svc
            .list_events(&q)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.field == "endpoint")
            .collect();
        assert_eq!(endpoint_events.len(), 2);
        // 时间倒序：最新的是 1.1.1.1:1 → 2.2.2.2:2。
        assert_eq!(endpoint_events[0].old_value.as_deref(), Some("1.1.1.1:1"));
        assert_eq!(endpoint_events[0].new_value.as_deref(), Some("2.2.2.2:2"));
        assert_eq!(endpoint_events[1].old_value, None);
    }

    #[tokio::test]
    async fn force_remove_by_user_marks_all_devices() {
        let pool = setup_pool().await;
        let svc = service(pool.clone());
        set_max_devices(&pool, "user-1", 2).await;
        svc.register("user-1", &reg_named("PK1", "MBP"))
            .await
            .unwrap();
        svc.register("user-1", &reg_named("PK2", "iPhone"))
            .await
            .unwrap();
        svc.force_remove_by_user("user-1").await.unwrap();
        let peers = svc.peer_repo.list_active_by_user("user-1").await.unwrap();
        assert_eq!(peers.len(), 2);
        assert!(peers.iter().all(|p| p.status == "force_removed"));
        assert!(svc.control.list_peers().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn admin_routes_reject_invalid_subnet() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        let err = svc
            .update_peer_routes(&peer.id, &["not-a-cidr".to_string()])
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[tokio::test]
    async fn site_to_site_routes_are_access_controlled() {
        let svc = service(setup_pool().await);
        // 管理员为站点网关 B 配置 LAN 192.168.20.0/24（会被归一化）。
        svc.register("user-2", &reg_named("PKB", "GW"))
            .await
            .unwrap();
        let gateway = svc
            .peer_repo
            .find_active_by_user("user-2")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&gateway.id, &["192.168.20.5/24".to_string()])
            .await
            .unwrap();
        // 访问控制：未在 server_routes / 组路由中放行该 LAN 的客户端 A，只拿到 VPN 子网，
        // 拿不到 B 的站点 LAN（站点 LAN 不再无差别下发给所有客户端）。
        let resp_a = svc.register("user-1", &reg("PKA")).await.unwrap();
        assert!(resp_a.allowed_routes.contains(&"10.8.0.0/24".to_string()));
        assert!(!resp_a
            .allowed_routes
            .contains(&"192.168.20.0/24".to_string()));
        // 把该 LAN 配进全局 server_routes（A 未分组 → 回退 server_routes）后，A 重连即可拿到。
        svc.set_server_routes(&["192.168.20.0/24".to_string()])
            .await
            .unwrap();
        let resp_a2 = svc.register("user-1", &reg("PKA")).await.unwrap();
        assert!(resp_a2
            .allowed_routes
            .contains(&"192.168.20.0/24".to_string()));
        // B 的下载配置不应把自己的 LAN 再路由进隧道（排除自报）。
        let conf_b = svc.render_config("user-2").await.unwrap();
        assert!(conf_b.content.contains("10.8.0.0/24"));
        assert!(!conf_b.content.contains("192.168.20.0/24"));
    }

    #[tokio::test]
    async fn admin_routes_allow_overlapping_site_subnet_with_warning() {
        let svc = service(setup_pool().await);
        svc.register("user-2", &reg_named("PKB", "GW-B"))
            .await
            .unwrap();
        let gateway_b = svc
            .peer_repo
            .find_active_by_user("user-2")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&gateway_b.id, &["192.168.20.0/24".to_string()])
            .await
            .unwrap();

        svc.register("user-1", &reg_named("PKC", "GW-C"))
            .await
            .unwrap();
        let gateway_c = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        let warnings = svc
            .update_peer_routes(&gateway_c.id, &["192.168.0.0/16".to_string()])
            .await
            .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("更具体的网段优先"));
        let saved = svc
            .peer_repo
            .find_by_id(&gateway_c.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.routed_subnets, "192.168.0.0/16");
        svc.register("user-1", &reg_named("PKC2", "GW-C"))
            .await
            .unwrap();
        let warnings = svc
            .update_peer_routes(&gateway_c.id, &["192.168.20.0/24".to_string()])
            .await
            .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("网段完全相同"));
        let warnings = svc
            .update_peer_routes(&gateway_c.id, &["192.168.30.0/24".to_string()])
            .await
            .unwrap();
        assert!(warnings.is_empty());
    }

    #[tokio::test]
    async fn admin_routes_reject_default_route_subnet() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        // 0.0.0.0/0（全隧道）暂不支持，路由校验处直接拒绝，避免用户态客户端回环瘫痪。
        let err = svc
            .update_peer_routes(&peer.id, &["0.0.0.0/0".to_string()])
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[tokio::test]
    async fn admin_routes_reject_subnet_overlapping_vpn_subnet() {
        let svc = service(setup_pool().await); // VPN 子网 10.8.0.0/24
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let peer1 = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        // 站点网段落在 VPN 子网内部（10.8.0.128/25）→ 拒绝。
        let err = svc
            .update_peer_routes(&peer1.id, &["10.8.0.128/25".to_string()])
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
        // 精确等于 VPN 子网亦拒绝。
        svc.register("user-2", &reg("PK2")).await.unwrap();
        let peer2 = svc
            .peer_repo
            .find_active_by_user("user-2")
            .await
            .unwrap()
            .unwrap();
        let err = svc
            .update_peer_routes(&peer2.id, &["10.8.0.0/24".to_string()])
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[tokio::test]
    async fn purge_by_user_clears_all_rows_so_user_delete_is_fk_safe() {
        let pool = setup_pool().await; // 已 seed users user-1 / user-2（FK 默认开启）
        let svc = service(pool.clone());
        // 注册 → 软删 → 再注册：user-1 名下出现一条 'deleted' 行 + 一条活跃行。
        svc.register("user-1", &reg("PK1")).await.unwrap();
        svc.peer_repo.mark_deleted_by_user("user-1").await.unwrap();
        svc.register("user-1", &reg("PK2")).await.unwrap();
        let before: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM peers WHERE user_id = 'user-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(before.0, 2);
        // 残留 peer 行时直接删 users 触发外键冲突（peers.user_id -> users.id 无级联）。
        assert!(sqlx::query("DELETE FROM users WHERE id = 'user-1'")
            .execute(&pool)
            .await
            .is_err());
        // purge_by_user 硬删其**全部** peer 行（任意状态）。
        svc.purge_by_user("user-1").await.unwrap();
        let after: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM peers WHERE user_id = 'user-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after.0, 0);
        // 现在删除 users 行不再外键冲突。
        sqlx::query("DELETE FROM users WHERE id = 'user-1'")
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn register_allocates_new_ip() {
        let svc = service(setup_pool().await);
        let resp = svc.register("user-1", &reg("PK1")).await.unwrap();
        assert_eq!(resp.vpn_ip, "10.8.0.2");
        assert_eq!(resp.server_public_key, "SERVER_PUB");
        assert_eq!(resp.server_endpoint, "vpn.example.com:51820");
        assert_eq!(resp.vpn_subnet, "10.8.0.0/24");
        assert_eq!(svc.control.list_peers().await.unwrap(), vec!["PK1"]);
    }

    #[tokio::test]
    async fn register_reuses_ip_for_same_user() {
        let svc = service(setup_pool().await);
        let r1 = svc.register("user-1", &reg("PK1")).await.unwrap();
        // 重新注册（换公钥）→ 同 IP
        let r2 = svc.register("user-1", &reg("PK2")).await.unwrap();
        assert_eq!(r1.vpn_ip, r2.vpn_ip);
        let row = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.wg_public_key, "PK2");
    }

    #[tokio::test]
    async fn register_different_users_get_different_ips() {
        let svc = service(setup_pool().await);
        let r1 = svc.register("user-1", &reg("PK1")).await.unwrap();
        let r2 = svc.register("user-2", &reg("PK2")).await.unwrap();
        assert_ne!(r1.vpn_ip, r2.vpn_ip);
    }

    #[tokio::test]
    async fn register_duplicate_public_key_releases_ip() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        // user-2 用 user-1 已占公钥 → DuplicateResource，且 IP 应被归还
        let err = svc.register("user-2", &reg("PK1")).await.unwrap_err();
        assert!(matches!(err, AppError::DuplicateResource(_)));
        // 归还后，user-2 用新公钥应能拿到本应分配的那个 IP（10.8.0.3）
        let r = svc.register("user-2", &reg("PK2")).await.unwrap();
        assert_eq!(r.vpn_ip, "10.8.0.3");
    }

    #[tokio::test]
    async fn heartbeat_unknown_user_returns_peer_not_found() {
        let svc = service(setup_pool().await);
        let err = svc.heartbeat("user-1", None, 1000).await.unwrap_err();
        assert!(matches!(err, AppError::PeerNotFound));
    }

    #[tokio::test]
    async fn heartbeat_sets_online() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        svc.heartbeat("user-1", Some("1.2.3.4:99"), 1000)
            .await
            .unwrap();
        let row = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "online");
    }

    #[tokio::test]
    async fn render_config_contains_interface_and_peer_ip() {
        let svc = service(setup_pool().await);
        let resp = svc.register("user-1", &reg("PK1")).await.unwrap();
        let dl = svc.render_config("user-1").await.unwrap();
        assert_eq!(dl.filename, "vpn.conf");
        assert!(dl.content.contains("[Interface]"));
        assert!(dl
            .content
            .contains(&format!("Address = {}/24", resp.vpn_ip)));
        assert!(dl.content.contains("PublicKey = SERVER_PUB"));
        assert!(dl.content.contains("Endpoint = vpn.example.com:51820"));
        assert!(dl.content.contains(CLIENT_PRIVATE_KEY_PLACEHOLDER));
    }

    #[tokio::test]
    async fn render_config_unknown_user_returns_peer_not_found() {
        let svc = service(setup_pool().await);
        let err = svc.render_config("user-1").await.unwrap_err();
        assert!(matches!(err, AppError::PeerNotFound));
    }

    #[tokio::test]
    async fn delete_me_removes_peer_from_control_and_active() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        svc.delete_me("user-1").await.unwrap();
        assert!(svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .is_none());
        assert!(svc.control.list_peers().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_me_unknown_returns_peer_not_found() {
        let svc = service(setup_pool().await);
        let err = svc.delete_me("user-1").await.unwrap_err();
        assert!(matches!(err, AppError::PeerNotFound));
    }

    #[tokio::test]
    async fn register_after_delete_keeps_same_ip() {
        let svc = service(setup_pool().await);
        let r1 = svc.register("user-1", &reg("PK1")).await.unwrap();
        svc.delete_me("user-1").await.unwrap();
        // 注销后重新注册：当前实现不立即释放 IP，但 find_active 排除 deleted，
        // 故会走 allocate 分支拿到下一个 IP（旧 IP 仍在 pool 中被占用）。
        let r2 = svc.register("user-1", &reg("PK2")).await.unwrap();
        assert_ne!(r1.vpn_ip, r2.vpn_ip);
    }

    #[tokio::test]
    async fn build_peer_service_generates_and_persists_key() {
        let pool = setup_pool().await;
        let config_repo = SqliteSystemConfigRepository::new(pool.clone());
        let peer_repo = SqlitePeerRepository::new(pool.clone());
        let subnet: Ipv4Net = "10.8.0.0/24".parse().unwrap();

        let svc = build_peer_service(
            peer_repo.clone(),
            &config_repo,
            subnet,
            "vpn.example.com:51820".to_string(),
        )
        .await
        .unwrap();
        let pub1 = svc.server_public_key_string();
        assert_eq!(pub1.len(), 44);
        // 公钥应等于从存储私钥推导的值
        let private = config_repo
            .get(KEY_SERVER_WG_PRIVATE)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(public_key_from_private(&private).unwrap(), pub1);

        // 再次构造：密钥应稳定（load 而非 regenerate）
        let svc2 = build_peer_service(
            peer_repo,
            &config_repo,
            subnet,
            "vpn.example.com:51820".to_string(),
        )
        .await
        .unwrap();
        assert_eq!(svc2.server_public_key_string(), pub1);
    }

    #[tokio::test]
    async fn build_peer_service_backfills_ip_pool() {
        let pool = setup_pool().await;
        let config_repo = SqliteSystemConfigRepository::new(pool.clone());
        let peer_repo = SqlitePeerRepository::new(pool.clone());
        // 预置一个占用 10.8.0.2 的 peer
        peer_repo
            .insert("p1", "user-1", "MBP", "PK1", "10.8.0.2", None, None, "")
            .await
            .unwrap();
        let subnet: Ipv4Net = "10.8.0.0/24".parse().unwrap();
        let svc = build_peer_service(
            peer_repo,
            &config_repo,
            subnet,
            "vpn.example.com:51820".to_string(),
        )
        .await
        .unwrap();
        // 新注册（user-2）应跳过已占用的 .2，拿到 .3
        let resp = svc.register("user-2", &reg("PK2")).await.unwrap();
        assert_eq!(resp.vpn_ip, "10.8.0.3");
    }

    #[tokio::test]
    async fn force_remove_marks_force_removed_and_blocks_heartbeat() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();

        svc.force_remove(&peer.id).await.unwrap();
        // 已从 control 移除
        assert!(svc.control.list_peers().await.unwrap().is_empty());
        // 状态为 force_removed
        let row = svc.peer_repo.find_by_id(&peer.id).await.unwrap().unwrap();
        assert_eq!(row.status, "force_removed");

        // 心跳被拒（TokenExpired → 401）
        let err = svc
            .heartbeat_checked("user-1", &hb(None, None), 1000)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::TokenExpired));
    }

    #[tokio::test]
    async fn force_remove_then_reregister_recovers_online() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();

        // 强制下线 → 心跳被拒。
        svc.force_remove(&peer.id).await.unwrap();
        assert!(matches!(
            svc.heartbeat_checked("user-1", &hb(None, None), 1000)
                .await
                .unwrap_err(),
            AppError::TokenExpired
        ));

        // 重新注册(踢下线后重连)→ 解除 force_removed,状态回 offline。
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let row = svc.peer_repo.find_by_id(&peer.id).await.unwrap().unwrap();
        assert_eq!(row.status, "offline");

        // 心跳恢复 → online。
        svc.heartbeat_checked("user-1", &hb(None, None), 2000)
            .await
            .unwrap();
        let row = svc.peer_repo.find_by_id(&peer.id).await.unwrap().unwrap();
        assert_eq!(row.status, "online");
    }

    #[tokio::test]
    async fn force_remove_unknown_returns_peer_not_found() {
        let svc = service(setup_pool().await);
        let err = svc.force_remove("missing").await.unwrap_err();
        assert!(matches!(err, AppError::PeerNotFound));
    }

    #[tokio::test]
    async fn purge_deletes_row_removes_control_and_frees_ip() {
        let svc = service(setup_pool().await);
        let r1 = svc.register("user-1", &reg("PK1")).await.unwrap();
        let first_ip = r1.vpn_ip.clone();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();

        svc.purge(&peer.id).await.unwrap();
        // 从 control 移除
        assert!(svc.control.list_peers().await.unwrap().is_empty());
        // 库行已物理删除
        assert!(svc.peer_repo.find_by_id(&peer.id).await.unwrap().is_none());
        // IP 已回收：新用户注册应复用同一 IP（而非顺延到下一个）
        let r2 = svc.register("user-2", &reg("PK2")).await.unwrap();
        assert_eq!(r2.vpn_ip, first_ip);
    }

    #[tokio::test]
    async fn purge_after_force_remove_succeeds() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        // 先强制下线，再彻底删除：WG 摘除为 best-effort，不应报错
        svc.force_remove(&peer.id).await.unwrap();
        svc.purge(&peer.id).await.unwrap();
        assert!(svc.peer_repo.find_by_id(&peer.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn purge_unknown_returns_peer_not_found() {
        let svc = service(setup_pool().await);
        let err = svc.purge("missing").await.unwrap_err();
        assert!(matches!(err, AppError::PeerNotFound));
    }

    #[tokio::test]
    async fn update_peer_routes_persists_and_validates() {
        let svc =
            service_with_server_routes(setup_pool().await, vec!["192.168.0.0/16".to_string()]);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        svc.register("user-2", &reg_named("PK2", "Consumer"))
            .await
            .unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        // 合法网段（带归一化）。
        svc.update_peer_routes(&peer.id, &["192.168.10.5/24".to_string()])
            .await
            .unwrap();
        let updated = svc.peer_repo.find_by_id(&peer.id).await.unwrap().unwrap();
        assert_eq!(updated.routed_subnets, "192.168.10.0/24");
        let with_route = svc
            .heartbeat_checked("user-2", &hb(Some("PK2"), None), 1_000)
            .await
            .unwrap();
        assert!(with_route.contains(&"192.168.10.0/24".to_string()));
        // 空数组显式清空。
        svc.update_peer_routes(&peer.id, &[]).await.unwrap();
        let cleared = svc.peer_repo.find_by_id(&peer.id).await.unwrap().unwrap();
        assert!(cleared.routed_subnets.is_empty());
        let without_route = svc
            .heartbeat_checked("user-2", &hb(Some("PK2"), None), 2_000)
            .await
            .unwrap();
        assert!(!without_route.contains(&"192.168.10.0/24".to_string()));
        // 非法网段被拒。
        let err = svc
            .update_peer_routes(&peer.id, &["bad".to_string()])
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
        // 未知 peer。
        let err = svc.update_peer_routes("missing", &[]).await.unwrap_err();
        assert!(matches!(err, AppError::PeerNotFound));
    }

    #[tokio::test]
    async fn group_authorizes_site_for_manual_and_approved_users_only() {
        let pool = setup_pool().await;
        sqlx::query(
            r#"INSERT INTO users
               (id,username,email,password_hash,role,status,must_change_password,created_at,updated_at,access_mode)
               VALUES ('user-3','carol','c@e.com','h','user','active',0,0,0,'approval_required'),
                      ('user-4','dave','d@e.com','h','user','active',0,0,0,'approval_required'),
                      ('user-5','eve','e@e.com','h','user','active',0,0,0,'legacy')"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let groups = SqliteUserGroupRepository::new(pool.clone());
        groups
            .insert("group-1", "production", "10.242.101.0/24")
            .await
            .unwrap();
        groups
            .set_groups("user-1", &["group-1".to_string()])
            .await
            .unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        sqlx::query(
            r#"INSERT INTO access_grants
               (id,approval_instance_code,user_id,group_id,expires_at,reason,created_at,updated_at)
               VALUES ('grant-1','approval-1','user-3','group-1',?1,'',0,0),
                      ('grant-2','approval-2','user-4','group-1',?2,'',0,0)"#,
        )
        .bind(now + 86_400_000)
        .bind(now - 1)
        .execute(&pool)
        .await
        .unwrap();

        let svc = service_with_server_routes(pool, vec!["172.31.9.0/24".to_string()]);
        svc.register("user-2", &reg_named("PK-GW", "Gateway"))
            .await
            .unwrap();
        let gateway = svc
            .peer_repo
            .find_active_by_user("user-2")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&gateway.id, &["10.242.101.0/24".to_string()])
            .await
            .unwrap();

        let manual = svc.register("user-1", &reg("PK-MANUAL")).await.unwrap();
        assert!(manual
            .allowed_routes
            .contains(&"10.242.101.0/24".to_string()));
        let manual_heartbeat = svc
            .heartbeat_checked("user-1", &hb(Some("PK-MANUAL"), None), now)
            .await
            .unwrap();
        assert!(manual_heartbeat.contains(&"10.242.101.0/24".to_string()));

        let approved = svc.register("user-3", &reg("PK-APPROVED")).await.unwrap();
        assert!(approved
            .allowed_routes
            .contains(&"10.242.101.0/24".to_string()));
        let approved_heartbeat = svc
            .heartbeat_checked("user-3", &hb(Some("PK-APPROVED"), None), now)
            .await
            .unwrap();
        assert!(approved_heartbeat.contains(&"10.242.101.0/24".to_string()));

        let unapproved = svc.register("user-4", &reg("PK-UNAPPROVED")).await.unwrap();
        assert_eq!(unapproved.allowed_routes, vec!["10.8.0.0/24".to_string()]);

        let legacy = svc.register("user-5", &reg("PK-LEGACY")).await.unwrap();
        assert!(legacy.allowed_routes.contains(&"172.31.9.0/24".to_string()));
        assert!(!legacy
            .allowed_routes
            .contains(&"10.242.101.0/24".to_string()));
    }

    #[tokio::test]
    async fn vpn_supernet_group_route_reaches_register_and_heartbeat_only_when_authorized() {
        let pool = setup_pool().await;
        let groups = SqliteUserGroupRepository::new(pool.clone());
        groups
            .insert("group-supernet", "private-network", "10.0.0.0/8")
            .await
            .unwrap();
        groups
            .set_groups("user-1", &["group-supernet".to_string()])
            .await
            .unwrap();
        let svc = service(pool);

        let authorized = svc.register("user-1", &reg("PK-SUPERNET")).await.unwrap();
        assert!(authorized
            .allowed_routes
            .contains(&"10.8.0.0/24".to_string()));
        assert!(authorized
            .allowed_routes
            .contains(&"10.0.0.0/8".to_string()));
        let authorized_heartbeat = svc
            .heartbeat_checked("user-1", &hb(Some("PK-SUPERNET"), None), 1_000)
            .await
            .unwrap();
        assert!(authorized_heartbeat.contains(&"10.8.0.0/24".to_string()));
        assert!(authorized_heartbeat.contains(&"10.0.0.0/8".to_string()));

        let unauthorized = svc
            .register("user-2", &reg_named("PK-NO-SUPERNET", "Consumer"))
            .await
            .unwrap();
        assert!(unauthorized
            .allowed_routes
            .contains(&"10.8.0.0/24".to_string()));
        assert!(!unauthorized
            .allowed_routes
            .contains(&"10.0.0.0/8".to_string()));
        let unauthorized_heartbeat = svc
            .heartbeat_checked("user-2", &hb(Some("PK-NO-SUPERNET"), None), 1_000)
            .await
            .unwrap();
        assert!(unauthorized_heartbeat.contains(&"10.8.0.0/24".to_string()));
        assert!(!unauthorized_heartbeat.contains(&"10.0.0.0/8".to_string()));
    }

    #[tokio::test]
    async fn gateway_reregister_keeps_group_overlapping_site_but_excludes_own_route() {
        let pool = setup_pool().await;
        let groups = SqliteUserGroupRepository::new(pool.clone());
        groups
            .insert("group-1", "production", "10.242.101.0/24")
            .await
            .unwrap();
        groups
            .set_groups("user-1", &["group-1".to_string()])
            .await
            .unwrap();
        let svc = service(pool);
        svc.register("user-1", &reg_named("PK-GW-1", "Gateway"))
            .await
            .unwrap();
        let gateway = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&gateway.id, &["10.242.101.0/24".to_string()])
            .await
            .unwrap();

        let reregistered = svc
            .register("user-1", &reg_named("PK-GW-2", "Gateway"))
            .await
            .unwrap();
        assert!(!reregistered
            .allowed_routes
            .contains(&"10.242.101.0/24".to_string()));
        let heartbeat = svc
            .heartbeat_checked("user-1", &hb(Some("PK-GW-2"), None), 1_000)
            .await
            .unwrap();
        assert!(!heartbeat.contains(&"10.242.101.0/24".to_string()));
        assert_eq!(
            svc.peer_repo
                .find_by_id(&gateway.id)
                .await
                .unwrap()
                .unwrap()
                .routed_subnets,
            "10.242.101.0/24"
        );
    }

    #[tokio::test]
    async fn gateway_excludes_own_site_from_subnet_and_supernet_group_routes() {
        let pool = setup_pool().await;
        let groups = SqliteUserGroupRepository::new(pool.clone());
        groups
            .insert("group-1", "production", "10.242.101.128/25,10.242.0.0/16")
            .await
            .unwrap();
        groups
            .set_groups("user-1", &["group-1".to_string()])
            .await
            .unwrap();
        let svc = service(pool);
        svc.register("user-1", &reg_named("PK-GW-1", "Gateway"))
            .await
            .unwrap();
        let gateway = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&gateway.id, &["10.242.101.0/24".to_string()])
            .await
            .unwrap();

        let reregistered = svc
            .register("user-1", &reg_named("PK-GW-2", "Gateway"))
            .await
            .unwrap();
        assert!(!reregistered
            .allowed_routes
            .contains(&"10.242.101.128/25".to_string()));
        assert!(!reregistered
            .allowed_routes
            .contains(&"10.242.101.0/24".to_string()));
        assert!(reregistered
            .allowed_routes
            .contains(&"10.242.100.0/24".to_string()));

        let heartbeat = svc
            .heartbeat_checked("user-1", &hb(Some("PK-GW-2"), None), 1_000)
            .await
            .unwrap();
        assert_eq!(heartbeat, reregistered.allowed_routes);
    }

    #[tokio::test]
    async fn heartbeat_checked_ok_for_normal_peer() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        svc.heartbeat_checked("user-1", &hb(None, Some("1.2.3.4:99")), 1000)
            .await
            .unwrap();
        let row = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "online");
    }

    #[tokio::test]
    async fn list_admin_peers_returns_username() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        let query = vpn_api_types::peer::AdminPeerQuery::default();
        let page = svc.list_admin_peers(&query).await.unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].username, "alice");
    }

    #[tokio::test]
    async fn scan_offline_marks_stale_peers() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PK1")).await.unwrap();
        // last_seen far in past
        svc.heartbeat("user-1", None, 100).await.unwrap();
        let marked = svc
            .scan_offline(100 + OFFLINE_THRESHOLD_MS + 1)
            .await
            .unwrap();
        assert_eq!(marked, 1);
        let row = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "offline");
    }

    #[tokio::test]
    async fn scan_offline_returns_gateway_notices() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PKGW")).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&peer.id, &["192.168.10.0/24".to_string()])
            .await
            .unwrap();
        svc.heartbeat_checked("user-1", &hb(Some("PKGW"), Some("1.2.3.4:99")), 100)
            .await
            .unwrap();

        let result = svc
            .scan_offline_with_gateways(100 + OFFLINE_THRESHOLD_MS + 1)
            .await
            .unwrap();

        assert_eq!(result.marked, 1);
        assert_eq!(result.gateways.len(), 1);
        assert_eq!(result.gateways[0].device_name, "MBP");
        assert_eq!(
            result.gateways[0].routed_subnets,
            vec!["192.168.10.0/24".to_string()]
        );
    }

    #[tokio::test]
    async fn gateway_route_supernet_of_vpn_allowed_but_inside_rejected() {
        // VPN 子网 = 10.8.0.0/24（见 service() helper）。
        // 超网 10.0.0.0/8 ⊃ VPN 子网 → 放行（靠最长前缀保护 VPN 子网）。
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg("PKGW")).await.unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        let resp = svc
            .update_peer_routes(&peer.id, &["10.0.0.0/8".to_string()])
            .await;
        assert!(resp.is_ok(), "VPN 子网的超网应放行，实际: {:?}", resp.err());

        // 落在 VPN 子网内部 10.8.0.128/25 ⊂ 10.8.0.0/24 → 拒绝（会用更具体路由劫持 VPN 子网）。
        let svc2 = service(setup_pool().await);
        svc2.register("user-2", &reg("PKBAD")).await.unwrap();
        let peer2 = svc2
            .peer_repo
            .find_active_by_user("user-2")
            .await
            .unwrap()
            .unwrap();
        let err = svc2
            .update_peer_routes(&peer2.id, &["10.8.0.128/25".to_string()])
            .await
            .unwrap_err();
        assert!(
            matches!(err, AppError::Validation(_)),
            "VPN 子网内应拒绝，实际: {err:?}"
        );
    }

    #[tokio::test]
    async fn new_peer_has_no_routes_and_reregister_preserves_admin_routes() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg_named("PK1", "Gateway"))
            .await
            .unwrap();
        let peer = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert!(peer.routed_subnets.is_empty());

        svc.update_peer_routes(&peer.id, &["192.168.188.0/24".to_string()])
            .await
            .unwrap();
        svc.register("user-1", &reg_named("PK2", "Gateway"))
            .await
            .unwrap();

        let reregistered = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reregistered.routed_subnets, "192.168.188.0/24");
    }

    #[tokio::test]
    async fn force_removed_gateway_can_reregister_with_overlapping_route() {
        let svc = service(setup_pool().await);
        svc.register("user-1", &reg_named("PK1", "Gateway"))
            .await
            .unwrap();
        let old_gateway = svc
            .peer_repo
            .find_active_by_user("user-1")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&old_gateway.id, &["192.168.188.0/24".to_string()])
            .await
            .unwrap();
        svc.force_remove(&old_gateway.id).await.unwrap();

        svc.register("user-2", &reg_named("PK2", "Replacement"))
            .await
            .unwrap();
        let replacement = svc
            .peer_repo
            .find_active_by_user("user-2")
            .await
            .unwrap()
            .unwrap();
        svc.update_peer_routes(&replacement.id, &["192.168.188.0/24".to_string()])
            .await
            .unwrap();

        let registered = svc
            .register("user-1", &reg_named("PK1b", "Gateway"))
            .await
            .unwrap();
        assert_eq!(registered.vpn_ip, old_gateway.vpn_ip);
    }
}
