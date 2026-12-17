//! Axum Router 工厂。

use axum::{
    middleware::from_fn_with_state,
    routing::{delete, get, patch, post},
    Router,
};
use tower::ServiceBuilder;
use tower_http::{
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    services::ServeDir,
    trace::TraceLayer,
};

use crate::{handlers, middleware, state::AppState};

const REQUEST_ID_HEADER: &str = "x-request-id";

/// 方法覆盖请求头：部分 CDN（如阿里云 CDN）会直接以 400 拒绝 PATCH，
/// 前端改用 `POST` + 该请求头，由服务端在路由前还原真实方法。
pub const METHOD_OVERRIDE_HEADER: &str = "x-http-method-override";

/// 带方法覆盖的完整 HTTP 服务（供 `axum::serve` 使用）。
pub type HttpService =
    tower::util::MapRequest<Router, fn(axum::extract::Request) -> axum::extract::Request>;

/// 在路由之外包一层方法覆盖。
///
/// `Router::layer` 中的中间件在路由（含方法匹配）之后才执行，改写方法必须包在 Router 外层。
pub fn with_method_override(router: Router) -> HttpService {
    tower::ServiceExt::map_request(router, apply_method_override as fn(_) -> _)
}

/// 仅当原始方法为 POST 且覆盖值为 PATCH/PUT/DELETE 时改写方法；请求头总会被移除。
/// 自定义请求头会触发跨域预检，普通表单无法携带，因此不扩大 CSRF 面。
pub fn apply_method_override(mut request: axum::extract::Request) -> axum::extract::Request {
    let Some(value) = request.headers_mut().remove(METHOD_OVERRIDE_HEADER) else {
        return request;
    };
    if request.method() != axum::http::Method::POST {
        return request;
    }
    let method = match value
        .to_str()
        .map(|v| v.trim().to_ascii_uppercase())
        .as_deref()
    {
        Ok("PATCH") => axum::http::Method::PATCH,
        Ok("PUT") => axum::http::Method::PUT,
        Ok("DELETE") => axum::http::Method::DELETE,
        _ => return request,
    };
    *request.method_mut() = method;
    request
}

/// 构造完整的 Axum Router（含中间件链）。
///
/// 中间件执行顺序（请求路径）：
/// 1. SetRequestIdLayer 注入 X-Request-Id（若客户端未带则生成 UUID v4）
/// 2. TraceLayer 记录结构化日志（请求/响应/耗时）
/// 3. handler 业务逻辑
/// 4. PropagateRequestIdLayer 把 request_id 复制到响应头
///
/// 认证路由（需要 JWT 的端点）会单独走 `middleware::require_auth`。
pub fn build_router(state: AppState) -> Router {
    let request_id_header = axum::http::HeaderName::from_static(REQUEST_ID_HEADER);

    let middleware = ServiceBuilder::new()
        .layer(SetRequestIdLayer::new(
            request_id_header.clone(),
            MakeRequestUuid,
        ))
        .layer(TraceLayer::new_for_http())
        .layer(PropagateRequestIdLayer::new(request_id_header));

    // 公开路由（无需认证）
    let public_routes = Router::new()
        .route("/health", get(handlers::health::health_handler))
        .route(
            crate::controller_ha::STATUS_PATH,
            get(handlers::controller::status),
        )
        .route(
            "/api/v1/cluster/agents/{id}/sync",
            post(handlers::cluster::sync),
        )
        .route("/api/v1/openapi.json", get(handlers::openapi::openapi_json))
        .route(
            "/api/v1/auth/setup-status",
            get(handlers::auth::setup_status),
        )
        .route(
            "/api/v1/auth/first-time-setup",
            post(handlers::auth::first_time_setup)
                .layer(from_fn_with_state(state.clone(), middleware::audit_layer)),
        )
        .route("/api/v1/auth/login", post(handlers::auth::login))
        .route(
            "/api/v1/auth/feishu/config",
            get(handlers::auth::feishu_config),
        )
        .route(
            "/api/v1/auth/feishu/start",
            post(handlers::auth::feishu_start),
        )
        .route(
            "/api/v1/auth/feishu/callback",
            get(handlers::auth::feishu_callback),
        )
        .route(
            "/api/v1/auth/feishu/poll",
            post(handlers::auth::feishu_poll),
        )
        .route(
            "/api/v1/integrations/feishu/approval-options/{source}",
            post(handlers::external_options::list_external_options),
        )
        .route(
            "/api/v1/integrations/feishu/contact-events",
            post(handlers::feishu_directory::webhook),
        )
        .route(
            "/api/v1/integrations/feishu/approval-events",
            post(handlers::feishu_approval::webhook),
        )
        .route("/api/v1/auth/refresh", post(handlers::auth::refresh));

    // 认证路由（需要 JWT）
    let authed_routes = if state.auth_service.is_some() {
        Router::new()
            .route("/api/v1/auth/logout", post(handlers::auth::logout))
            .route("/api/v1/admin/traffic", get(handlers::traffic::dashboard))
            .route(
                "/api/v1/cluster/candidates",
                post(handlers::cluster::candidates),
            )
            .route("/api/v1/cluster/connect", post(handlers::cluster::connect))
            .route("/api/v1/cluster/confirm", post(handlers::cluster::confirm))
            .route(
                "/api/v1/admin/cluster/gateways",
                get(handlers::cluster::gateways),
            )
            .route(
                "/api/v1/admin/cluster/default",
                axum::routing::put(handlers::cluster::set_default),
            )
            .route(
                "/api/v1/admin/cluster/election",
                get(handlers::cluster::election).put(handlers::cluster::update_election),
            )
            .route(
                "/api/v1/admin/cluster/election/manual",
                axum::routing::delete(handlers::cluster::resume_election),
            )
            .route(
                "/api/v1/admin/cluster/devices/{id}",
                get(handlers::cluster::device).put(handlers::cluster::update_device),
            )
            .route(
                "/api/v1/admin/client-updates",
                get(handlers::client_updates::status).put(handlers::client_updates::configure),
            )
            .route(
                "/api/v1/admin/client-updates/sync",
                post(handlers::client_updates::sync),
            )
            .route(
                "/api/v1/auth/change-password",
                post(handlers::auth::change_password),
            )
            .route("/api/v1/auth/me/groups", get(handlers::auth::my_groups))
            .route(
                "/api/v1/admin/system/info",
                get(handlers::system::system_info),
            )
            .route(
                "/api/v1/admin/system/restart",
                post(handlers::system::restart_server),
            )
            .route(
                "/api/v1/admin/system/routes",
                axum::routing::put(handlers::system::update_server_routes),
            )
            .route(
                "/api/v1/admin/network/settings",
                get(handlers::system::network_settings)
                    .put(handlers::system::update_network_settings),
            )
            .route(
                "/api/v1/admin/integrations/settings",
                get(handlers::system::integration_settings)
                    .put(handlers::system::update_integration_settings),
            )
            .route(
                "/api/v1/admin/integrations/feishu/approval-subscription",
                get(handlers::system::approval_subscription)
                    .post(handlers::system::subscribe_approval),
            )
            .route(
                "/api/v1/admin/notifications/email",
                get(handlers::system::email_notification_settings)
                    .put(handlers::system::update_email_notification_settings),
            )
            .route(
                "/api/v1/admin/notifications/email/test",
                post(handlers::system::test_email_notification),
            )
            .route(
                "/api/v1/admin/notifications/events",
                get(handlers::system::list_notification_events),
            )
            .route(
                "/api/v1/admin/backup",
                get(handlers::backup::download_backup),
            )
            .route(
                "/api/v1/admin/backup/restore",
                post(handlers::backup::restore_backup),
            )
            .route(
                "/api/v1/admin/integrations/feishu/users/lookup",
                post(handlers::feishu_directory::lookup),
            )
            .route(
                "/api/v1/admin/integrations/feishu/users/sync",
                post(handlers::feishu_directory::sync_all),
            )
            .route(
                "/api/v1/admin/users/{id}/feishu-binding",
                post(handlers::feishu_directory::bind),
            )
            .route(
                "/api/v1/admin/users/{id}/feishu-sync",
                post(handlers::feishu_directory::sync_user),
            )
            .route(
                "/api/v1/admin/users",
                post(handlers::users::create_user).get(handlers::users::list_users),
            )
            .route(
                "/api/v1/admin/users/stats",
                get(handlers::users::user_stats),
            )
            .route(
                "/api/v1/admin/users/{id}",
                patch(handlers::users::update_user).delete(handlers::users::delete_user),
            )
            .route(
                "/api/v1/admin/users/{id}/reset-password",
                post(handlers::users::reset_password),
            )
            .route(
                "/api/v1/admin/users/{id}/approval-grants/{group_id}",
                patch(handlers::users::update_grant_expiry),
            )
            .route(
                "/api/v1/admin/users/{id}/groups",
                axum::routing::put(handlers::users::set_user_groups),
            )
            .route(
                "/api/v1/admin/groups",
                get(handlers::groups::list_groups).post(handlers::groups::create_group),
            )
            .route(
                "/api/v1/admin/groups/{id}",
                patch(handlers::groups::update_group).delete(handlers::groups::delete_group),
            )
            .route(
                "/api/v1/admin/subnets",
                get(handlers::subnets::list_subnets).post(handlers::subnets::create_subnet),
            )
            .route(
                "/api/v1/admin/subnets/{id}",
                patch(handlers::subnets::update_subnet).delete(handlers::subnets::delete_subnet),
            )
            .route(
                "/api/v1/admin/forward-blacklist",
                get(handlers::forward_blacklist::list_rules)
                    .post(handlers::forward_blacklist::create_rule),
            )
            .route(
                "/api/v1/admin/forward-blacklist/{id}",
                patch(handlers::forward_blacklist::update_rule)
                    .delete(handlers::forward_blacklist::delete_rule),
            )
            .route("/api/v1/peers/register", post(handlers::peers::register))
            .route("/api/v1/peers/heartbeat", post(handlers::peers::heartbeat))
            .route("/api/v1/peers/me", delete(handlers::peers::delete_me))
            .route(
                "/api/v1/peers/me/config",
                get(handlers::peers::download_config),
            )
            .route(
                "/api/v1/admin/audit-logs",
                get(handlers::audit::list_audit_logs),
            )
            .route(
                "/api/v1/admin/api-keys",
                get(handlers::api_keys::list_api_keys).post(handlers::api_keys::create_api_key),
            )
            .route(
                "/api/v1/admin/api-keys/{id}",
                delete(handlers::api_keys::revoke_api_key),
            )
            .route(
                "/api/v1/admin/peers",
                get(handlers::peers::list_admin_peers),
            )
            .route(
                "/api/v1/admin/peers/stats",
                get(handlers::peers::admin_peer_stats),
            )
            .route(
                "/api/v1/admin/peers/{id}",
                delete(handlers::peers::force_remove_peer)
                    .patch(handlers::peers::update_peer_routes),
            )
            .route(
                "/api/v1/admin/peers/{id}/purge",
                delete(handlers::peers::purge_peer),
            )
            .route(
                "/api/v1/admin/peer-events",
                get(handlers::peers::list_peer_events),
            )
            .route(
                "/api/v1/admin/audit-health",
                get(handlers::audit::audit_health),
            )
            // 审计中间件（内层）：在 require_auth 之后运行，故 extensions 已含 CurrentUser。
            .layer(from_fn_with_state(state.clone(), middleware::audit_layer))
            .layer(from_fn_with_state(
                state.clone(),
                middleware::auth::require_auth,
            ))
    } else {
        // AuthService 未初始化（如健康检查测试场景）：不注册认证路由
        Router::new()
    };

    // 自动更新静态目录（VPN_DATA_DIR/updates），公开免鉴权：Tauri updater 拉 latest.json + 更新包。
    let updates_dir = format!(
        "{}/updates",
        std::env::var("VPN_DATA_DIR").unwrap_or_else(|_| "./data".to_string())
    );
    let _ = std::fs::create_dir_all(&updates_dir);
    let update_service = std::sync::Arc::new(
        crate::services::client_update_service::ClientUpdateService::new(std::path::PathBuf::from(
            std::env::var("VPN_DATA_DIR").unwrap_or_else(|_| "./data".into()),
        )),
    );
    if state.auth_service.is_some() {
        crate::services::client_update_service::ClientUpdateService::start(&update_service);
    }

    let controller = state.controller.clone();
    Router::new()
        .merge(public_routes)
        .merge(authed_routes)
        .route(
            "/updates/downloads.html",
            get(handlers::static_files::downloads_page),
        )
        .nest_service("/updates", ServeDir::new(&updates_dir))
        .layer(axum::Extension(update_service))
        .with_state(state)
        .fallback(handlers::static_files::static_handler)
        .layer(axum::middleware::map_response(
            move |mut response: axum::response::Response| {
                let controller = controller.clone();
                async move {
                    // Clients learn every control origin (and the epoch) from
                    // any response, so they can fail over to a promoted standby.
                    if let Some(controller) = controller {
                        controller.decorate(response.headers_mut());
                    }
                    response
                }
            },
        ))
        .layer(middleware)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    fn post_with_override(uri: &str, value: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder().method("POST").uri(uri);
        if let Some(value) = value {
            builder = builder.header(METHOD_OVERRIDE_HEADER, value);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[test]
    fn method_override_only_rewrites_post_to_allowed_methods() {
        let patched = apply_method_override(post_with_override("/x", Some(" patch ")));
        assert_eq!(patched.method(), axum::http::Method::PATCH);
        assert!(!patched.headers().contains_key(METHOD_OVERRIDE_HEADER));
        assert_eq!(
            apply_method_override(post_with_override("/x", Some("DELETE"))).method(),
            axum::http::Method::DELETE
        );
        let unknown = apply_method_override(post_with_override("/x", Some("CONNECT")));
        assert_eq!(unknown.method(), axum::http::Method::POST);
        assert!(!unknown.headers().contains_key(METHOD_OVERRIDE_HEADER));

        let get = Request::builder()
            .method("GET")
            .uri("/x")
            .header(METHOD_OVERRIDE_HEADER, "PATCH")
            .body(Body::empty())
            .unwrap();
        let get = apply_method_override(get);
        assert_eq!(get.method(), axum::http::Method::GET);
        assert!(!get.headers().contains_key(METHOD_OVERRIDE_HEADER));
    }

    #[tokio::test]
    async fn method_override_reaches_patch_route_before_routing() {
        // 路由只接受 PATCH：若覆盖发生在路由之后，POST 会得到 405。
        let router = || Router::new().route("/r", patch(|| async { "patched" }));
        let body = |response: axum::response::Response| async move {
            let bytes = axum::body::to_bytes(response.into_body(), 64)
                .await
                .unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        };

        let plain = with_method_override(router())
            .oneshot(post_with_override("/r", None))
            .await
            .unwrap();
        assert_eq!(plain.status(), 405);

        let overridden = with_method_override(router())
            .oneshot(post_with_override("/r", Some("PATCH")))
            .await
            .unwrap();
        assert_eq!(overridden.status(), 200);
        assert_eq!(body(overridden).await, "patched");
    }

    #[tokio::test]
    async fn health_endpoint_returns_200() {
        let app = build_router(AppState::new());
        let req = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
    }

    #[tokio::test]
    async fn openapi_endpoint_returns_200() {
        let app = build_router(AppState::new());
        let req = Request::builder()
            .uri("/api/v1/openapi.json")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
    }

    #[tokio::test]
    async fn controller_status_and_headers_only_with_standby_configured() {
        use crate::controller_ha::{ActiveRecord, Controller, HaConfig, EPOCH_HEADER, URLS_HEADER};
        let single = build_router(AppState::new())
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(!single.headers().contains_key(EPOCH_HEADER));
        let missing = build_router(AppState::new())
            .oneshot(
                Request::builder()
                    .uri(crate::controller_ha::STATUS_PATH)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);

        let mut state = AppState::new();
        state.controller = Some(std::sync::Arc::new(Controller::new(
            HaConfig {
                node_id: "c103".into(),
                peers: vec![],
                control_urls: vec!["https://a.example".into(), "https://b.example".into()],
            },
            ActiveRecord {
                node_id: "c103".into(),
                epoch: 4,
                since: 0,
            },
        )));
        let response = build_router(state)
            .oneshot(
                Request::builder()
                    .uri(crate::controller_ha::STATUS_PATH)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[EPOCH_HEADER], "4");
        assert_eq!(
            response.headers()[URLS_HEADER],
            "https://a.example,https://b.example"
        );
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let status: crate::controller_ha::Status = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            (status.node_id.as_str(), status.epoch, status.active),
            ("c103", 4, true)
        );
    }

    #[tokio::test]
    async fn request_id_header_propagated() {
        let app = build_router(AppState::new());
        let req = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(req).await.unwrap();
        assert!(response.headers().contains_key("x-request-id"));
    }
}
