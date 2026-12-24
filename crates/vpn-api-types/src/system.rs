//! 系统信息 DTO。

use serde::{Deserialize, Serialize};

use crate::peer::ObfsMode;
use std::net::Ipv4Addr;

pub const DEFAULT_TUN_MTU: u16 = 1360;
pub const MIN_TUN_MTU: u16 = 1280;
pub const MAX_TUN_MTU: u16 = 1420;
const IP_UDP_OVERHEAD: u16 = 28;
const OBFS_FRAME_OVERHEAD: u16 = 42;
const WG_OVERHEAD: u16 = 32;

/// 按当前混淆线协议计算不会超过外层 path MTU 的最大内层 MTU。
pub fn obfs_transport_safe_mtu(mode: ObfsMode, path_mtu: u16) -> u16 {
    let overhead = match mode {
        ObfsMode::LowOverheadV1 => IP_UDP_OVERHEAD + WG_OVERHEAD,
        ObfsMode::ParanoidV1 => IP_UDP_OVERHEAD + OBFS_FRAME_OVERHEAD + WG_OVERHEAD,
    };
    path_mtu.saturating_sub(overhead) & !15
}

/// 服务端下发的隧道 MTU 策略模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMtuMode {
    Fixed,
    Auto,
}

/// 管理后台维护并下发给客户端的网络参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSettings {
    pub mode: NetworkMtuMode,
    pub default_mtu: u16,
    pub min_mtu: u16,
    pub max_mtu: u16,
}

/// 需要重启服务端才能生效的 WireGuard 基础配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnBaseSettings {
    pub vpn_subnet: String,
    pub vpn_listen_port: u16,
    pub vpn_endpoint: String,
    pub wg_backend: String,
    pub wg_interface: String,
}

/// 可公开给管理员的混淆配置（不包含 PSK）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObfsNetworkSettings {
    pub enabled: bool,
    pub mode: ObfsMode,
    pub bind_addr: String,
    pub public_endpoint: String,
    pub path_mtu: u16,
}

/// 客户端应如何把 DNS 查询交给 VPN 内置解析器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientDnsMode {
    #[default]
    Disabled,
    /// 旧 split 配置升级为全局 DNS；仅兼容读取，不再输出旧模式。
    #[serde(alias = "split")]
    Global,
}

/// 按域名后缀选择上游 DNS；最长后缀优先。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsForwardRule {
    pub domain: String,
    pub upstreams: Vec<String>,
}

/// 内置 DNS 返回的静态 IPv4 记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsStaticRecord {
    pub name: String,
    pub address: Ipv4Addr,
    pub ttl: u32,
}

/// 服务端内置 DNS 与客户端 DNS 下发配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DnsNetworkSettings {
    pub mode: ClientDnsMode,
    #[serde(default)]
    pub default_upstreams: Vec<String>,
    #[serde(default)]
    pub forward_rules: Vec<DnsForwardRule>,
    #[serde(default)]
    pub static_records: Vec<DnsStaticRecord>,
}

/// 本机物理 IPv4 地址命中 local_subnets 时，从 VPN 路由中排除 excluded_routes。
/// 这是一条管理员声明的路由策略，不代表客户端已经探测到目标可达。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalRouteBypassRule {
    pub local_subnets: Vec<String>,
    pub excluded_routes: Vec<String>,
}

/// 校验并规整热更新的局域网路由排除规则。VPN 自身地址段由客户端始终保留。
pub fn normalize_local_route_bypass(
    rules: &[LocalRouteBypassRule],
) -> Result<Vec<LocalRouteBypassRule>, String> {
    if rules.len() > 32 {
        return Err("内网直连规则最多 32 条".into());
    }
    fn normalize_list(values: &[String], field: &str) -> Result<Vec<String>, String> {
        if values.is_empty() || values.len() > 32 {
            return Err(format!("{field} 必须包含 1..=32 个 IPv4 CIDR"));
        }
        let blocked = [
            ipnet::Ipv4Net::new(Ipv4Addr::new(0, 0, 0, 0), 8).unwrap(),
            ipnet::Ipv4Net::new(Ipv4Addr::new(127, 0, 0, 0), 8).unwrap(),
            ipnet::Ipv4Net::new(Ipv4Addr::new(169, 254, 0, 0), 16).unwrap(),
            ipnet::Ipv4Net::new(Ipv4Addr::new(224, 0, 0, 0), 3).unwrap(),
        ];
        let mut normalized = std::collections::BTreeSet::new();
        for value in values {
            let net = value
                .trim()
                .parse::<ipnet::Ipv4Net>()
                .map_err(|_| format!("{field} 必须是合法 IPv4 CIDR：{value}"))?
                .trunc();
            if net.prefix_len() == 0
                || blocked.iter().any(|reserved| {
                    reserved.contains(&net.network()) || net.contains(&reserved.network())
                })
            {
                return Err(format!(
                    "{field} 不允许默认路由、未指定、回环、链路本地、组播或保留地址：{value}"
                ));
            }
            normalized.insert(net.to_string());
        }
        Ok(normalized.into_iter().collect())
    }
    let mut normalized = Vec::new();
    for rule in rules {
        let rule = LocalRouteBypassRule {
            local_subnets: normalize_list(&rule.local_subnets, "local_subnets")?,
            excluded_routes: normalize_list(&rule.excluded_routes, "excluded_routes")?,
        };
        if !normalized.contains(&rule) {
            normalized.push(rule);
        }
    }
    Ok(normalized)
}

/// 数据库持久化的数据面配置；秘密始终不进入此结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataPlaneSettings {
    pub vpn: VpnBaseSettings,
    pub obfs: ObfsNetworkSettings,
    pub mtu: NetworkSettings,
    #[serde(default)]
    pub dns: DnsNetworkSettings,
}

/// 管理页读取模型。LAN 路由为热更新值，因此无需区分 applied/desired。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSettingsView {
    pub applied: DataPlaneSettings,
    pub desired: DataPlaneSettings,
    pub server_routes: Vec<String>,
    #[serde(default)]
    pub local_route_bypass: Vec<LocalRouteBypassRule>,
    pub restart_required: bool,
    pub psk_configured: bool,
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            mode: NetworkMtuMode::Fixed,
            default_mtu: DEFAULT_TUN_MTU,
            min_mtu: MIN_TUN_MTU,
            max_mtu: MAX_TUN_MTU,
        }
    }
}

impl NetworkSettings {
    pub fn validate(&self) -> Result<(), String> {
        if MIN_TUN_MTU <= self.min_mtu
            && self.min_mtu <= self.default_mtu
            && self.default_mtu <= self.max_mtu
            && self.max_mtu <= MAX_TUN_MTU
        {
            Ok(())
        } else {
            Err(format!(
                "MTU 必须满足 {MIN_TUN_MTU} <= min_mtu <= default_mtu <= max_mtu <= {MAX_TUN_MTU}"
            ))
        }
    }
}

/// 更新网络参数请求（PUT /api/v1/admin/network/settings）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateNetworkSettingsRequest {
    pub desired: DataPlaneSettings,
    pub server_routes: Vec<String>,
    /// 缺省保留旧策略；空列表明确清空，兼容尚未认识此字段的管理端。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_route_bypass: Option<Vec<LocalRouteBypassRule>>,
}

impl VpnBaseSettings {
    pub fn validate(&self) -> Result<(), String> {
        let subnet: ipnet::Ipv4Net = self
            .vpn_subnet
            .parse()
            .map_err(|_| "vpn_subnet 必须是合法 IPv4 CIDR".to_string())?;
        if subnet.prefix_len() > 30 {
            return Err("vpn_subnet 必须至少容纳服务端和一个客户端".to_string());
        }
        validate_endpoint("vpn_endpoint", &self.vpn_endpoint)?;
        if self.vpn_listen_port == 0 {
            return Err("vpn_listen_port 必须大于 0".to_string());
        }
        if !matches!(
            self.wg_backend.as_str(),
            "noop" | "kernel" | "userspace" | "auto"
        ) {
            return Err("wg_backend 必须是 noop、kernel、userspace 或 auto".to_string());
        }
        if self.wg_interface.trim().is_empty()
            || self.wg_interface.len() > 15
            || !self.wg_interface.chars().any(|c| c.is_ascii_alphanumeric())
            || !self
                .wg_interface
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err("wg_interface 必须是 1..=15 位字母、数字、_、- 或 .".to_string());
        }
        Ok(())
    }
}

impl ObfsNetworkSettings {
    pub fn validate(&self) -> Result<(), String> {
        let bind: std::net::SocketAddr = self
            .bind_addr
            .parse()
            .map_err(|_| "obfs.bind_addr 必须是 IPv4 socket 地址".to_string())?;
        if !bind.is_ipv4() {
            return Err("obfs.bind_addr 当前仅支持 IPv4".to_string());
        }
        if bind.port() == 0 {
            return Err("obfs.bind_addr 端口必须大于 0".to_string());
        }
        validate_endpoint("obfs.public_endpoint", &self.public_endpoint)?;
        if !(576..=9000).contains(&self.path_mtu) {
            return Err("obfs.path_mtu 必须在 576..=9000".to_string());
        }
        Ok(())
    }
}

impl DnsNetworkSettings {
    pub fn normalized(mut self) -> Result<Self, String> {
        self.validate()?;
        for rule in &mut self.forward_rules {
            rule.domain = normalize_dns_domain(&rule.domain)?;
        }
        for record in &mut self.static_records {
            record.name = normalize_dns_domain(&record.name)?;
        }
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.mode != ClientDnsMode::Disabled && self.default_upstreams.is_empty() {
            return Err("启用 DNS 时必须配置至少一个默认上游".to_string());
        }
        if self.default_upstreams.len() > 8 {
            return Err("默认 DNS 上游不能超过 8 个".to_string());
        }
        for upstream in &self.default_upstreams {
            validate_dns_upstream(upstream)?;
        }
        if self.forward_rules.len() > 64 {
            return Err("DNS 转发规则不能超过 64 条".to_string());
        }
        validate_unique_domains(
            "DNS 转发规则域名",
            self.forward_rules.iter().map(|rule| rule.domain.as_str()),
        )?;
        for rule in &self.forward_rules {
            if rule.upstreams.is_empty() || rule.upstreams.len() > 8 {
                return Err(format!("域名 {} 的上游数量必须在 1..=8", rule.domain));
            }
            for upstream in &rule.upstreams {
                validate_dns_upstream(upstream)?;
            }
        }
        if self.static_records.len() > 256 {
            return Err("DNS 静态记录不能超过 256 条".to_string());
        }
        validate_unique_domains(
            "DNS 静态记录",
            self.static_records
                .iter()
                .map(|record| record.name.as_str()),
        )?;
        for record in &self.static_records {
            if !(30..=86_400).contains(&record.ttl) {
                return Err(format!("静态记录 {} 的 TTL 必须在 30..=86400", record.name));
            }
        }
        Ok(())
    }
}

impl DataPlaneSettings {
    pub fn validate(&self) -> Result<(), String> {
        self.vpn.validate()?;
        self.obfs.validate()?;
        self.mtu.validate()?;
        self.dns.validate()?;
        if self.obfs.enabled && self.vpn.wg_backend == "noop" {
            return Err("启用 UDP 混淆时 wg_backend 不能为 noop".to_string());
        }
        let safe = obfs_transport_safe_mtu(self.obfs.mode, self.obfs.path_mtu);
        if self.obfs.enabled {
            let (field, value) = match self.mtu.mode {
                NetworkMtuMode::Fixed => ("default_mtu", self.mtu.default_mtu),
                NetworkMtuMode::Auto => ("min_mtu", self.mtu.min_mtu),
            };
            if value > safe {
                return Err(format!(
                    "obfs.path_mtu 的安全内层 MTU 上限为 {safe}，{field}={value} 超过上限"
                ));
            }
        }
        Ok(())
    }
}

/// DNS 上游地址。明文上游为 `IPv4:53`，加密上游为 `tls://主机[:端口]`（DoT）
/// 或 `https://主机[:端口]/路径`（DoH），主机可以是 IPv4 或完整域名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsUpstream {
    Plain(std::net::SocketAddr),
    Tls { host: String, port: u16 },
    Https { host: String, url: String },
}

impl DnsUpstream {
    /// 上游直接写成 IP 时返回该地址；写成域名时返回 `None`。
    pub fn ip(&self) -> Option<std::net::IpAddr> {
        match self {
            Self::Plain(address) => Some(address.ip()),
            Self::Tls { host, .. } | Self::Https { host, .. } => host.parse().ok(),
        }
    }
}

impl std::str::FromStr for DnsUpstream {
    type Err = String;

    fn from_str(upstream: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            format!(
                "DNS 上游必须是 IPv4:53、tls://主机[:端口] 或 https://主机[:端口]/路径，当前为 {upstream}"
            )
        };
        // 逗号是环境变量与后台输入框的分隔符，不允许出现在地址中。
        if upstream.len() > 512 || upstream.chars().any(|c| !c.is_ascii_graphic() || c == ',') {
            return Err(invalid());
        }
        if let Some(authority) = upstream.strip_prefix("tls://") {
            let (host, port) = parse_authority(authority, 853).ok_or_else(invalid)?;
            return Ok(Self::Tls { host, port });
        }
        if let Some(rest) = upstream.strip_prefix("https://") {
            let (authority, path) = rest.split_once('/').ok_or_else(invalid)?;
            // 只使用 POST，不支持 RFC 8484 的 `{?dns}` URI 模板。
            if path.is_empty() || path.contains(['#', '{', '}']) {
                return Err(invalid());
            }
            let (host, port) = parse_authority(authority, 443).ok_or_else(invalid)?;
            let url = format!("https://{host}:{port}/{path}");
            return Ok(Self::Https { host, url });
        }
        upstream.parse().map(Self::Plain).map_err(|_| invalid())
    }
}

fn parse_authority(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, port.parse().ok().filter(|port| *port > 0)?),
        None => (authority, default_port),
    };
    // 形如 1.2.3 或 1.2.3.999 的主机不能被当作域名。
    let numeric = host.chars().all(|c| c.is_ascii_digit() || c == '.');
    if numeric {
        return Some((host.parse::<Ipv4Addr>().ok()?.to_string(), port));
    }
    Some((normalize_dns_domain(host).ok()?, port))
}

fn validate_dns_upstream(upstream: &str) -> Result<(), String> {
    match upstream.parse()? {
        DnsUpstream::Plain(address) if !address.is_ipv4() || address.port() != 53 => {
            Err(format!("明文 DNS 上游必须是 IPv4:53：{upstream}"))
        }
        _ => Ok(()),
    }
}

fn validate_unique_domains<'a>(
    field: &str,
    domains: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for domain in domains {
        let normalized = normalize_dns_domain(domain)?;
        if !seen.insert(normalized) {
            return Err(format!("{field}存在重复域名：{domain}"));
        }
    }
    Ok(())
}

pub fn normalize_dns_domain(domain: &str) -> Result<String, String> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty()
        || domain.len() > 253
        || !domain.contains('.')
        || domain.contains('*')
        || !valid_hostname(&domain)
    {
        return Err(format!("DNS 域名必须是完整域名且不能包含通配符：{domain}"));
    }
    Ok(domain)
}

fn validate_endpoint(name: &str, endpoint: &str) -> Result<(), String> {
    let (host, port) = endpoint
        .rsplit_once(':')
        .ok_or_else(|| format!("{name} 必须是 host:port"))?;
    let valid_host = host.parse::<Ipv4Addr>().is_ok() || valid_hostname(host);
    if !valid_host || port.parse::<u16>().ok().filter(|port| *port > 0).is_none() {
        return Err(format!("{name} 必须是有效的 IPv4/域名 host:port"));
    }
    Ok(())
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    pub version: String,
    pub vpn_subnet: String,
    pub server_public_key: String,
    pub server_endpoint: String,
    pub listen_port: u16,
    pub started_at: i64,
    /// 服务端配置的 LAN 网段（服务端作网关下发给客户端的 allowed_routes）。
    #[serde(default)]
    pub server_routes: Vec<String>,
}

/// 更新服务端 LAN 网段请求（PUT /api/v1/admin/system/routes）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateServerRoutesRequest {
    /// LAN 网段 CIDR 列表（空数组表示清空）。
    pub routes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalEmailTemplate {
    /// Missing on legacy settings means plain text.
    #[serde(default)]
    pub html: bool,
    pub subject: String,
    pub body: String,
}

impl Default for ApprovalEmailTemplate {
    fn default() -> Self {
        Self {
            subject: "易链通知：VPN 审批已通过".into(),
            html: true,
            body: include_str!("../../../templates/approval-approved.html").into(),
        }
    }
}

pub const DEFAULT_ACCESS_EXPIRY_REMINDER_DAYS: u32 = 1;

fn default_access_expiry_reminder_days() -> u32 {
    DEFAULT_ACCESS_EXPIRY_REMINDER_DAYS
}

impl ApprovalEmailTemplate {
    pub fn access_expiry_default() -> Self {
        Self {
            subject: "易链通知：VPN 网络授权即将到期".into(),
            html: false,
            body: include_str!("../../../templates/access-expiry.txt")
                .trim_end()
                .into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailNotificationSettings {
    #[serde(default)]
    pub approval_email_template: ApprovalEmailTemplate,
    #[serde(default = "ApprovalEmailTemplate::access_expiry_default")]
    pub access_expiry_email_template: ApprovalEmailTemplate,
    #[serde(default = "default_access_expiry_reminder_days")]
    pub access_expiry_reminder_days: u32,
    pub enabled: bool,
    pub smtp_host: Option<String>,
    pub smtp_port: u16,
    pub smtp_username: Option<String>,
    pub smtp_password_set: bool,
    pub from: Option<String>,
    pub recipients: Vec<String>,
    #[serde(default = "default_quiet_minutes")]
    pub quiet_minutes: u32,
    #[serde(default = "default_true")]
    pub gateway_offline_enabled: bool,
    #[serde(default = "default_true")]
    pub gateway_recovered_enabled: bool,
    #[serde(default)]
    pub webhook: HttpNotificationChannelSettings,
    #[serde(default)]
    pub feishu: HttpNotificationChannelSettings,
    #[serde(default)]
    pub dingtalk: HttpNotificationChannelSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateEmailNotificationSettingsRequest {
    #[serde(default)]
    pub approval_email_template: Option<ApprovalEmailTemplate>,
    #[serde(default)]
    pub access_expiry_email_template: Option<ApprovalEmailTemplate>,
    #[serde(default)]
    pub access_expiry_reminder_days: Option<u32>,
    pub enabled: bool,
    pub smtp_host: Option<String>,
    pub smtp_port: u16,
    pub smtp_username: Option<String>,
    /// 留空或不传表示不修改当前密码；传空字符串表示清空密码。
    pub smtp_password: Option<String>,
    pub from: Option<String>,
    pub recipients: Vec<String>,
    #[serde(default = "default_quiet_minutes")]
    pub quiet_minutes: u32,
    #[serde(default = "default_true")]
    pub gateway_offline_enabled: bool,
    #[serde(default = "default_true")]
    pub gateway_recovered_enabled: bool,
    #[serde(default)]
    pub webhook: HttpNotificationChannelSettings,
    #[serde(default)]
    pub feishu: HttpNotificationChannelSettings,
    #[serde(default)]
    pub dingtalk: HttpNotificationChannelSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HttpNotificationChannelSettings {
    pub enabled: bool,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestEmailNotificationRequest {
    pub recipient: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationEventView {
    pub id: String,
    pub event_type: String,
    pub channel: String,
    pub target: String,
    pub status: String,
    pub subject: String,
    pub error: Option<String>,
    pub metadata: Option<String>,
    pub created_at: i64,
    pub sent_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NotificationEventQuery {
    pub event_type: Option<String>,
    pub status: Option<String>,
    pub limit: Option<u32>,
}

/// 秘密字段更新命令。`value` 为空且 `clear=false` 表示保持现值。
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SecretUpdate {
    pub value: Option<String>,
    #[serde(default)]
    pub clear: bool,
}

/// 飞书事件（审批、通讯录）送达本服务的方式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeishuEventMode {
    /// 飞书向公网 HTTPS 地址推送，需要 Verification Token 与 Encrypt Key。
    #[default]
    Webhook,
    /// 服务端主动与飞书建立 WebSocket 长连接，无需公网回调地址。
    LongConnection,
}

impl FeishuEventMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "webhook" => Some(Self::Webhook),
            "long_connection" => Some(Self::LongConnection),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuApprovalSubscriptionView {
    pub app_id: Option<String>,
    pub approval_code: Option<String>,
    /// 本系统最后一次确认订阅成功的时间，不代表飞书实时状态。
    pub last_success_at: Option<i64>,
    pub can_subscribe: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuLoginSettingsView {
    pub enabled: bool,
    pub app_id: Option<String>,
    pub redirect_uri: Option<String>,
    pub app_secret_set: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuApprovalSettingsView {
    pub enabled: bool,
    pub approval_code: Option<String>,
    pub group_control_id: Option<String>,
    pub expiry_control_id: Option<String>,
    pub reason_control_id: Option<String>,
    pub max_devices_control_id: Option<String>,
    pub verification_token_set: bool,
    pub encrypt_key_set: bool,
    #[serde(default)]
    pub event_mode: FeishuEventMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuExternalOptionsSettingsView {
    pub token_set: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationSettingsSnapshotView {
    pub feishu_login: FeishuLoginSettingsView,
    pub feishu_approval: FeishuApprovalSettingsView,
    pub external_options: FeishuExternalOptionsSettingsView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationSettingsView {
    pub applied: IntegrationSettingsSnapshotView,
    pub desired: IntegrationSettingsSnapshotView,
    pub restart_required: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFeishuLoginSettings {
    pub enabled: bool,
    pub app_id: Option<String>,
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub app_secret: SecretUpdate,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFeishuApprovalSettings {
    pub enabled: bool,
    pub approval_code: Option<String>,
    pub group_control_id: Option<String>,
    pub expiry_control_id: Option<String>,
    pub reason_control_id: Option<String>,
    pub max_devices_control_id: Option<String>,
    #[serde(default)]
    pub verification_token: SecretUpdate,
    #[serde(default)]
    pub encrypt_key: SecretUpdate,
    #[serde(default)]
    pub event_mode: FeishuEventMode,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateFeishuExternalOptionsSettings {
    #[serde(default)]
    pub token: SecretUpdate,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateIntegrationSettingsRequest {
    pub feishu_login: UpdateFeishuLoginSettings,
    pub feishu_approval: UpdateFeishuApprovalSettings,
    pub external_options: UpdateFeishuExternalOptionsSettings,
}

fn default_quiet_minutes() -> u32 {
    30
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_route_bypass_normalizes_configured_cidrs_without_private_only_restriction() {
        let rule = LocalRouteBypassRule {
            local_subnets: vec![" 192.168.187.4/24 ".into(), "192.168.187.0/24".into()],
            excluded_routes: vec!["172.1.2.3/8".into(), "192.168.188.111/24".into()],
        };
        let normalized = normalize_local_route_bypass(&[rule.clone(), rule]).unwrap();
        assert_eq!(normalized.len(), 1);
        assert_eq!(normalized[0].local_subnets, ["192.168.187.0/24"]);
        assert_eq!(
            normalized[0].excluded_routes,
            ["172.0.0.0/8", "192.168.188.0/24"]
        );
        assert!(normalize_local_route_bypass(&[]).unwrap().is_empty());
    }

    #[test]
    fn local_route_bypass_rejects_invalid_or_unbounded_rules() {
        let valid = LocalRouteBypassRule {
            local_subnets: vec!["192.168.187.0/24".into()],
            excluded_routes: vec!["192.168.188.0/24".into()],
        };
        for value in [
            "0.0.0.0/0",
            "::/0",
            "192.168.1.1",
            "invalid",
            "0.0.0.1/32",
            "127.0.0.1/32",
            "169.254.0.0/16",
            "224.0.0.0/4",
            "240.0.0.0/4",
            "128.0.0.0/1",
        ] {
            let mut invalid = valid.clone();
            invalid.excluded_routes = vec![value.into()];
            assert!(normalize_local_route_bypass(&[invalid]).is_err(), "{value}");
        }
        assert!(normalize_local_route_bypass(&vec![valid.clone(); 33]).is_err());
        let mut invalid = valid.clone();
        invalid.local_subnets.clear();
        assert!(normalize_local_route_bypass(&[invalid]).is_err());
        let mut invalid = valid;
        invalid.excluded_routes = vec!["10.0.0.0/8".into(); 33];
        assert!(normalize_local_route_bypass(&[invalid]).is_err());
    }

    #[test]
    fn legacy_split_dns_is_global_and_removed_fields_are_ignored() {
        let settings: DnsNetworkSettings = serde_json::from_value(serde_json::json!({
            "mode": "split",
            "split_domains": ["invalid legacy domain", "corp.example.com"],
            "default_upstreams": ["223.5.5.5:53"]
        }))
        .unwrap();
        assert_eq!(settings.mode, ClientDnsMode::Global);
        assert!(settings.validate().is_ok());
        let serialized = serde_json::to_value(settings).unwrap();
        assert_eq!(serialized["mode"], "global");
        assert!(serialized.get("split_domains").is_none());
        assert!(serde_json::from_value::<ClientDnsMode>(serde_json::json!("unknown")).is_err());
        assert_eq!(
            serde_json::to_value(ClientDnsMode::Disabled).unwrap(),
            "disabled"
        );
        assert!(DnsNetworkSettings {
            mode: ClientDnsMode::Global,
            ..Default::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn obfs_safe_mtu_matches_both_transport_modes() {
        assert_eq!(obfs_transport_safe_mtu(ObfsMode::ParanoidV1, 1500), 1392);
        assert_eq!(obfs_transport_safe_mtu(ObfsMode::LowOverheadV1, 1500), 1440);
        assert_eq!(obfs_transport_safe_mtu(ObfsMode::LowOverheadV1, 1200), 1136);
    }

    #[test]
    fn endpoint_and_interface_validation_rejects_runtime_failures() {
        let mut vpn = VpnBaseSettings {
            vpn_subnet: "10.8.0.0/24".into(),
            vpn_listen_port: 51820,
            vpn_endpoint: "vpn.example.com:51820".into(),
            wg_backend: "kernel".into(),
            wg_interface: "wg0".into(),
        };
        assert!(vpn.validate().is_ok());
        vpn.vpn_endpoint = "http://vpn.example.com:51820".into();
        assert!(vpn.validate().is_err());
        vpn.vpn_endpoint = "vpn.example.com:51820".into();
        vpn.wg_interface = "..".into();
        assert!(vpn.validate().is_err());

        let obfs = ObfsNetworkSettings {
            enabled: true,
            mode: ObfsMode::LowOverheadV1,
            bind_addr: "0.0.0.0:0".into(),
            public_endpoint: "vpn.example.com:47358".into(),
            path_mtu: 1500,
        };
        assert!(obfs.validate().is_err());
    }

    #[test]
    fn dns_validation_normalizes_domains_and_rejects_unsafe_inputs() {
        assert_eq!(
            normalize_dns_domain("API.Corp.Example.COM.").unwrap(),
            "api.corp.example.com"
        );
        assert!(normalize_dns_domain("*.example.com").is_err());
        assert!(normalize_dns_domain("localhost").is_err());

        let valid = DnsNetworkSettings {
            mode: ClientDnsMode::Global,
            default_upstreams: vec!["223.5.5.5:53".into()],
            forward_rules: vec![DnsForwardRule {
                domain: "internal.example.com".into(),
                upstreams: vec!["10.0.0.53:53".into()],
            }],
            static_records: vec![DnsStaticRecord {
                name: "service.internal.example.com".into(),
                address: "10.0.0.10".parse().unwrap(),
                ttl: 300,
            }],
        };
        assert!(valid.validate().is_ok());
        let mut invalid = valid;
        invalid.default_upstreams = vec!["223.5.5.5:5353".into()];
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn dns_upstream_accepts_plain_dot_and_doh_only() {
        let tls = |host: &str, port| DnsUpstream::Tls {
            host: host.into(),
            port,
        };
        let https = |host: &str, url: &str| DnsUpstream::Https {
            host: host.into(),
            url: url.into(),
        };
        for (input, expected) in [
            (
                "223.5.5.5:53",
                DnsUpstream::Plain("223.5.5.5:53".parse().unwrap()),
            ),
            ("tls://223.5.5.5", tls("223.5.5.5", 853)),
            ("tls://DNS.alidns.com:8853", tls("dns.alidns.com", 8853)),
            (
                "https://223.5.5.5/dns-query",
                https("223.5.5.5", "https://223.5.5.5:443/dns-query"),
            ),
            (
                "https://doh.pub:8443/dns-query?x=1",
                https("doh.pub", "https://doh.pub:8443/dns-query?x=1"),
            ),
        ] {
            assert_eq!(input.parse::<DnsUpstream>().unwrap(), expected, "{input}");
            assert!(validate_dns_upstream(input).is_ok(), "{input}");
        }
        for input in [
            "",
            "223.5.5.5",
            "223.5.5.5:853",
            "[2400:3200::1]:53",
            "tls://",
            "tls://223.5.5.5:0",
            "tls://223.5.5.5:70000",
            "tls://223.5.5.999",
            "tls://localhost",
            "tls://223.5.5.5/path",
            "http://223.5.5.5/dns-query",
            "https://223.5.5.5",
            "https://223.5.5.5/",
            "https://user@dns.alidns.com/dns-query",
            "https://dns.google/dns-query{?dns}",
            "https://dns.google/a,b",
            "https://dns.google/a b",
        ] {
            assert!(validate_dns_upstream(input).is_err(), "{input}");
        }
        assert_eq!(
            "tls://10.8.0.1".parse::<DnsUpstream>().unwrap().ip(),
            Some("10.8.0.1".parse().unwrap())
        );
        assert_eq!("tls://dot.pub".parse::<DnsUpstream>().unwrap().ip(), None);
    }

    #[test]
    fn integration_update_rejects_unknown_fields_at_every_sensitive_layer() {
        let base = serde_json::json!({
            "feishu_login": {
                "enabled": false,
                "app_id": null,
                "redirect_uri": null,
                "app_secret": { "value": null, "clear": false }
            },
            "feishu_approval": {
                "enabled": false,
                "approval_code": null,
                "group_control_id": null,
                "expiry_control_id": null,
                "reason_control_id": null,
                "verification_token": { "value": null, "clear": false },
                "encrypt_key": { "value": null, "clear": false }
            },
            "external_options": { "token": { "value": null, "clear": false } }
        });
        assert!(serde_json::from_value::<UpdateIntegrationSettingsRequest>(base.clone()).is_ok());

        let mut top = base.clone();
        top["unexpected"] = serde_json::json!(true);
        assert!(serde_json::from_value::<UpdateIntegrationSettingsRequest>(top).is_err());
        let mut secret = base;
        secret["feishu_login"]["app_secret"]["unexpected"] = serde_json::json!(true);
        assert!(serde_json::from_value::<UpdateIntegrationSettingsRequest>(secret).is_err());
    }
}
