//! Story 4.12: ApiClient 端到端测试（用 wiremock 模拟服务端，无真实网络）。
//!
//! 覆盖：登录取 token、注册 peer、心跳、token 过期自动刷新重试、错误码映射。

use vpn_api_types::{
    auth::{FeishuAuthPollResponse, FeishuAuthPollStatus, LoginResponse, RefreshResponse},
    group::MyAccessGroupDto,
    peer::{PeerRegisterRequest, PeerRegisterResponse},
    ApiResponse,
};
use vpn_cli::api::{ApiClient, ControlUrlStore};
use vpn_cli::error::CliError;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ok_envelope<T: serde::Serialize>(data: T) -> serde_json::Value {
    serde_json::to_value(ApiResponse::success(data, "req".to_string(), 1)).unwrap()
}

fn err_envelope(code: i32, message: &str) -> serde_json::Value {
    serde_json::to_value(ApiResponse::<()>::error(
        code,
        message.to_string(),
        "req".to_string(),
        1,
    ))
    .unwrap()
}

#[tokio::test]
async fn disconnect_cancels_a_stalled_heartbeat() {
    use std::{sync::Arc, time::Duration};
    use vpn_cli::daemon::{run_heartbeat, RoutePolicy};

    let server = MockServer::start().await;
    Mock::given(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "atk".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;
    let received = Arc::new(tokio::sync::Notify::new());
    let signal = received.clone();
    Mock::given(path("/api/v1/peers/heartbeat"))
        .respond_with(move |_: &wiremock::Request| {
            signal.notify_one();
            ResponseTemplate::new(200)
                .set_body_json(ok_envelope(serde_json::Value::Null))
                .set_delay(Duration::from_secs(60))
        })
        .mount(&server)
        .await;
    let api = Arc::new(ApiClient::new(server.uri()).unwrap());
    api.login("alice", "pw").await.unwrap();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let mut task = tokio::spawn(run_heartbeat(
        api,
        None,
        None,
        receiver,
        None,
        RoutePolicy {
            allowed_routes: vec![],
            local_route_bypass: vec![],
        },
        None,
    ));
    tokio::time::timeout(Duration::from_secs(5), received.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), &mut task).await;
    task.abort();
    result
        .expect("disconnect waited for the stalled HTTP response")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn login_stores_tokens() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "atk".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    let resp = client.login("alice", "pw").await.unwrap();
    assert_eq!(resp.access_token, "atk");
    assert_eq!(client.access_token(), Some("atk".to_string()));
    assert_eq!(client.refresh_token(), Some("rtk".to_string()));
}

#[tokio::test]
async fn feishu_login_replaces_password_login_tokens_and_returns_username() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "password-atk".into(),
                refresh_token: "password-rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/feishu/poll"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_envelope(
            FeishuAuthPollResponse {
                status: FeishuAuthPollStatus::Complete,
                username: Some("bob".into()),
                login: Some(LoginResponse {
                    access_token: "feishu-atk".into(),
                    refresh_token: "feishu-rtk".into(),
                    access_expires_in: 900,
                    must_change_password: false,
                }),
            },
        )))
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    client.login("alice", "pw").await.unwrap();
    let response = client.feishu_poll("poll-token").await.unwrap();
    assert_eq!(response.username.as_deref(), Some("bob"));
    assert_eq!(client.access_token().as_deref(), Some("feishu-atk"));
    assert_eq!(client.refresh_token().as_deref(), Some("feishu-rtk"));
}

#[tokio::test]
async fn login_bad_credentials_maps_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(err_envelope(1001, "用户名或密码错误")),
        )
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    let err = client.login("alice", "wrong").await.unwrap_err();
    match err {
        CliError::Api { code, .. } => assert_eq!(code, 1001),
        other => panic!("expected Api error, got {other:?}"),
    }
}

#[tokio::test]
async fn register_peer_succeeds_with_bearer() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/peers/register"))
        .and(header("authorization", "Bearer atk"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(PeerRegisterResponse {
                vpn_ip: "10.8.0.5".into(),
                server_public_key: "spk".into(),
                server_endpoint: "vpn.example.com:51820".into(),
                vpn_subnet: "10.8.0.0/24".into(),
                allowed_routes: vec!["10.8.0.0/24".into()],
                local_route_bypass: vec![],
                transport: None,
                network_settings: None,
                dns: None,
            })),
        )
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    client.set_refresh_token("rtk");
    // 先模拟拿到 access token：直接走 login mock 太重，这里手动设置。
    // ApiClient 没有公开 set_access；用一次 refresh 注入。
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/refresh"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(RefreshResponse {
                access_token: "atk".into(),
                access_expires_in: 900,
            })),
        )
        .mount(&server)
        .await;
    client.refresh().await.unwrap();

    let req = PeerRegisterRequest {
        wg_public_key: "pk".into(),
        device_name: "dev".into(),
        os_info: None,
        client_version: None,
        capabilities: vec![],
    };
    let resp = client.register_peer(&req).await.unwrap();
    assert_eq!(resp.vpn_ip, "10.8.0.5");
    assert_eq!(resp.vpn_subnet, "10.8.0.0/24");
}

#[tokio::test]
async fn expired_access_token_triggers_refresh_and_retry() {
    let server = MockServer::start().await;

    // 第一次 register 用过期 token -> 返回 401 + code 1002。
    Mock::given(method("POST"))
        .and(path("/api/v1/peers/register"))
        .and(header("authorization", "Bearer stale"))
        .respond_with(ResponseTemplate::new(401).set_body_json(err_envelope(1002, "token 过期")))
        .mount(&server)
        .await;

    // refresh 换新 token。
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/refresh"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(RefreshResponse {
                access_token: "fresh".into(),
                access_expires_in: 900,
            })),
        )
        .mount(&server)
        .await;

    // 用新 token 的 register 成功。
    Mock::given(method("POST"))
        .and(path("/api/v1/peers/register"))
        .and(header("authorization", "Bearer fresh"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(PeerRegisterResponse {
                vpn_ip: "10.8.0.9".into(),
                server_public_key: "spk".into(),
                server_endpoint: "ep:51820".into(),
                vpn_subnet: "10.8.0.0/24".into(),
                allowed_routes: vec!["10.8.0.0/24".into()],
                local_route_bypass: vec![],
                transport: None,
                network_settings: None,
                dns: None,
            })),
        )
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    client.set_refresh_token("rtk");
    // 注入一个过期 access token：通过 refresh 拿到 "fresh" 会冲突，故手动构造场景——
    // 先 set_refresh，再人为放入 stale access：借助一次失败的 register 触发 refresh。
    // ApiClient 暴露不了 set_access，这里用 login mock 设 stale。
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "stale".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;
    client.login("alice", "pw").await.unwrap();
    assert_eq!(client.access_token(), Some("stale".to_string()));

    let req = PeerRegisterRequest {
        wg_public_key: "pk".into(),
        device_name: "dev".into(),
        os_info: None,
        client_version: None,
        capabilities: vec![],
    };
    let resp = client.register_peer(&req).await.unwrap();
    assert_eq!(resp.vpn_ip, "10.8.0.9");
    // 重试后 access token 应已刷新。
    assert_eq!(client.access_token(), Some("fresh".to_string()));
}

#[tokio::test]
async fn heartbeat_posts_endpoint() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/peers/heartbeat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_envelope(
            vpn_api_types::peer::PeerHeartbeatResponse {
                local_route_bypass: None,
                allowed_routes: vec!["10.8.0.0/24".into(), "172.31.100.0/24".into()],
            },
        )))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "atk".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    client.login("a", "b").await.unwrap();
    let req = vpn_api_types::peer::PeerHeartbeatRequest {
        endpoint: Some("1.2.3.4:1234".into()),
        wg_public_key: None,
        rtt_ms: None,
        loss_pct: None,
    };
    let resp = client.heartbeat(&req).await.unwrap();
    assert_eq!(resp.allowed_routes, vec!["10.8.0.0/24", "172.31.100.0/24"]);
}

#[tokio::test]
async fn heartbeat_unauthorized_refreshes_and_retries() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "stale".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/peers/heartbeat"))
        .and(header("authorization", "Bearer stale"))
        .and(body_json(serde_json::json!({})))
        .respond_with(ResponseTemplate::new(401).set_body_json(err_envelope(1002, "token 过期")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/refresh"))
        .and(body_json(serde_json::json!({ "refresh_token": "rtk" })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(RefreshResponse {
                access_token: "fresh".into(),
                access_expires_in: 900,
            })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/peers/heartbeat"))
        .and(header("authorization", "Bearer fresh"))
        .and(body_json(serde_json::json!({})))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_envelope(
            vpn_api_types::peer::PeerHeartbeatResponse {
                local_route_bypass: None,
                allowed_routes: vec!["10.8.0.0/24".into()],
            },
        )))
        .expect(1)
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    client.login("alice", "pw").await.unwrap();
    let response = client
        .heartbeat(&vpn_api_types::peer::PeerHeartbeatRequest {
            endpoint: None,
            wg_public_key: None,
            rtt_ms: None,
            loss_pct: None,
        })
        .await
        .unwrap();

    assert_eq!(response.allowed_routes, vec!["10.8.0.0/24"]);
    assert_eq!(client.access_token().as_deref(), Some("fresh"));
}

#[tokio::test]
async fn near_expiry_requests_share_one_proactive_refresh() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "near-expiry".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 30,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/auth/refresh"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_millis(40))
                .set_body_json(ok_envelope(RefreshResponse {
                    access_token: "fresh".into(),
                    access_expires_in: 900,
                })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/peers/heartbeat"))
        .and(header("authorization", "Bearer near-expiry"))
        .respond_with(ResponseTemplate::new(401))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/peers/heartbeat"))
        .and(header("authorization", "Bearer fresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_envelope(())))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/peers/me/config"))
        .and(header("authorization", "Bearer fresh"))
        .respond_with(ResponseTemplate::new(200).set_body_string("config"))
        .expect(1)
        .mount(&server)
        .await;
    let client = ApiClient::new(server.uri()).unwrap();
    client.login("alice", "pw").await.unwrap();
    let req = vpn_api_types::peer::PeerHeartbeatRequest {
        endpoint: None,
        wg_public_key: None,
        rtt_ms: None,
        loss_pct: None,
    };
    let (a, b, c) = tokio::join!(
        client.heartbeat(&req),
        client.heartbeat(&req),
        client.download_config()
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(c.unwrap(), "config");
}

#[tokio::test]
async fn proactive_refresh_failure_does_not_send_stale_heartbeat() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "near-expiry".into(),
                refresh_token: "revoked".into(),
                access_expires_in: 30,
                must_change_password: false,
            })),
        )
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/auth/refresh"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(err_envelope(1002, "Token 过期或无效")),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/v1/peers/heartbeat"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let client = ApiClient::new(server.uri()).unwrap();
    client.login("alice", "pw").await.unwrap();
    let req = vpn_api_types::peer::PeerHeartbeatRequest {
        endpoint: None,
        wg_public_key: None,
        rtt_ms: None,
        loss_pct: None,
    };
    assert!(client.heartbeat(&req).await.unwrap_err().is_token_expired());
}

#[tokio::test]
async fn http_identity_is_sent_but_cross_origin_redirects_never_receive_credentials() {
    let source = MockServer::start().await;
    let other = MockServer::start().await;
    let key = "a".repeat(64);
    Mock::given(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "private-access".into(),
                refresh_token: "private-refresh".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(&source)
        .await;
    Mock::given(path("/api/v1/peers/heartbeat"))
        .and(header("x-vpn-device-key", key.as_str()))
        .and(header("authorization", "Bearer private-access"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("Location", format!("{}/capture", other.uri())),
        )
        .expect(1)
        .mount(&source)
        .await;
    let client = ApiClient::new(source.uri())
        .unwrap()
        .with_device_key(&key)
        .unwrap();
    client.login("alice", "pw").await.unwrap();
    assert!(client
        .heartbeat(&vpn_api_types::peer::PeerHeartbeatRequest {
            endpoint: None,
            wg_public_key: None,
            rtt_ms: None,
            loss_pct: None
        })
        .await
        .is_err());
    assert!(other.received_requests().await.unwrap().is_empty());
    source.reset().await;
    Mock::given(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("Location", format!("{}/capture", other.uri())),
        )
        .mount(&source)
        .await;
    assert!(client.login("alice", "private-password").await.is_err());
    assert!(other.received_requests().await.unwrap().is_empty());
}

async fn logged_in_client(server: &MockServer) -> ApiClient {
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
                access_token: "atk".into(),
                refresh_token: "rtk".into(),
                access_expires_in: 900,
                must_change_password: false,
            })),
        )
        .mount(server)
        .await;
    let client = ApiClient::new(server.uri()).unwrap();
    client.login("alice", "pw").await.unwrap();
    client
}

#[tokio::test]
async fn my_groups_returns_expiry_per_group() {
    let server = MockServer::start().await;
    let groups = vec![
        MyAccessGroupDto {
            group_id: "g1".into(),
            group_name: "研发".into(),
            expires_at: Some(1_800_000_000_000),
        },
        MyAccessGroupDto {
            group_id: "g2".into(),
            group_name: "运维".into(),
            expires_at: None,
        },
    ];
    Mock::given(method("GET"))
        .and(path("/api/v1/auth/me/groups"))
        .and(header("authorization", "Bearer atk"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_envelope(groups.clone())))
        .mount(&server)
        .await;
    let client = logged_in_client(&server).await;
    assert_eq!(client.my_groups().await.unwrap(), Some(groups));
}

#[tokio::test]
async fn my_groups_is_none_on_servers_without_the_endpoint() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/auth/me/groups"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw("<!doctype html><html></html>", "text/html; charset=utf-8"),
        )
        .mount(&server)
        .await;
    let client = logged_in_client(&server).await;
    assert_eq!(client.my_groups().await.unwrap(), None);
}

fn http_date(offset_secs: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(offset_secs))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

#[tokio::test]
async fn control_plane_responses_track_the_server_clock_offset() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Date", http_date(180).as_str())
                .set_body_json(ok_envelope(LoginResponse {
                    access_token: "atk".into(),
                    refresh_token: "rtk".into(),
                    access_expires_in: 900,
                    must_change_password: false,
                })),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/peers/heartbeat"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Date", http_date(0).as_str())
                .set_body_json(serde_json::json!({
                    "code": 0, "message": "ok", "data": null, "request_id": "req", "timestamp": 1
                })),
        )
        .mount(&server)
        .await;

    let client = ApiClient::new(server.uri()).unwrap();
    let clock = client.server_clock();
    assert_eq!(clock.get_ms(), 0);

    client.login("alice", "pw").await.unwrap();
    let offset = clock.get_ms();
    assert!((178_000..=182_000).contains(&offset), "{offset}");

    // 本机时钟恢复正常（服务端 Date 与本机一致）后取消校正。
    client
        .heartbeat(&vpn_api_types::peer::PeerHeartbeatRequest {
            endpoint: None,
            wg_public_key: None,
            rtt_ms: None,
            loss_pct: None,
        })
        .await
        .unwrap();
    assert_eq!(clock.get_ms(), 0);
}

// ---- 控制器主备：多控制地址故障切换 ----

fn login_ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(ok_envelope(LoginResponse {
        access_token: "atk".into(),
        refresh_token: "rtk".into(),
        access_expires_in: 900,
        must_change_password: false,
    }))
}

async fn mount_login(server: &MockServer, response: ResponseTemplate) {
    server.reset().await;
    Mock::given(path("/api/v1/auth/login"))
        .respond_with(response)
        .mount(server)
        .await;
}

#[derive(Default)]
struct MemoryControlStore(std::sync::Mutex<Vec<(String, Vec<String>)>>);

impl ControlUrlStore for MemoryControlStore {
    fn load(&self, server: &str) -> Vec<String> {
        let saved = self.0.lock().unwrap();
        saved
            .iter()
            .rev()
            .find(|(s, _)| s == server)
            .map(|(_, urls)| urls.clone())
            .unwrap_or_default()
    }
    fn save(&self, server: &str, urls: &[String]) {
        self.0.lock().unwrap().push((server.into(), urls.to_vec()));
    }
}

#[tokio::test]
async fn unreachable_primary_fails_over_to_standby() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let primary = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let standby = MockServer::start().await;
    mount_login(&standby, login_ok()).await;

    let client = ApiClient::new(&primary)
        .unwrap()
        .with_control_origins(&[standby.uri()]);
    client.login("alice", "pw").await.unwrap();
    assert_eq!(client.active_origin(), standby.uri());
    // 记住可用地址：之后的请求直接发往备机。
    client.login("alice", "pw").await.unwrap();
    assert_eq!(standby.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn gateway_error_fails_over_but_business_error_does_not() {
    let primary = MockServer::start().await;
    let standby = MockServer::start().await;
    mount_login(&primary, ResponseTemplate::new(502)).await;
    mount_login(&standby, login_ok()).await;
    let client = ApiClient::new(primary.uri())
        .unwrap()
        .with_control_origins(&[standby.uri()]);
    client.login("alice", "pw").await.unwrap();
    assert_eq!(client.active_origin(), standby.uri());

    // 业务错误（密码错误）直接返回，不再换地址。
    mount_login(
        &standby,
        ResponseTemplate::new(401).set_body_json(err_envelope(1001, "用户名或密码错误")),
    )
    .await;
    mount_login(&primary, login_ok()).await;
    assert!(client.login("alice", "bad").await.is_err());
    assert!(primary.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn advertised_standby_is_learned_persisted_and_used() {
    let primary = MockServer::start().await;
    let standby = MockServer::start().await;
    mount_login(
        &primary,
        login_ok().insert_header(
            vpn_cli::api::CONTROL_URLS_HEADER,
            format!("{}, {}", primary.uri(), standby.uri()),
        ),
    )
    .await;
    mount_login(&standby, login_ok()).await;
    let store = std::sync::Arc::new(MemoryControlStore::default());
    let client = ApiClient::new(primary.uri())
        .unwrap()
        .with_control_store(store.clone());
    client.login("alice", "pw").await.unwrap();
    assert_eq!(client.control_origins(), vec![primary.uri(), standby.uri()]);
    assert_eq!(store.load(&primary.uri()), vec![standby.uri()]);

    // 主控制器下线后，新进程从存储中恢复备用地址并切换过去。
    mount_login(&primary, ResponseTemplate::new(503)).await;
    let restarted = ApiClient::new(primary.uri())
        .unwrap()
        .with_control_store(store.clone());
    restarted.login("alice", "pw").await.unwrap();
    assert_eq!(restarted.active_origin(), standby.uri());
}

#[tokio::test]
async fn stale_controller_epoch_is_skipped() {
    let a = MockServer::start().await;
    let stale = MockServer::start().await;
    let promoted = MockServer::start().await;
    let epoch = vpn_cli::api::CONTROLLER_EPOCH_HEADER;
    mount_login(&a, login_ok().insert_header(epoch, "2")).await;
    mount_login(&stale, login_ok().insert_header(epoch, "1")).await;
    mount_login(&promoted, login_ok().insert_header(epoch, "3")).await;
    let client = ApiClient::new(a.uri())
        .unwrap()
        .with_control_origins(&[stale.uri(), promoted.uri()]);
    client.login("alice", "pw").await.unwrap();
    assert_eq!(client.active_origin(), a.uri());

    mount_login(&a, ResponseTemplate::new(504)).await;
    client.login("alice", "pw").await.unwrap();
    assert_eq!(client.active_origin(), promoted.uri());
    assert_eq!(stale.received_requests().await.unwrap().len(), 1);
}

#[test]
fn https_server_never_learns_plain_http_origins() {
    let client = ApiClient::new("https://a.example")
        .unwrap()
        .with_control_origins(&[
            "http://b.example".into(),
            "https://c.example/".into(),
            "https://d.example/path".into(),
        ]);
    assert_eq!(
        client.control_origins(),
        vec![
            "https://a.example".to_string(),
            "https://c.example".to_string()
        ]
    );
}
