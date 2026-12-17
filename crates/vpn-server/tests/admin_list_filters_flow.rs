//! 管理后台列表筛选端到端测试：GET /admin/users、/admin/peers、/admin/audit-logs 的新增查询参数。
//!
//! 数据直接写入内存 SQLite，经 HTTP 路由 + RequireAdmin + service + repository 完整链路验证
//! 过滤、排序、分页上限与 LIKE 通配符转义。

use std::str::FromStr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ipnet::Ipv4Net;
use serde_json::{json, Value};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;
use tower::ServiceExt;

use vpn_server::{
    build_router,
    ratelimit::LoginAttempts,
    repositories::{
        SqliteAuditLogRepository, SqlitePeerRepository, SqliteSessionRepository,
        SqliteSystemConfigRepository, SqliteUserRepository,
    },
    services::{
        build_peer_service, Argon2Hasher, AuditService, AuthService, JwtTokenIssuer, UserService,
    },
    AppState,
};

const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 86_400_000;

async fn build_test_app() -> (axum::Router, SqlitePool, tempfile::TempDir) {
    let url = format!(
        "sqlite:file:admin_list_filters_{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let opts = SqliteConnectOptions::from_str(&url).unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

    let user_repo = SqliteUserRepository::new(pool.clone());
    let session_repo = SqliteSessionRepository::new(pool.clone());
    let hasher: Arc<dyn vpn_core::service::PasswordHasher> = Arc::new(Argon2Hasher::new());
    let tmp = tempfile::tempdir().unwrap();
    let issuer = JwtTokenIssuer::load_or_generate(tmp.path()).unwrap();
    let auth_service = Arc::new(AuthService {
        user_repo: user_repo.clone(),
        session_repo: session_repo.clone(),
        hasher: hasher.clone(),
        issuer,
        login_attempts: LoginAttempts::new(),
    });
    let user_service = Arc::new(UserService::new(user_repo, session_repo, hasher));
    let config_repo = SqliteSystemConfigRepository::new(pool.clone());
    let subnet: Ipv4Net = "10.8.0.0/24".parse().unwrap();
    let peer_service = Arc::new(
        build_peer_service(
            SqlitePeerRepository::new(pool.clone()),
            &config_repo,
            subnet,
            "vpn.example.com:51820".to_string(),
        )
        .await
        .unwrap(),
    );
    let audit_service = Arc::new(AuditService::new(SqliteAuditLogRepository::new(
        pool.clone(),
    )));
    let state = AppState::new()
        .with_auth_service(auth_service)
        .with_user_service(user_service)
        .with_peer_service(peer_service)
        .with_audit_service(audit_service);
    (build_router(state), pool, tmp)
}

async fn get(app: &axum::Router, uri: &str, bearer: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {bearer}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn setup() -> (axum::Router, SqlitePool, tempfile::TempDir, String) {
    let (app, pool, tmp) = build_test_app().await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/first-time-setup")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "username": "admin", "email": "admin@example.com", "password": "secret123" })
                .to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let access = body["data"]["access_token"].as_str().unwrap().to_string();
    seed(&pool).await;
    (app, pool, tmp, access)
}

async fn exec(pool: &SqlitePool, sql: &str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

/// 种子数据：
/// - alice：普通用户，active，属 dev 组，有未到期授权，飞书已绑定，1 台在线 Windows 终端（站点网关）
/// - bob：普通用户，disabled，未分组，仅有已到期授权，从未登录，1 台离线 macOS 终端
/// - carol_100%：普通用户，active，属 ops 组，无授权，邮箱含 `_`，无终端
async fn seed(pool: &SqlitePool) {
    exec(pool, &format!(
        "INSERT INTO users (id, username, email, password_hash, role, status, must_change_password, last_login_at, created_at, updated_at, access_mode) VALUES
         ('u-alice', 'alice', 'alice@corp.com', 'h', 'user', 'active', 0, {login}, {c1}, 0, 'approval_required'),
         ('u-bob', 'bob', 'bob@corp.com', 'h', 'user', 'disabled', 0, NULL, {c2}, 0, 'legacy'),
         ('u-carol', 'carol_100%', 'carol_x@corp.com', 'h', 'user', 'active', 0, {login_old}, {c3}, 0, 'legacy')",
        login = NOW - DAY,
        login_old = NOW - 30 * DAY,
        c1 = NOW - 10 * DAY,
        c2 = NOW - 5 * DAY,
        c3 = NOW - DAY,
    ))
    .await;
    exec(
        pool,
        "INSERT INTO user_groups (id, name, routes, created_at, updated_at) VALUES
         ('g-dev', 'dev', '', 0, 0), ('g-ops', 'ops', '', 0, 0)",
    )
    .await;
    exec(
        pool,
        "INSERT INTO user_group_members (user_id, group_id) VALUES ('u-alice', 'g-dev'), ('u-carol', 'g-ops')",
    )
    .await;
    let future = chrono::Utc::now().timestamp_millis() + DAY;
    exec(pool, &format!(
        "INSERT INTO access_grants (id, approval_instance_code, user_id, group_id, expires_at, reason, created_at, updated_at) VALUES
         ('ag1', 'inst-1', 'u-alice', 'g-dev', {future}, '', 0, 0),
         ('ag2', 'inst-2', 'u-bob', 'g-dev', 1000, '', 0, 0)"
    ))
    .await;
    exec(
        pool,
        "INSERT INTO external_identities (provider, subject, user_id, created_at) VALUES ('feishu', 'on_alice', 'u-alice', 0)",
    )
    .await;
    exec(pool, &format!(
        "INSERT INTO peers (id, user_id, device_name, wg_public_key, vpn_ip, endpoint, os_info, last_seen_at, status, created_at, updated_at, routed_subnets, client_version) VALUES
         ('p-a1', 'u-alice', 'alice-win', 'PKA1', '10.8.0.10', '203.0.113.7:51820', 'Windows 11', {seen_new}, 'online', {pc1}, 0, '192.168.1.0/24', '0.1.51'),
         ('p-b1', 'u-bob', 'bob-mac', 'PKB1', '10.8.0.11', NULL, 'macOS 15.1', {seen_old}, 'offline', {pc2}, 0, '', '0.1.49'),
         ('p-b2', 'u-bob', 'bob-old', 'PKB2', '10.8.0.12', NULL, 'Linux', NULL, 'deleted', {pc3}, 0, '', NULL)",
        seen_new = NOW,
        seen_old = NOW - 3 * DAY,
        pc1 = NOW - 9 * DAY,
        pc2 = NOW - 4 * DAY,
        pc3 = NOW - 2 * DAY,
    ))
    .await;
}

fn names(body: &Value, field: &str) -> Vec<String> {
    body["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {body}"))
        .iter()
        .map(|item| item[field].as_str().unwrap().to_string())
        .collect()
}

async fn user_names(app: &axum::Router, access: &str, query: &str) -> Vec<String> {
    let (status, body) = get(app, &format!("/api/v1/admin/users?{query}"), access).await;
    assert_eq!(status, StatusCode::OK, "{query}: {body}");
    let mut list = names(&body, "username");
    list.retain(|name| name != "admin");
    list
}

async fn peer_names(app: &axum::Router, access: &str, query: &str) -> Vec<String> {
    let (status, body) = get(app, &format!("/api/v1/admin/peers?{query}"), access).await;
    assert_eq!(status, StatusCode::OK, "{query}: {body}");
    names(&body, "device_name")
}

#[tokio::test]
async fn user_list_filters_combine() {
    let (app, _pool, _tmp, access) = setup().await;

    assert_eq!(
        user_names(&app, &access, "role=admin").await,
        Vec::<String>::new()
    );
    assert_eq!(user_names(&app, &access, "group_id=g-dev").await, ["alice"]);
    assert_eq!(user_names(&app, &access, "group_id=none").await, ["bob"]);
    assert_eq!(user_names(&app, &access, "grant=active").await, ["alice"]);
    assert_eq!(user_names(&app, &access, "grant=expired").await, ["bob"]);
    assert_eq!(
        user_names(&app, &access, "grant=none&role=user").await,
        ["carol_100%"]
    );
    assert_eq!(user_names(&app, &access, "feishu=bound").await, ["alice"]);
    assert_eq!(
        user_names(&app, &access, "presence=online").await,
        ["alice"]
    );
    assert_eq!(
        user_names(&app, &access, "access_mode=approval_required").await,
        ["alice"]
    );
    assert_eq!(
        user_names(&app, &access, "status=active&presence=offline&role=user").await,
        ["carol_100%"]
    );
    assert_eq!(
        user_names(&app, &access, "never_logged_in=true&role=user").await,
        ["bob"]
    );

    // 时间范围（含边界）。
    let range = format!("created_from={}&created_to={}", NOW - 6 * DAY, NOW - DAY);
    assert_eq!(
        user_names(
            &app,
            &access,
            &format!("{range}&order_by=username&order_dir=asc")
        )
        .await,
        ["bob", "carol_100%"]
    );
    let login = format!("last_login_from={}", NOW - 2 * DAY);
    assert_eq!(user_names(&app, &access, &login).await, ["alice"]);

    // 搜索里的 `%` / `_` 按字面匹配，不当通配符。
    assert_eq!(
        user_names(&app, &access, "search=100%25").await,
        ["carol_100%"]
    );
    assert_eq!(
        user_names(&app, &access, "search=l_x").await,
        ["carol_100%"]
    );
    assert_eq!(
        user_names(&app, &access, "search=%25").await,
        ["carol_100%"]
    );
    assert_eq!(user_names(&app, &access, "search=u-bob").await, ["bob"]);

    // 列表附带终端统计（不含已删除终端）。
    let (_, body) = get(&app, "/api/v1/admin/users?search=bob", &access).await;
    assert_eq!(body["data"]["items"][0]["device_count"], json!(1));
    assert_eq!(body["data"]["items"][0]["online_device_count"], json!(0));
    let (_, body) = get(&app, "/api/v1/admin/users?search=alice", &access).await;
    assert_eq!(body["data"]["items"][0]["online_device_count"], json!(1));
}

#[tokio::test]
async fn user_list_sort_and_page_size_limit() {
    let (app, _pool, _tmp, access) = setup().await;
    assert_eq!(
        user_names(&app, &access, "role=user&order_by=username&order_dir=desc").await,
        ["carol_100%", "bob", "alice"]
    );
    // 从未登录者在任何方向都排在最后。
    assert_eq!(
        user_names(
            &app,
            &access,
            "role=user&order_by=last_login_at&order_dir=asc"
        )
        .await,
        ["carol_100%", "alice", "bob"]
    );
    // 非法排序值回退默认（created_at desc），不会报错或被拼进 SQL。
    assert_eq!(
        user_names(
            &app,
            &access,
            "role=user&order_by=1;DROP%20TABLE%20users&order_dir=sideways"
        )
        .await,
        ["carol_100%", "bob", "alice"]
    );
    let (_, body) = get(&app, "/api/v1/admin/users?page_size=5000", &access).await;
    assert_eq!(body["data"]["page_size"], json!(100));
}

/// 最后在线时间 = 名下所有终端（含已软删除）last_seen_at 的最大值；从未在线为 null。
#[tokio::test]
async fn user_list_last_online_at() {
    let (app, pool, _tmp, access) = setup().await;
    // alice 再加一台较早心跳的离线终端，不应拉低其最后在线时间；
    // bob 加一台已删除但心跳比现有终端更新的终端，应计入（删除前确实在线过）。
    exec(&pool, &format!(
        "INSERT INTO peers (id, user_id, device_name, wg_public_key, vpn_ip, endpoint, os_info, last_seen_at, status, created_at, updated_at, routed_subnets, client_version) VALUES
         ('p-a2', 'u-alice', 'alice-old', 'PKA2', '10.8.0.20', NULL, 'Linux', {a2}, 'offline', 0, 0, '', NULL),
         ('p-b3', 'u-bob', 'bob-gone', 'PKB3', '10.8.0.21', NULL, 'Linux', {b3}, 'deleted', 0, 0, '', NULL)",
        a2 = NOW - 5 * DAY,
        b3 = NOW - 2 * DAY,
    ))
    .await;

    let (status, body) = get(
        &app,
        "/api/v1/admin/users?role=user&order_by=username&order_dir=asc",
        &access,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["data"]["items"].as_array().unwrap();
    let last_online: Vec<Value> = items.iter().map(|u| u["last_online_at"].clone()).collect();
    assert_eq!(last_online, [json!(NOW), json!(NOW - 2 * DAY), Value::Null]);
    // 旧字段保留，兼容旧客户端；已删除终端不计入终端数。
    assert_eq!(items[0]["last_login_at"], json!(NOW - DAY));
    assert_eq!(items[1]["device_count"], json!(1));

    // 排序：从未在线者在任何方向都排最后。
    assert_eq!(
        user_names(
            &app,
            &access,
            "role=user&order_by=last_online_at&order_dir=asc"
        )
        .await,
        ["bob", "alice", "carol_100%"]
    );
    assert_eq!(
        user_names(&app, &access, "role=user&order_by=last_online_at").await,
        ["alice", "bob", "carol_100%"]
    );

    // 筛选（含边界）。
    assert_eq!(
        user_names(&app, &access, "never_online=true&role=user").await,
        ["carol_100%"]
    );
    assert_eq!(
        user_names(&app, &access, &format!("last_online_from={}", NOW - DAY)).await,
        ["alice"]
    );
    assert_eq!(
        user_names(
            &app,
            &access,
            &format!(
                "last_online_from={}&last_online_to={}",
                NOW - 2 * DAY,
                NOW - DAY
            )
        )
        .await,
        ["bob"]
    );
}

#[tokio::test]
async fn peer_list_filters_combine() {
    let (app, _pool, _tmp, access) = setup().await;

    assert_eq!(
        peer_names(&app, &access, "user_id=u-bob&order_by=device_name").await,
        ["bob-mac", "bob-old"]
    );
    assert_eq!(
        peer_names(&app, &access, "group_id=g-dev").await,
        ["alice-win"]
    );
    assert_eq!(
        peer_names(&app, &access, "group_id=none&order_by=device_name").await,
        ["bob-mac", "bob-old"]
    );
    assert_eq!(
        peer_names(&app, &access, "site_gateway=yes").await,
        ["alice-win"]
    );
    assert_eq!(peer_names(&app, &access, "os=macos").await, ["bob-mac"]);
    assert_eq!(
        peer_names(&app, &access, "client_version=v0.1.5").await,
        ["alice-win"]
    );
    assert_eq!(
        peer_names(&app, &access, "search=203.0.113").await,
        ["alice-win"]
    );
    assert_eq!(
        peer_names(&app, &access, "search=10.8.0.11").await,
        ["bob-mac"]
    );
    assert_eq!(
        peer_names(&app, &access, "search=bob%40corp").await.len(),
        2
    );
    assert_eq!(
        peer_names(&app, &access, "search=_").await,
        Vec::<String>::new()
    );
    assert_eq!(
        peer_names(&app, &access, &format!("last_seen_from={}", NOW - DAY)).await,
        ["alice-win"]
    );
    assert_eq!(
        peer_names(
            &app,
            &access,
            &format!(
                "created_from={}&created_to={}",
                NOW - 5 * DAY,
                NOW - 2 * DAY
            )
        )
        .await
        .len(),
        2
    );
    assert_eq!(
        peer_names(&app, &access, "order_by=created_at&order_dir=asc").await,
        ["alice-win", "bob-mac", "bob-old"]
    );
    // 无集群租约时按网关筛选没有结果，而不是报错。
    assert_eq!(
        peer_names(&app, &access, "gateway_id=local").await,
        Vec::<String>::new()
    );

    let (_, body) = get(&app, "/api/v1/admin/peers?page_size=1000", &access).await;
    assert_eq!(body["data"]["page_size"], json!(100));
}

#[tokio::test]
async fn audit_log_ip_and_keyword_filters() {
    let (app, pool, _tmp, access) = setup().await;
    let now = chrono::Utc::now().timestamp_millis();
    exec(&pool, &format!(
        "INSERT INTO audit_logs (id, user_id, username, action, resource, ip_addr, user_agent, metadata, status_code, created_at) VALUES
         ('a1', 'u-alice', 'alice', 'user_update', 'users/u-bob', '198.51.100.20', NULL, NULL, 200, {now}),
         ('a2', 'u-bob', 'bob', 'login_failed', 'auth/login', '192.0.2.9', NULL, NULL, 401, {now})"
    ))
    .await;
    let (_, body) = get(&app, "/api/v1/admin/audit-logs?ip=198.51.100", &access).await;
    assert_eq!(names(&body, "id"), ["a1"]);
    let (_, body) = get(&app, "/api/v1/admin/audit-logs?keyword=u-bob", &access).await;
    let mut ids = names(&body, "id");
    ids.sort();
    assert_eq!(ids, ["a1", "a2"]);
    let (_, body) = get(&app, "/api/v1/admin/audit-logs?keyword=login_f", &access).await;
    assert_eq!(names(&body, "id"), ["a2"]);
}

async fn list_total(app: &axum::Router, access: &str, uri: &str) -> Value {
    let (status, body) = get(app, uri, access).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body["data"]["total"].clone()
}

/// 统计接口与列表对应筛选的 total 一致（顶部计数卡片由一次请求取代四次 page_size=1）。
#[tokio::test]
async fn admin_stats_match_list_totals() {
    let (app, _pool, _tmp, access) = setup().await;

    let (status, body) = get(&app, "/api/v1/admin/users/stats", &access).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stats = &body["data"];
    assert_eq!(
        *stats,
        json!({ "total": 4, "online": 1, "disabled": 1, "grant_expired": 1 })
    );
    for (field, query) in [
        ("total", ""),
        ("online", "presence=online"),
        ("disabled", "status=disabled"),
        ("grant_expired", "grant=expired"),
    ] {
        let uri = format!("/api/v1/admin/users?page_size=1&{query}");
        assert_eq!(
            stats[field],
            list_total(&app, &access, &uri).await,
            "{field}"
        );
    }

    let (status, body) = get(&app, "/api/v1/admin/peers/stats", &access).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stats = &body["data"];
    assert_eq!(
        *stats,
        json!({ "total": 3, "online": 1, "offline": 1, "site_gateway": 1 })
    );
    for (field, query) in [
        ("total", ""),
        ("online", "status=online"),
        ("offline", "status=offline"),
        ("site_gateway", "site_gateway=yes"),
    ] {
        let uri = format!("/api/v1/admin/peers?page_size=1&{query}");
        assert_eq!(
            stats[field],
            list_total(&app, &access, &uri).await,
            "{field}"
        );
    }

    // 未携带管理员令牌不可访问。
    for uri in ["/api/v1/admin/users/stats", "/api/v1/admin/peers/stats"] {
        let (status, _) = get(&app, uri, "invalid-token").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}
