//! Peer 数据平面 API handler（Epic 4，均需登录的普通用户 CurrentUser）。
//!
//! 端点：
//! - POST   /api/v1/peers/register   注册节点（Story 4.5）
//! - POST   /api/v1/peers/heartbeat  心跳上报（Story 4.6）
//! - DELETE /api/v1/peers/me         注销当前节点（Story 4.7）
//! - GET    /api/v1/peers/me/config  下载客户端配置文件（Story 4.7）

use crate::services::client_update_service::ClientUpdateService;
use axum::Extension;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::sync::Arc;
use vpn_api_types::{
    peer::{
        AdminPeerQuery, AdminPeerView, PeerEventQuery, PeerEventView, PeerHeartbeatRequest,
        PeerHeartbeatResponse, PeerRegisterRequest, PeerRegisterResponse, UpdatePeerRoutesRequest,
        UpdatePeerRoutesResponse,
    },
    ApiResponse, Page,
};

use crate::{
    auth::{CurrentUser, RequireAdmin},
    error::ApiError,
    services::domain_event_service,
    state::AppState,
};

fn success<T: serde::Serialize>(state: &AppState, data: T) -> Json<ApiResponse<T>> {
    Json(ApiResponse::success(
        data,
        "n/a".to_string(),
        state.clock.now_unix_ms(),
    ))
}

/// Story 4.5：POST /api/v1/peers/register
#[tracing::instrument(skip(state, body, current, updates, headers))]
pub async fn register(
    State(state): State<AppState>,
    current: CurrentUser,
    Extension(updates): Extension<Arc<ClientUpdateService>>,
    headers: HeaderMap,
    Json(body): Json<PeerRegisterRequest>,
) -> Result<Json<ApiResponse<PeerRegisterResponse>>, ApiError> {
    updates
        .enforce_client_version(body.client_version.as_deref())
        .await
        .map_err(vpn_core::AppError::NoAccessReason)?;
    let svc = state.peer_service()?;
    let resp = if let Some(cluster) = &state.cluster {
        cluster
            .register(
                &current.user_id,
                &body,
                super::cluster::device_key(&headers),
            )
            .await?
    } else {
        svc.register(&current.user_id, &body).await?
    };
    state.refresh_network_acl().await?;
    Ok(success(&state, resp))
}

/// Story 4.6：POST /api/v1/peers/heartbeat
#[tracing::instrument(skip(state, body, current, updates, headers))]
pub async fn heartbeat(
    State(state): State<AppState>,
    current: CurrentUser,
    Extension(updates): Extension<Arc<ClientUpdateService>>,
    headers: HeaderMap,
    Json(body): Json<PeerHeartbeatRequest>,
) -> Result<Json<ApiResponse<PeerHeartbeatResponse>>, ApiError> {
    let svc = state.peer_service()?;
    // Existing online sessions are grandfathered; an offline peer must pass the
    // version gate before a heartbeat can bring it back online.
    let peer = if let Some(key) = body.wg_public_key.as_deref() {
        svc.peer_repo
            .find_active_by_user_and_pubkey(&current.user_id, key)
            .await?
    } else {
        svc.peer_repo.find_active_by_user(&current.user_id).await?
    };
    if let Some(peer) = peer {
        if peer.status != "online" && peer.status != "force_removed" {
            updates
                .enforce_client_version(peer.client_version.as_deref())
                .await
                .map_err(vpn_core::AppError::NoAccessReason)?;
        }
        if let Some(cluster) = &state.cluster {
            cluster
                .heartbeat(&peer, super::cluster::device_key(&headers))
                .await?;
        }
    }
    // Story 5.5：若该 peer 已被 admin 强制下线，心跳被拒（TokenExpired → 401，提示重新登录）。
    // 多终端模式：请求带 wg_public_key 时精确定位该终端打卡（含 RTT/丢包等健康指标）。
    let heartbeat = svc
        .heartbeat_checked_with_notice(&current.user_id, &body, state.clock.now_unix_ms())
        .await?;
    if let Some(gateway) = heartbeat.recovered_gateway {
        if let Some(events) = state.domain_event_service.clone() {
            events
                .publish_best_effort(
                    domain_event_service::EVENT_GATEWAY_RECOVERED,
                    "peer",
                    &gateway.peer_id,
                    &gateway,
                )
                .await;
        }
        if let Some(notifications) = state.notification_service.clone() {
            tokio::spawn(async move {
                if let Err(e) = notifications.notify_gateway_recovered(&[gateway]).await {
                    tracing::error!(error = ?e, "站点网关恢复邮件通知发送失败");
                }
            });
        }
    }
    Ok(success(
        &state,
        PeerHeartbeatResponse {
            allowed_routes: heartbeat.allowed_routes,
            local_route_bypass: Some(heartbeat.local_route_bypass),
        },
    ))
}

/// Story 4.7：DELETE /api/v1/peers/me
#[tracing::instrument(skip(state, current))]
pub async fn delete_me(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Json<ApiResponse<()>>, ApiError> {
    let svc = state.peer_service()?;
    svc.delete_me(&current.user_id).await?;
    state.refresh_network_acl().await?;
    Ok(success(&state, ()))
}

/// Story 4.7：GET /api/v1/peers/me/config（文件下载，非 ApiResponse 信封）。
#[tracing::instrument(skip(state, current, updates))]
pub async fn download_config(
    State(state): State<AppState>,
    current: CurrentUser,
    Extension(updates): Extension<Arc<ClientUpdateService>>,
) -> Result<Response, ApiError> {
    let svc = state.peer_service()?;
    if let Some(peer) = svc.peer_repo.find_active_by_user(&current.user_id).await? {
        updates
            .enforce_client_version(peer.client_version.as_deref())
            .await
            .map_err(vpn_core::AppError::NoAccessReason)?;
    }
    let dl = svc.render_config(&current.user_id).await?;
    let response = (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", dl.filename),
            ),
        ],
        dl.content,
    )
        .into_response();
    Ok(response)
}

/// Story 5.5：GET /api/v1/admin/peers（需 admin）
#[tracing::instrument(skip(state))]
pub async fn list_admin_peers(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Query(query): Query<AdminPeerQuery>,
) -> Result<Json<ApiResponse<Page<AdminPeerView>>>, ApiError> {
    let svc = state.peer_service()?;
    // 按当前网关筛选需要集群运行时判定（用户状态、飞书封禁、网关授权与切换确认），
    // 与列表「当前网关」列使用同一套规则；未启用集群时没有任何节点连接远程网关。
    let gateway_peers = match query.gateway_id.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => Some(match &state.cluster {
            Some(cluster) => cluster.peer_ids_on_gateway(id).await?,
            None => Vec::new(),
        }),
        _ => None,
    };
    let mut page = svc
        .list_admin_peers_in(&query, gateway_peers.as_deref())
        .await?;
    if let Some(cluster) = &state.cluster {
        cluster.fill_gateway_status(&mut page.items).await?;
    }
    Ok(success(&state, page))
}

/// GET /api/v1/admin/peers/stats：节点页顶部计数卡片，一次返回全部计数。
#[tracing::instrument(skip(state))]
pub async fn admin_peer_stats(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
) -> Result<Json<ApiResponse<vpn_api_types::peer::AdminPeerStats>>, ApiError> {
    let stats = state.peer_service()?.admin_peer_stats().await?;
    Ok(success(&state, stats))
}

/// PATCH /api/v1/admin/peers/:id（需 admin，编辑路由网段 / 异地组网）
#[tracing::instrument(skip(state, body))]
pub async fn update_peer_routes(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Path(id): Path<String>,
    Json(body): Json<UpdatePeerRoutesRequest>,
) -> Result<Json<ApiResponse<UpdatePeerRoutesResponse>>, ApiError> {
    let svc = state.peer_service()?;
    let warnings = svc.update_peer_routes(&id, &body.routed_subnets).await?;
    state.refresh_network_acl().await?;
    Ok(success(&state, UpdatePeerRoutesResponse { warnings }))
}

/// Story 5.5：DELETE /api/v1/admin/peers/:id（需 admin，强制下线）
#[tracing::instrument(skip(state))]
pub async fn force_remove_peer(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<()>>, ApiError> {
    let svc = state.peer_service()?;
    svc.force_remove(&id).await?;
    state.refresh_network_acl().await?;
    Ok(success(&state, ()))
}

/// GET /api/v1/admin/peer-events（需 admin，节点变更记录：OS / IP / Endpoint 变化）
#[tracing::instrument(skip(state))]
pub async fn list_peer_events(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Query(query): Query<PeerEventQuery>,
) -> Result<Json<ApiResponse<Vec<PeerEventView>>>, ApiError> {
    let svc = state.peer_service()?;
    let events = svc.list_events(&query).await?;
    Ok(success(&state, events))
}

/// DELETE /api/v1/admin/peers/:id/purge（需 admin，彻底删除节点 + 回收 VPN IP）
#[tracing::instrument(skip(state))]
pub async fn purge_peer(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<()>>, ApiError> {
    let svc = state.peer_service()?;
    svc.purge(&id).await?;
    state.refresh_network_acl().await?;
    Ok(success(&state, ()))
}

#[cfg(test)]
mod version_policy_tests {
    use super::*;
    #[tokio::test]
    async fn obsolete_registration_is_rejected_before_peer_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Arc::new(ClientUpdateService::new(dir.path().to_owned()));
        policy
            .configure(false, "https://vpn.example", None, None, Some("0.1.32"))
            .await
            .unwrap();
        let result = register(
            State(AppState::new()),
            CurrentUser {
                user_id: "test-user".into(),
                role: "user".into(),
            },
            Extension(policy),
            HeaderMap::new(),
            Json(PeerRegisterRequest {
                device_name: "old-client".into(),
                wg_public_key: "invalid-key".into(),
                os_info: None,
                client_version: Some("0.1.31".into()),
                capabilities: vec![],
            }),
        )
        .await;
        let response = match result {
            Err(error) => error.into_response(),
            Ok(_) => panic!("old client accepted"),
        };
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let message = String::from_utf8_lossy(&bytes);
        assert!(message.contains("0.1.32") && message.contains("升级"));
    }
}
