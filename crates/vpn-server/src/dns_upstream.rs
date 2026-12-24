//! 内置 DNS 的上游查询：明文 UDP/TCP、DoT（RFC 7858）与 DoH（RFC 8484）。

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context};
use hickory_proto::op::Message;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{lookup_host, TcpStream, UdpSocket},
    time::timeout,
};
use tokio_rustls::{client::TlsStream, TlsConnector};
use vpn_api_types::system::DnsUpstream;

/// 单个上游的总预算（含建连与握手）。客户端探测按最多 8 个上游各 2 秒计算等待上限。
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(2);
/// 复用连接的预算；对端静默失效时，仍留出时间新建连接。
const REUSED_TIMEOUT: Duration = Duration::from_millis(800);
/// 公共 DoT 服务通常约 10 秒后关闭空闲连接。
const IDLE_LIMIT: Duration = Duration::from_secs(8);
const MAX_IDLE_PER_UPSTREAM: usize = 8;
const MAX_DNS_PACKET: usize = 65_535;
const DNS_MESSAGE: &str = "application/dns-message";

type DotKey = (String, u16);
type DotStream = TlsStream<TcpStream>;

pub(crate) struct UpstreamClient {
    tls: TlsConnector,
    http: reqwest::Client,
    /// 只存放空闲连接；使用中的连接由查询独占，出错或被取消时直接丢弃。
    idle: Mutex<HashMap<DotKey, Vec<(DotStream, Instant)>>>,
}

impl UpstreamClient {
    pub(crate) fn new() -> anyhow::Result<Self> {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        Self::with_roots(roots)
    }

    fn with_roots(roots: RootCertStore) -> anyhow::Result<Self> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("初始化加密 DNS 的 TLS 配置失败")?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(config.clone())
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .pool_idle_timeout(IDLE_LIMIT)
            .pool_max_idle_per_host(MAX_IDLE_PER_UPSTREAM)
            .build()
            .context("初始化 DoH 客户端失败")?;
        Ok(Self {
            tls: TlsConnector::from(Arc::new(config)),
            http,
            idle: Mutex::default(),
        })
    }

    /// 查询一个上游。任何失败都返回错误，绝不自行降级为明文。
    pub(crate) async fn query(
        &self,
        request: &[u8],
        upstream: &DnsUpstream,
    ) -> anyhow::Result<Vec<u8>> {
        // 包括建连、握手和读写的总预算，避免多个上游叠加超时无限拖长查询。
        timeout(UPSTREAM_TIMEOUT, async {
            match upstream {
                DnsUpstream::Plain(address) => query_plain(request, *address).await,
                DnsUpstream::Tls { host, port } => self.query_dot(request, host, *port).await,
                DnsUpstream::Https { url, .. } => self.query_doh(request, url).await,
            }
        })
        .await
        .context("DNS 上游总查询超时")?
    }

    async fn query_dot(&self, request: &[u8], host: &str, port: u16) -> anyhow::Result<Vec<u8>> {
        let key = (host.to_owned(), port);
        // 空闲连接随时可能已被对端关闭，失败一次就改用新连接，不逐个尝试。
        if let Some(mut stream) = self.take_idle(&key) {
            if let Ok(Ok(response)) =
                timeout(REUSED_TIMEOUT, exchange_framed(&mut stream, request)).await
            {
                self.put_idle(key, stream);
                return Ok(response);
            }
        }
        let mut addresses: Vec<SocketAddr> = lookup_host((host, port))
            .await
            .context("解析 DoT 上游域名失败")?
            .collect();
        addresses.sort_by_key(SocketAddr::is_ipv6);
        let tcp = TcpStream::connect(addresses.as_slice())
            .await
            .context("连接 DoT 上游失败")?;
        tcp.set_nodelay(true)?;
        let name = ServerName::try_from(host.to_owned()).context("DoT 上游主机名非法")?;
        let mut stream = self
            .tls
            .connect(name, tcp)
            .await
            .context("DoT 上游 TLS 握手失败")?;
        let response = exchange_framed(&mut stream, request)
            .await
            .context("DoT 上游读写失败")?;
        self.put_idle(key, stream);
        Ok(response)
    }

    async fn query_doh(&self, request: &[u8], url: &str) -> anyhow::Result<Vec<u8>> {
        let mut response = self
            .http
            .post(url)
            .header(CONTENT_TYPE, DNS_MESSAGE)
            .header(ACCEPT, DNS_MESSAGE)
            .body(request.to_vec())
            .send()
            .await
            .context("请求 DoH 上游失败")?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(anyhow!("DoH 上游返回 HTTP {}", response.status()));
        }
        let is_dns = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case(DNS_MESSAGE));
        if !is_dns {
            return Err(anyhow!("DoH 上游返回的不是 DNS 报文"));
        }
        let mut packet = Vec::new();
        while let Some(chunk) = response.chunk().await.context("读取 DoH 响应失败")? {
            if packet.len() + chunk.len() > MAX_DNS_PACKET {
                return Err(anyhow!("DoH 响应过大"));
            }
            packet.extend_from_slice(&chunk);
        }
        Ok(packet)
    }

    fn take_idle(&self, key: &DotKey) -> Option<DotStream> {
        let mut idle = self.idle.lock().unwrap_or_else(|error| error.into_inner());
        let streams = idle.get_mut(key)?;
        // 末尾最新；最新的都已过期时，其余也一定过期。
        let latest = streams
            .pop()
            .filter(|(_, since)| since.elapsed() < IDLE_LIMIT);
        if latest.is_none() {
            idle.remove(key);
        }
        latest.map(|(stream, _)| stream)
    }

    fn put_idle(&self, key: DotKey, stream: DotStream) {
        let mut idle = self.idle.lock().unwrap_or_else(|error| error.into_inner());
        // 顺带清理已从配置中移除或不再使用的上游。
        idle.retain(|_, streams| {
            streams.retain(|(_, since)| since.elapsed() < IDLE_LIMIT);
            !streams.is_empty()
        });
        let streams = idle.entry(key).or_default();
        if streams.len() < MAX_IDLE_PER_UPSTREAM {
            streams.push((stream, Instant::now()));
        }
    }
}

async fn query_plain(request: &[u8], upstream: SocketAddr) -> anyhow::Result<Vec<u8>> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.connect(upstream).await?;
    socket.send(request).await?;
    let mut buffer = vec![0_u8; MAX_DNS_PACKET];
    let length = socket.recv(&mut buffer).await?;
    buffer.truncate(length);
    let response = Message::from_vec(&buffer).context("DNS UDP 上游返回非法报文")?;
    if response.truncation {
        let mut stream = TcpStream::connect(upstream).await?;
        return exchange_framed(&mut stream, request).await;
    }
    Ok(buffer)
}

/// DNS over TCP 与 DoT 共用的两字节长度前缀帧。
async fn exchange_framed<S>(stream: &mut S, request: &[u8]) -> anyhow::Result<Vec<u8>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let length = u16::try_from(request.len()).context("DNS 请求过大")?;
    let mut frame = Vec::with_capacity(request.len() + 2);
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(request);
    stream.write_all(&frame).await?;
    stream.flush().await?;
    let mut response = vec![0_u8; usize::from(stream.read_u16().await?)];
    stream.read_exact(&mut response).await?;
    // 复用连接上的错位响应不能交给后续查询。
    if response.get(..2) != request.get(..2) {
        return Err(anyhow!("DNS 上游响应 ID 不匹配"));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use std::{
        net::Ipv4Addr,
        str::FromStr,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use hickory_proto::{
        op::Query,
        rr::{rdata::A, Name, RData, Record, RecordType},
    };
    use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;

    fn query(id: u16, name: &str, kind: RecordType) -> Vec<u8> {
        let mut message = Message::query();
        message.metadata.id = id;
        message.metadata.recursion_desired = true;
        message.add_query(Query::query(Name::from_str(name).unwrap(), kind));
        message.to_vec().unwrap()
    }

    fn answer(request: &[u8], truncated: bool) -> Vec<u8> {
        let request = Message::from_vec(request).unwrap();
        let query = request.queries[0].clone();
        let mut response = Message::response(request.id, request.op_code);
        response.metadata.truncation = truncated;
        response.add_query(query.clone());
        if !truncated {
            response.add_answer(Record::from_rdata(
                query.name().clone(),
                60,
                RData::A(A(Ipv4Addr::new(10, 4, 5, 6))),
            ));
        }
        response.to_vec().unwrap()
    }

    /// 证书只对 127.0.0.1 有效，用来覆盖按 IP 校验证书的场景。
    fn tls_pair() -> (TlsAcceptor, RootCertStore) {
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let key = PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key.into())
            .unwrap();
        (TlsAcceptor::from(Arc::new(config)), roots)
    }

    /// 每条连接最多应答 `per_connection` 次后关闭；返回地址与已接受的连接数。
    async fn dot_server(
        acceptor: TlsAcceptor,
        per_connection: usize,
    ) -> (DnsUpstream, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(tcp).await else {
                        return;
                    };
                    for _ in 0..per_connection {
                        let Ok(length) = stream.read_u16().await else {
                            return;
                        };
                        let mut request = vec![0; usize::from(length)];
                        stream.read_exact(&mut request).await.unwrap();
                        let response = answer(&request, false);
                        stream.write_u16(response.len() as u16).await.unwrap();
                        stream.write_all(&response).await.unwrap();
                        stream.flush().await.unwrap();
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });
        let upstream = format!("tls://127.0.0.1:{port}").parse().unwrap();
        (upstream, accepted)
    }

    async fn resolve(client: &UpstreamClient, id: u16, upstream: &DnsUpstream) -> Message {
        let packet = client
            .query(&query(id, "enc.example.com", RecordType::A), upstream)
            .await
            .unwrap();
        let message = Message::from_vec(&packet).unwrap();
        assert_eq!(message.id, id);
        assert_eq!(message.answers.len(), 1);
        message
    }

    #[tokio::test]
    async fn dot_reuses_the_connection() {
        let (acceptor, roots) = tls_pair();
        let (upstream, accepted) = dot_server(acceptor, usize::MAX).await;
        let client = UpstreamClient::with_roots(roots).unwrap();
        for id in 1..=3 {
            resolve(&client, id, &upstream).await;
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dot_reconnects_when_the_server_closed_the_idle_connection() {
        let (acceptor, roots) = tls_pair();
        let (upstream, accepted) = dot_server(acceptor, 1).await;
        let client = UpstreamClient::with_roots(roots).unwrap();
        for id in 1..=3 {
            resolve(&client, id, &upstream).await;
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn dot_rejects_untrusted_certificates_without_sending_the_query() {
        let (acceptor, _) = tls_pair();
        let (_, other_roots) = tls_pair();
        let (upstream, _) = dot_server(acceptor, usize::MAX).await;
        let client = UpstreamClient::with_roots(other_roots).unwrap();
        let error = client
            .query(&query(1, "enc.example.com", RecordType::A), &upstream)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("TLS 握手失败"), "{error:#}");
    }

    /// 应答一次 DoH 请求，返回收到的请求头。
    async fn doh_once(
        acceptor: TlsAcceptor,
        head: &'static str,
    ) -> (DnsUpstream, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(tcp).await.unwrap();
            let mut received = Vec::new();
            let (headers, body_start, body_length) = loop {
                let mut chunk = [0; 2048];
                let length = stream.read(&mut chunk).await.unwrap();
                assert!(length > 0);
                received.extend_from_slice(&chunk[..length]);
                if let Some(end) = received.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8(received[..end].to_vec())
                        .unwrap()
                        .to_ascii_lowercase();
                    let length = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    break (headers, end + 4, length);
                }
            };
            while received.len() < body_start + body_length {
                let mut chunk = [0; 2048];
                let length = stream.read(&mut chunk).await.unwrap();
                assert!(length > 0);
                received.extend_from_slice(&chunk[..length]);
            }
            let response = answer(&received[body_start..], false);
            let head = format!("{head}\r\nContent-Length: {}\r\n\r\n", response.len());
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&response).await.unwrap();
            let _ = stream.shutdown().await;
            headers
        });
        let upstream = format!("https://127.0.0.1:{port}/dns-query")
            .parse()
            .unwrap();
        (upstream, worker)
    }

    #[tokio::test]
    async fn doh_posts_dns_messages() {
        let (acceptor, roots) = tls_pair();
        let (upstream, worker) = doh_once(
            acceptor,
            "HTTP/1.1 200 OK\r\nContent-Type: application/dns-message",
        )
        .await;
        let client = UpstreamClient::with_roots(roots).unwrap();
        resolve(&client, 7, &upstream).await;
        let headers = worker.await.unwrap();
        assert!(headers.starts_with("post /dns-query http/1.1"), "{headers}");
        assert!(headers.contains("content-type: application/dns-message"));
        assert!(headers.contains("accept: application/dns-message"));
    }

    #[tokio::test]
    async fn doh_rejects_redirects_and_non_dns_bodies() {
        for (head, expected) in [
            (
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/dns-query",
                "HTTP 302",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Type: text/html",
                "不是 DNS 报文",
            ),
        ] {
            let (acceptor, roots) = tls_pair();
            let (upstream, worker) = doh_once(acceptor, head).await;
            let error = UpstreamClient::with_roots(roots)
                .unwrap()
                .query(&query(1, "enc.example.com", RecordType::A), &upstream)
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            worker.await.unwrap();
        }
    }

    #[tokio::test]
    async fn truncated_udp_response_falls_back_to_tcp() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let udp = UdpSocket::bind(address).await.unwrap();
        let udp_worker = tokio::spawn(async move {
            let mut buffer = [0_u8; 512];
            let (length, source) = udp.recv_from(&mut buffer).await.unwrap();
            let response = answer(&buffer[..length], true);
            udp.send_to(&response, source).await.unwrap();
        });
        let tcp_worker = tokio::spawn(async move {
            let (mut stream, _) = tcp.accept().await.unwrap();
            let length = usize::from(stream.read_u16().await.unwrap());
            let mut request = vec![0_u8; length];
            stream.read_exact(&mut request).await.unwrap();
            let response = answer(&request, false);
            stream.write_u16(response.len() as u16).await.unwrap();
            stream.write_all(&response).await.unwrap();
        });
        let client = UpstreamClient::new().unwrap();
        let response = resolve(&client, 12, &DnsUpstream::Plain(address)).await;
        udp_worker.await.unwrap();
        tcp_worker.await.unwrap();
        assert!(!response.truncation);
    }

    /// 需要公网：`cargo test -p vpn-server --lib live_public -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "访问公网加密 DNS"]
    async fn live_public_encrypted_upstreams() {
        let client = UpstreamClient::new().unwrap();
        for upstream in [
            "tls://223.5.5.5",
            "tls://dns.alidns.com",
            "tls://1.12.12.12",
            "tls://dot.pub",
            "https://223.5.5.5/dns-query",
            "https://1.12.12.12/dns-query",
            "https://doh.pub/dns-query",
        ] {
            let parsed = upstream.parse().unwrap();
            // 根 NS 是客户端判断 VPN DNS 是否可用的探测查询。
            for (id, name, kind) in [
                (1, "www.baidu.com.", RecordType::A),
                (2, ".", RecordType::NS),
                (3, "www.qq.com.", RecordType::A),
            ] {
                let started = Instant::now();
                let packet = client.query(&query(id, name, kind), &parsed).await;
                let packet = packet.unwrap_or_else(|error| panic!("{upstream} {name}: {error:#}"));
                let message = Message::from_vec(&packet).unwrap();
                assert!(!message.answers.is_empty(), "{upstream} {name}");
                println!("{upstream} {name} {:?}", started.elapsed());
            }
        }
    }
}
