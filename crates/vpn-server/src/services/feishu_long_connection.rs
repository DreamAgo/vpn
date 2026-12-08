//! 飞书事件长连接：服务端主动与飞书建立 WebSocket，无需公网回调地址。
//!
//! 协议对齐官方 SDK（larksuite/oapi-sdk-go `ws` 包）：
//! 1. `POST /callback/ws/endpoint` 用 App ID/Secret 换取一次性 wss 地址与心跳参数；
//! 2. 帧为 protobuf `pbbp2.Frame`，method 0 为控制帧（ping/pong），1 为数据帧；
//! 3. 数据帧可能分片（`sum`/`seq`/`message_id`），合并后按事件处理；
//! 4. 每个事件以原帧回执 `{"code":200}`，处理失败回 500 让飞书重投。

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_tungstenite::{tungstenite::Message, Connector};
use vpn_core::{AppError, Result};

use super::{
    feishu_approval_service::decrypt_event, FeishuApprovalService, FeishuDirectoryService,
};

const ENDPOINT_URL: &str = "https://open.feishu.cn/callback/ws/endpoint";
const FRAME_CONTROL: i32 = 0;
const FRAME_DATA: i32 = 1;
const PONG_GRACE: Duration = Duration::from_secs(5);
const FRAGMENT_TTL: Duration = Duration::from_secs(10);
const MAX_FRAGMENTS: usize = 256;
const MAX_PENDING_MESSAGES: usize = 64;

/// 长连接送达的事件最终落到哪里；抽象出来便于测试。
#[async_trait]
pub trait FeishuEventSink: Send + Sync {
    async fn deliver(&self, event: &Value) -> Result<()>;
}

/// 生产实现：通讯录事件交给用户状态同步，其余交给审批 inbox，与 Webhook 分发一致。
pub struct ServiceEventSink {
    approval: Option<Arc<FeishuApprovalService>>,
    directory: Option<Arc<FeishuDirectoryService>>,
}

impl ServiceEventSink {
    pub fn new(
        approval: Option<Arc<FeishuApprovalService>>,
        directory: Option<Arc<FeishuDirectoryService>>,
    ) -> Self {
        Self {
            approval,
            directory,
        }
    }
}

#[async_trait]
impl FeishuEventSink for ServiceEventSink {
    async fn deliver(&self, event: &Value) -> Result<()> {
        let event_type = event
            .pointer("/header/event_type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if event_type.starts_with("contact.") {
            return match &self.directory {
                Some(directory) => directory.accept_long_connection_event(event).await,
                None => {
                    tracing::debug!(event_type, "未启用飞书用户状态同步，忽略长连接事件");
                    Ok(())
                }
            };
        }
        match &self.approval {
            Some(approval) => approval.accept_long_connection_event(event).await,
            None => {
                tracing::debug!(event_type, "未启用飞书审批，忽略长连接事件");
                Ok(())
            }
        }
    }
}

pub struct FeishuLongConnection {
    http: reqwest::Client,
    endpoint_url: String,
    app_id: String,
    app_secret: String,
    encrypt_key: Option<String>,
    sink: Arc<dyn FeishuEventSink>,
}

impl FeishuLongConnection {
    pub fn new(
        app_id: String,
        app_secret: String,
        encrypt_key: Option<String>,
        sink: Arc<dyn FeishuEventSink>,
    ) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| AppError::Internal(Box::new(error)))?,
            endpoint_url: ENDPOINT_URL.to_string(),
            app_id,
            app_secret,
            encrypt_key,
            sink,
        })
    }

    pub fn spawn(self) {
        tokio::spawn(async move { self.run().await });
    }

    async fn run(self) {
        let mut timing = Timing::default();
        loop {
            let mut connected = false;
            if let Err(error) = self.session(&mut timing, &mut connected).await {
                tracing::warn!(error = %error, "飞书事件长连接中断，稍后重连");
            }
            // 与官方 SDK 一致：断线后先随机抖动重连，连不上再按服务端下发的间隔重试。
            let delay = if connected {
                timing.jitter()
            } else {
                timing.reconnect_interval
            };
            tokio::time::sleep(delay).await;
        }
    }

    async fn session(&self, timing: &mut Timing, connected: &mut bool) -> Result<()> {
        let endpoint = self.fetch_endpoint().await?;
        if let Some(config) = endpoint.client_config {
            timing.apply(config);
        }
        let url = reqwest::Url::parse(&endpoint.url)
            .map_err(|_| AppError::Config("飞书长连接地址非法".into()))?;
        if url.scheme() != "wss" || url.host_str().is_none() {
            return Err(AppError::Config("飞书长连接地址必须为 wss".into()));
        }
        let host = url.host_str().unwrap_or_default().to_string();
        let service_id = url
            .query_pairs()
            .find(|(key, _)| key == "service_id")
            .and_then(|(_, value)| value.parse::<i32>().ok())
            .unwrap_or_default();

        let (socket, _) = tokio_tungstenite::connect_async_tls_with_config(
            endpoint.url.as_str(),
            None,
            false,
            Some(tls_connector()?),
        )
        .await
        .map_err(handshake_error)?;
        *connected = true;
        // 地址里含一次性凭据，只记录主机。
        tracing::info!(%host, "飞书事件长连接已建立");

        let (mut writer, mut reader) = socket.split();
        let mut ping = tokio::time::interval(timing.ping_interval);
        let mut fragments = Fragments::default();
        let mut deadline = tokio::time::Instant::now() + timing.pong_wait();
        loop {
            tokio::select! {
                _ = ping.tick() => {
                    writer
                        .send(Message::Binary(Frame::ping(service_id).encode().into()))
                        .await
                        .map_err(ws_error)?;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Err(AppError::Config("飞书长连接心跳超时".into()));
                }
                message = reader.next() => {
                    let message = message
                        .ok_or_else(|| AppError::Config("飞书长连接被关闭".into()))?
                        .map_err(ws_error)?;
                    deadline = tokio::time::Instant::now() + timing.pong_wait();
                    let bytes = match message {
                        Message::Binary(bytes) => bytes,
                        Message::Close(_) => {
                            return Err(AppError::Config("飞书长连接被服务端关闭".into()));
                        }
                        _ => continue,
                    };
                    let frame = match Frame::decode(&bytes) {
                        Ok(frame) => frame,
                        Err(error) => {
                            tracing::warn!(error = %error, "飞书长连接帧解析失败");
                            continue;
                        }
                    };
                    match frame.method {
                        FRAME_CONTROL => {
                            let before = timing.ping_interval;
                            handle_control(&frame, timing);
                            if timing.ping_interval != before {
                                ping = tokio::time::interval_at(
                                    tokio::time::Instant::now() + timing.ping_interval,
                                    timing.ping_interval,
                                );
                            }
                        }
                        FRAME_DATA => {
                            if let Some(reply) = self.handle_data(frame, &mut fragments).await {
                                writer
                                    .send(Message::Binary(reply.encode().into()))
                                    .await
                                    .map_err(ws_error)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    async fn fetch_endpoint(&self) -> Result<Endpoint> {
        #[derive(Serialize)]
        struct Request<'a> {
            #[serde(rename = "AppID")]
            app_id: &'a str,
            #[serde(rename = "AppSecret")]
            app_secret: &'a str,
        }
        #[derive(Deserialize)]
        struct Response {
            code: i64,
            #[serde(default)]
            msg: String,
            data: Option<Data>,
        }
        #[derive(Deserialize)]
        struct Data {
            #[serde(rename = "URL", default)]
            url: String,
            #[serde(rename = "ClientConfig")]
            client_config: Option<ClientConfig>,
        }
        let response = self
            .http
            .post(&self.endpoint_url)
            .header("locale", "zh")
            .json(&Request {
                app_id: &self.app_id,
                app_secret: &self.app_secret,
            })
            .send()
            .await
            .map_err(|error| AppError::Config(format!("请求飞书长连接地址失败：{error}")))?;
        let status = response.status();
        let body = response
            .json::<Response>()
            .await
            .map_err(|_| AppError::Config(format!("飞书长连接地址响应异常（HTTP {status}）")))?;
        if body.code != 0 {
            return Err(AppError::Config(format!(
                "飞书拒绝建立长连接（code {}）：{}",
                body.code, body.msg
            )));
        }
        let data = body
            .data
            .filter(|data| !data.url.is_empty())
            .ok_or_else(|| AppError::Config("飞书未返回长连接地址".into()))?;
        Ok(Endpoint {
            url: data.url,
            client_config: data.client_config,
        })
    }

    /// 返回需要回写的回执帧；非事件或分片未齐时不回执（与官方 SDK 一致）。
    async fn handle_data(&self, frame: Frame, fragments: &mut Fragments) -> Option<Frame> {
        let sum = frame.header_number("sum").unwrap_or(1);
        let seq = frame.header_number("seq").unwrap_or(0);
        let message_id = frame.header("message_id").unwrap_or_default().to_string();
        let payload = frame.payload.clone().unwrap_or_default();
        let payload = if sum > 1 {
            fragments.push(&message_id, sum, seq, payload)?
        } else {
            payload
        };
        if frame.header("type") != Some("event") {
            return None;
        }
        let started = Instant::now();
        let code = match self.dispatch(&payload).await {
            Ok(()) => 200,
            Err(error) => {
                tracing::warn!(%message_id, error = %error, "飞书长连接事件处理失败，等待飞书重投");
                500
            }
        };
        let mut reply = frame;
        reply
            .headers
            .push(("biz_rt".into(), started.elapsed().as_millis().to_string()));
        reply.payload = Some(
            serde_json::to_vec(&serde_json::json!({
                "code": code,
                "headers": null,
                "data": null,
            }))
            .unwrap_or_default(),
        );
        Some(reply)
    }

    async fn dispatch(&self, payload: &[u8]) -> Result<()> {
        let mut event: Value = serde_json::from_slice(payload)
            .map_err(|_| AppError::Validation("飞书长连接事件 JSON 非法".into()))?;
        // 长连接默认推送明文；若应用后台配置了 Encrypt Key，则兼容解密。
        if let Some(encrypted) = event.get("encrypt").and_then(Value::as_str) {
            let key = self.encrypt_key.as_deref().ok_or_else(|| {
                AppError::Config("飞书长连接事件已加密，但未配置 Encrypt Key".into())
            })?;
            event = serde_json::from_slice(&decrypt_event(key, encrypted)?)
                .map_err(|_| AppError::Validation("飞书长连接事件密文内容非法".into()))?;
        }
        self.sink.deliver(&event).await
    }
}

struct Endpoint {
    url: String,
    client_config: Option<ClientConfig>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
struct ClientConfig {
    #[serde(rename = "ReconnectInterval", default)]
    reconnect_interval: u64,
    #[serde(rename = "ReconnectNonce", default)]
    reconnect_nonce: u64,
    #[serde(rename = "PingInterval", default)]
    ping_interval: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Timing {
    reconnect_interval: Duration,
    reconnect_nonce: Duration,
    ping_interval: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        // 官方 SDK 的初始值；建连后以飞书下发为准。
        Self {
            reconnect_interval: Duration::from_secs(120),
            reconnect_nonce: Duration::from_secs(30),
            ping_interval: Duration::from_secs(120),
        }
    }
}

impl Timing {
    fn apply(&mut self, config: ClientConfig) {
        if config.reconnect_interval > 0 {
            self.reconnect_interval = Duration::from_secs(config.reconnect_interval);
        }
        if config.reconnect_nonce > 0 {
            self.reconnect_nonce = Duration::from_secs(config.reconnect_nonce);
        }
        if config.ping_interval > 0 {
            self.ping_interval = Duration::from_secs(config.ping_interval);
        }
    }

    fn pong_wait(&self) -> Duration {
        self.ping_interval * 2 + PONG_GRACE
    }

    fn jitter(&self) -> Duration {
        let max = self.reconnect_nonce.as_millis().max(1) as u64;
        Duration::from_millis(rand::random::<u64>() % max)
    }
}

fn handle_control(frame: &Frame, timing: &mut Timing) {
    if frame.header("type") != Some("pong") {
        return;
    }
    let Some(payload) = frame.payload.as_deref().filter(|p| !p.is_empty()) else {
        return;
    };
    match serde_json::from_slice::<ClientConfig>(payload) {
        Ok(config) => timing.apply(config),
        Err(_) => tracing::warn!("飞书长连接下发的配置无法解析"),
    }
}

/// 分片缓存：按 message_id 聚合，过期丢弃，并限制总量避免内存被异常分片占满。
/// 某条消息已收到的分片：首片到达时间与按 seq 排列的分片槽位。
type PendingParts = (Instant, Vec<Option<Vec<u8>>>);

#[derive(Default)]
struct Fragments {
    pending: HashMap<String, PendingParts>,
}

impl Fragments {
    fn push(
        &mut self,
        message_id: &str,
        sum: usize,
        seq: usize,
        payload: Vec<u8>,
    ) -> Option<Vec<u8>> {
        let now = Instant::now();
        self.pending
            .retain(|_, (created, _)| now.duration_since(*created) < FRAGMENT_TTL);
        if message_id.is_empty() || sum > MAX_FRAGMENTS || seq >= sum {
            tracing::warn!(message_id, sum, seq, "丢弃非法的飞书长连接分片");
            return None;
        }
        if !self.pending.contains_key(message_id) && self.pending.len() >= MAX_PENDING_MESSAGES {
            tracing::warn!("飞书长连接待合并分片过多，丢弃新消息");
            return None;
        }
        let entry = self
            .pending
            .entry(message_id.to_string())
            .or_insert_with(|| (now, vec![None; sum]));
        if entry.1.len() != sum {
            entry.1 = vec![None; sum];
        }
        entry.1[seq] = Some(payload);
        if entry.1.iter().any(Option::is_none) {
            return None;
        }
        let (_, parts) = self.pending.remove(message_id)?;
        Some(parts.into_iter().flatten().flatten().collect())
    }
}

/// `pbbp2.Frame` 的最小 protobuf 编解码（proto2）。编码顺序与取舍逐字节对齐官方 SDK：
/// 字段 1-4 与字符串字段 6/7/9 总是写出，payload 仅在存在时写出。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Frame {
    seq_id: u64,
    log_id: u64,
    service: i32,
    method: i32,
    headers: Vec<(String, String)>,
    payload_encoding: String,
    payload_type: String,
    payload: Option<Vec<u8>>,
    log_id_new: String,
}

impl Frame {
    fn ping(service: i32) -> Self {
        Self {
            service,
            method: FRAME_CONTROL,
            headers: vec![("type".into(), "ping".into())],
            ..Self::default()
        }
    }

    fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn header_number(&self, key: &str) -> Option<usize> {
        self.header(key)?.parse().ok()
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint_field(&mut out, 1, self.seq_id);
        put_varint_field(&mut out, 2, self.log_id);
        // int32 负数按 protobuf 规范符号扩展为 64 位 varint。
        put_varint_field(&mut out, 3, i64::from(self.service) as u64);
        put_varint_field(&mut out, 4, i64::from(self.method) as u64);
        for (key, value) in &self.headers {
            let mut header = Vec::new();
            put_bytes_field(&mut header, 1, key.as_bytes());
            put_bytes_field(&mut header, 2, value.as_bytes());
            put_bytes_field(&mut out, 5, &header);
        }
        put_bytes_field(&mut out, 6, self.payload_encoding.as_bytes());
        put_bytes_field(&mut out, 7, self.payload_type.as_bytes());
        if let Some(value) = &self.payload {
            put_bytes_field(&mut out, 8, value);
        }
        put_bytes_field(&mut out, 9, self.log_id_new.as_bytes());
        out
    }

    fn decode(buf: &[u8]) -> Result<Self> {
        let mut frame = Self::default();
        let mut reader = Reader::new(buf);
        while !reader.done() {
            let (field, wire) = reader.key()?;
            match (field, wire) {
                (1, 0) => frame.seq_id = reader.varint()?,
                (2, 0) => frame.log_id = reader.varint()?,
                (3, 0) => frame.service = reader.varint()? as i32,
                (4, 0) => frame.method = reader.varint()? as i32,
                (5, 2) => {
                    let mut header = Reader::new(reader.bytes()?);
                    let (mut key, mut value) = (String::new(), String::new());
                    while !header.done() {
                        match header.key()? {
                            (1, 2) => key = header.string()?,
                            (2, 2) => value = header.string()?,
                            (_, wire) => header.skip(wire)?,
                        }
                    }
                    frame.headers.push((key, value));
                }
                (6, 2) => frame.payload_encoding = reader.string()?,
                (7, 2) => frame.payload_type = reader.string()?,
                (8, 2) => frame.payload = Some(reader.bytes()?.to_vec()),
                (9, 2) => frame.log_id_new = reader.string()?,
                (_, wire) => reader.skip(wire)?,
            }
        }
        Ok(frame)
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_varint_field(out: &mut Vec<u8>, field: u64, value: u64) {
    put_varint(out, field << 3);
    put_varint(out, value);
}

fn put_bytes_field(out: &mut Vec<u8>, field: u64, value: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn done(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn varint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.buf.get(self.pos).ok_or_else(truncated)?;
            self.pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(AppError::Validation("飞书长连接帧 varint 过长".into()))
    }

    fn key(&mut self) -> Result<(u64, u8)> {
        let key = self.varint()?;
        Ok((key >> 3, (key & 0x7) as u8))
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or_else(truncated)?;
        let slice = self.buf.get(self.pos..end).ok_or_else(truncated)?;
        self.pos = end;
        Ok(slice)
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = usize::try_from(self.varint()?).map_err(|_| truncated())?;
        self.take(len)
    }

    fn string(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec())
            .map_err(|_| AppError::Validation("飞书长连接帧字符串非 UTF-8".into()))
    }

    fn skip(&mut self, wire: u8) -> Result<()> {
        match wire {
            0 => self.varint().map(|_| ()),
            1 => self.take(8).map(|_| ()),
            2 => self.bytes().map(|_| ()),
            5 => self.take(4).map(|_| ()),
            _ => Err(AppError::Validation(
                "飞书长连接帧含不支持的字段类型".into(),
            )),
        }
    }
}

fn truncated() -> AppError {
    AppError::Validation("飞书长连接帧被截断".into())
}

fn tls_connector() -> Result<Connector> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // 依赖树同时启用了 ring 与 aws-lc-rs，必须显式指定 provider，不能依赖进程默认值。
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| AppError::Internal(Box::new(error)))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config)))
}

fn handshake_error(error: tokio_tungstenite::tungstenite::Error) -> AppError {
    if let tokio_tungstenite::tungstenite::Error::Http(response) = &error {
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        return AppError::Config(format!(
            "飞书长连接握手被拒绝（HTTP {}，status {}，auth {}）：{}",
            response.status(),
            header("Handshake-Status"),
            header("Handshake-Autherrcode"),
            header("Handshake-Msg"),
        ));
    }
    ws_error(error)
}

fn ws_error(error: tokio_tungstenite::tungstenite::Error) -> AppError {
    AppError::Config(format!("飞书长连接通信失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<Value>>,
        fail: bool,
    }

    #[async_trait]
    impl FeishuEventSink for RecordingSink {
        async fn deliver(&self, event: &Value) -> Result<()> {
            self.events.lock().unwrap().push(event.clone());
            if self.fail {
                Err(AppError::Validation("boom".into()))
            } else {
                Ok(())
            }
        }
    }

    fn client(sink: Arc<RecordingSink>, encrypt_key: Option<&str>) -> FeishuLongConnection {
        FeishuLongConnection::new(
            "app".into(),
            "secret".into(),
            encrypt_key.map(str::to_string),
            sink,
        )
        .unwrap()
    }

    fn event_frame(headers: &[(&str, &str)], payload: &[u8]) -> Frame {
        Frame {
            seq_id: 7,
            log_id: 9,
            service: 42,
            method: FRAME_DATA,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            payload: Some(payload.to_vec()),
            ..Frame::default()
        }
    }

    /// 真实飞书联调：`FEISHU_APP_ID=… FEISHU_APP_SECRET=… cargo test -p vpn-server --lib
    /// live_long_connection -- --ignored --nocapture`。只建连并等待 pong，不处理事件。
    #[tokio::test]
    #[ignore = "需要真实飞书应用凭据与外网"]
    async fn live_long_connection_handshake_and_pong() {
        let app_id = std::env::var("FEISHU_APP_ID").expect("FEISHU_APP_ID");
        let app_secret = std::env::var("FEISHU_APP_SECRET").expect("FEISHU_APP_SECRET");
        let client =
            FeishuLongConnection::new(app_id, app_secret, None, Arc::new(RecordingSink::default()))
                .unwrap();
        let endpoint = client.fetch_endpoint().await.expect("获取长连接地址");
        println!("client config: {:?}", endpoint.client_config);
        let url = reqwest::Url::parse(&endpoint.url).unwrap();
        let service_id = url
            .query_pairs()
            .find(|(key, _)| key == "service_id")
            .and_then(|(_, value)| value.parse::<i32>().ok())
            .unwrap_or_default();
        let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
            endpoint.url.as_str(),
            None,
            false,
            Some(tls_connector().unwrap()),
        )
        .await
        .map_err(handshake_error)
        .expect("WebSocket 握手");
        println!("connected to {}", url.host_str().unwrap_or_default());
        socket
            .send(Message::Binary(Frame::ping(service_id).encode().into()))
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(15), async {
            while let Some(message) = socket.next().await {
                if let Message::Binary(bytes) = message.unwrap() {
                    let frame = Frame::decode(&bytes).unwrap();
                    println!("frame method={} headers={:?}", frame.method, frame.headers);
                    if frame.method == FRAME_CONTROL && frame.header("type") == Some("pong") {
                        return frame;
                    }
                }
            }
            panic!("连接在收到 pong 前关闭");
        })
        .await
        .expect("15 秒内未收到 pong");
        let mut timing = Timing::default();
        handle_control(&pong, &mut timing);
        println!("timing after pong: {timing:?}");
    }

    #[test]
    fn frame_round_trips_including_negative_service_and_unknown_fields() {
        let frame = Frame {
            seq_id: u64::MAX,
            log_id: 300,
            service: -5,
            method: FRAME_DATA,
            headers: vec![("type".into(), "event".into()), ("sum".into(), "1".into())],
            payload_encoding: "json".into(),
            payload_type: String::new(),
            payload: Some(b"{\"a\":1}".to_vec()),
            log_id_new: "trace".into(),
        };
        let mut bytes = frame.encode();
        // 未知字段（字段 15，fixed32）必须被跳过而不是报错。
        bytes.extend_from_slice(&[(15 << 3) | 5, 1, 2, 3, 4]);
        assert_eq!(Frame::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn ping_frame_matches_official_sdk_bytes() {
        // 官方 Go SDK NewPingFrame(3).Marshal() 的字节：required 字段即使为 0 也要写出。
        let expected = [
            0x08, 0x00, 0x10, 0x00, 0x18, 0x03, 0x20, 0x00, 0x2a, 0x0c, 0x0a, 0x04, b't', b'y',
            b'p', b'e', 0x12, 0x04, b'p', b'i', b'n', b'g', 0x32, 0x00, 0x3a, 0x00, 0x4a, 0x00,
        ];
        assert_eq!(Frame::ping(3).encode(), expected);
    }

    #[test]
    fn decode_rejects_truncated_frames() {
        let bytes = Frame::ping(1).encode();
        // 截断在 header 子消息中间。
        assert!(Frame::decode(&bytes[..15]).is_err());
        assert!(Frame::decode(&[0x42, 0x05, b'a']).is_err());
    }

    #[test]
    fn pong_payload_updates_timing() {
        let mut timing = Timing::default();
        let mut pong = Frame::ping(1);
        pong.headers = vec![("type".into(), "pong".into())];
        pong.payload =
            Some(br#"{"PingInterval":30,"ReconnectInterval":10,"ReconnectNonce":5}"#.to_vec());
        handle_control(&pong, &mut timing);
        assert_eq!(timing.ping_interval, Duration::from_secs(30));
        assert_eq!(timing.reconnect_interval, Duration::from_secs(10));
        assert_eq!(timing.pong_wait(), Duration::from_secs(65));
        assert!(timing.jitter() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn event_is_delivered_and_acknowledged_with_original_frame() {
        let sink = Arc::new(RecordingSink::default());
        let client = client(sink.clone(), None);
        let frame = event_frame(
            &[
                ("type", "event"),
                ("message_id", "m1"),
                ("sum", "1"),
                ("seq", "0"),
            ],
            br#"{"schema":"2.0","header":{"event_type":"contact.user.updated_v3"}}"#,
        );
        let reply = client
            .handle_data(frame.clone(), &mut Fragments::default())
            .await
            .unwrap();
        assert_eq!(sink.events.lock().unwrap().len(), 1);
        assert_eq!(
            (reply.seq_id, reply.service, reply.method),
            (7, 42, FRAME_DATA)
        );
        assert!(reply.header("biz_rt").is_some());
        let body: Value = serde_json::from_slice(reply.payload.as_deref().unwrap()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"code":200,"headers":null,"data":null})
        );
    }

    #[tokio::test]
    async fn handler_failure_is_acknowledged_as_500_for_redelivery() {
        let sink = Arc::new(RecordingSink {
            fail: true,
            ..RecordingSink::default()
        });
        let reply = client(sink, None)
            .handle_data(
                event_frame(&[("type", "event")], br#"{"uuid":"u"}"#),
                &mut Fragments::default(),
            )
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(reply.payload.as_deref().unwrap()).unwrap();
        assert_eq!(body["code"], 500);
    }

    #[tokio::test]
    async fn fragmented_event_is_reassembled_out_of_order() {
        let sink = Arc::new(RecordingSink::default());
        let client = client(sink.clone(), None);
        let mut fragments = Fragments::default();
        let second = event_frame(
            &[
                ("type", "event"),
                ("message_id", "m2"),
                ("sum", "2"),
                ("seq", "1"),
            ],
            br#""b"}"#,
        );
        assert!(client.handle_data(second, &mut fragments).await.is_none());
        let first = event_frame(
            &[
                ("type", "event"),
                ("message_id", "m2"),
                ("sum", "2"),
                ("seq", "0"),
            ],
            br#"{"a":"#,
        );
        assert!(client.handle_data(first, &mut fragments).await.is_some());
        assert_eq!(sink.events.lock().unwrap()[0], serde_json::json!({"a":"b"}));
    }

    #[tokio::test]
    async fn non_event_frames_and_bad_fragments_are_not_acknowledged() {
        let sink = Arc::new(RecordingSink::default());
        let client = client(sink.clone(), None);
        let mut fragments = Fragments::default();
        let card = event_frame(&[("type", "card")], b"{}");
        assert!(client.handle_data(card, &mut fragments).await.is_none());
        let bad = event_frame(
            &[
                ("type", "event"),
                ("message_id", "m3"),
                ("sum", "2"),
                ("seq", "5"),
            ],
            b"{}",
        );
        assert!(client.handle_data(bad, &mut fragments).await.is_none());
        assert!(sink.events.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn encrypted_payload_is_decrypted_with_configured_key() {
        use aes::Aes256;
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        use sha2::{Digest, Sha256};

        let plain = br#"{"uuid":"u1"}"#;
        let key: [u8; 32] = Sha256::digest(b"encrypt-key").into();
        let iv = [7u8; 16];
        let mut buffer = vec![0u8; plain.len() + 16];
        buffer[..plain.len()].copy_from_slice(plain);
        let cipher = cbc::Encryptor::<Aes256>::new(&key.into(), &iv.into())
            .encrypt_padded_mut::<Pkcs7>(&mut buffer, plain.len())
            .unwrap();
        let mut combined = iv.to_vec();
        combined.extend_from_slice(cipher);
        let payload =
            serde_json::to_vec(&serde_json::json!({"encrypt": STANDARD.encode(combined)})).unwrap();

        let sink = Arc::new(RecordingSink::default());
        client(sink.clone(), Some("encrypt-key"))
            .dispatch(&payload)
            .await
            .unwrap();
        assert_eq!(
            sink.events.lock().unwrap()[0],
            serde_json::json!({"uuid":"u1"})
        );

        let no_key = Arc::new(RecordingSink::default());
        assert!(client(no_key.clone(), None)
            .dispatch(&payload)
            .await
            .is_err());
        assert!(no_key.events.lock().unwrap().is_empty());
    }
}
