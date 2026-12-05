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

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::HeaderValue;
use serde::de::DeserializeOwned;
use serde::Serialize;
use vpn_api_types::{
    auth::{
        ChangePasswordRequest, FeishuAuthConfigResponse, FeishuAuthPollRequest,
        FeishuAuthPollResponse, FeishuAuthPollStatus, FeishuAuthStartResponse, LoginRequest,
        LoginResponse, LogoutRequest, RefreshRequest, RefreshResponse,
    },
    peer::{
        PeerHeartbeatRequest, PeerHeartbeatResponse, PeerRegisterRequest, PeerRegisterResponse,
    },
    ApiResponse,
};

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

/// HTTP API 客户端。
pub struct ApiClient {
    base_url: String,
    http: reqwest::Client,
    tokens: Mutex<Tokens>,
    refresh_lock: tokio::sync::Mutex<()>,
    device_key: Option<HeaderValue>,
    cluster_seen: AtomicBool,
    /// 控制面时钟减本机时钟（秒），取自最近一次响应的 HTTP `Date`；见 [`clock_offset_from_date`]。
    server_clock_offset: Arc<AtomicI64>,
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
        Self {
            base_url: normalize_base_url(base_url.into()),
            http,
            tokens: Mutex::new(Tokens::default()),
            refresh_lock: tokio::sync::Mutex::new(()),
            device_key: None,
            cluster_seen: AtomicBool::new(false),
            server_clock_offset: Arc::new(AtomicI64::new(0)),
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

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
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
            .http
            .get(self.url("/api/v1/auth/feishu/config"))
            .send()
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

    /// 本机时钟相对控制面的偏差（秒，控制面减本机）。偏差很小时为 0。
    ///
    /// 混淆握手时间戳只允许 15 秒误差；Windows 默认约一周才自动对时，系统时间偏差
    /// 超限时握手全部被丢弃。数据面用这个值校正时间戳，不依赖用户手动对时。
    pub fn server_clock_offset_secs(&self) -> i64 {
        self.server_clock_offset.load(Ordering::Relaxed)
    }

    /// 与本客户端共享、随每次控制面响应（心跳、网关上报等）更新的时钟偏差。
    /// 隧道持有它，系统中途对时后无需重连即可跟上。
    pub fn server_clock_offset(&self) -> Arc<AtomicI64> {
        self.server_clock_offset.clone()
    }

    fn observe_server_clock(&self, response: &reqwest::Response) {
        let Some(offset) = response
            .headers()
            .get(reqwest::header::DATE)
            .and_then(|value| value.to_str().ok())
            .and_then(|date| clock_offset_from_date(date, chrono::Utc::now().timestamp()))
        else {
            return;
        };
        let previous = self.server_clock_offset.swap(offset, Ordering::Relaxed);
        if offset != previous && (offset != 0 || previous != 0) {
            tracing::warn!(
                stage = "clock_offset",
                offset_secs = offset,
                previous_secs = previous,
                "本机系统时间与服务端不一致，数据通道握手将按服务端时间校正"
            );
        }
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
            self.http
                .get(self.url("/api/v1/peers/me/config"))
                .bearer_auth(token)
        };
        let resp = do_req(access.clone()).send().await?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            // 刷新后重试一次，并复用并发请求已经刷新出的 token。
            self.refresh_after_rejection(&access).await?;
            let access = self.require_access()?;
            let resp = do_req(access).send().await?;
            return Ok(resp.error_for_status()?.text().await?);
        }
        Ok(resp.error_for_status()?.text().await?)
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
        let resp = self.http.post(self.url(path)).json(body).send().await?;
        self.observe_server_clock(&resp);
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
        let mut request = self
            .http
            .post(self.url(path))
            .bearer_auth(access)
            .json(body);
        if peer_request {
            if let Some(key) = &self.device_key {
                request = request
                    .header("X-Vpn-Device-Key", key.clone())
                    .timeout(Duration::from_secs(10));
            }
        }
        let resp = request.send().await?;
        self.observe_server_clock(&resp);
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

/// Offsets below this are left at 0: `Date` has one-second resolution and the
/// response spends time in flight, so small differences are measurement noise and
/// well within the obfuscation layer's 15-second tolerance.
const MIN_CLOCK_CORRECTION_SECS: i64 = 3;
/// A `Date` this far off is more likely a broken proxy than a skewed clock.
const MAX_CLOCK_CORRECTION_SECS: i64 = 7 * 24 * 60 * 60;

/// Server clock minus local clock in seconds, from an HTTP `Date` header.
fn clock_offset_from_date(date: &str, local_now: i64) -> Option<i64> {
    let server = chrono::DateTime::parse_from_rfc2822(date).ok()?.timestamp();
    let offset = server - local_now;
    if offset.abs() > MAX_CLOCK_CORRECTION_SECS {
        return None;
    }
    Some(if offset.abs() < MIN_CLOCK_CORRECTION_SECS {
        0
    } else {
        offset
    })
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

    #[test]
    fn clock_offset_comes_from_the_http_date_header() {
        // Wed, 02 Dec 2026 11:51:16 GMT
        let server = 1_796_212_276;
        let date = "Wed, 02 Dec 2026 11:51:16 GMT";
        assert_eq!(clock_offset_from_date(date, server), Some(0));
        // Second-resolution noise is not corrected.
        assert_eq!(clock_offset_from_date(date, server - 2), Some(0));
        assert_eq!(clock_offset_from_date(date, server + 2), Some(0));
        // Local clock 40s behind / 5 minutes ahead of the server.
        assert_eq!(clock_offset_from_date(date, server - 40), Some(40));
        assert_eq!(clock_offset_from_date(date, server + 300), Some(-300));
        assert_eq!(clock_offset_from_date("not a date", server), None);
        assert_eq!(clock_offset_from_date(date, server - 30 * 86_400), None);
    }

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
