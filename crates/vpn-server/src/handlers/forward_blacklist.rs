//! 转发目标 IP 黑名单 API handler（全部需 admin 权限）。
//!
//! - GET    /api/v1/admin/forward-blacklist        列出规则及放行用户
//! - POST   /api/v1/admin/forward-blacklist        新增规则
//! - PATCH  /api/v1/admin/forward-blacklist/:id    更新规则（CIDR / 说明 / 启停 / 放行用户）
//! - DELETE /api/v1/admin/forward-blacklist/:id    删除规则

use axum::{
    extract::{Path, State},
    Json,
};
use vpn_api_types::{
    blacklist::{
        CreateForwardBlacklistRequest, ForwardBlacklistRuleDto, UpdateForwardBlacklistRequest,
    },
    ApiResponse,
};

use crate::{auth::RequireAdmin, error::ApiError, state::AppState};

fn success<T: serde::Serialize>(state: &AppState, data: T) -> Json<ApiResponse<T>> {
    Json(ApiResponse::success(
        data,
        "n/a".to_string(),
        state.clock.now_unix_ms(),
    ))
}

#[tracing::instrument(skip(state))]
pub async fn list_rules(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
) -> Result<Json<ApiResponse<Vec<ForwardBlacklistRuleDto>>>, ApiError> {
    let svc = state.forward_blacklist_service()?;
    Ok(success(&state, svc.list().await?))
}

#[tracing::instrument(skip(state, body))]
pub async fn create_rule(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Json(body): Json<CreateForwardBlacklistRequest>,
) -> Result<Json<ApiResponse<ForwardBlacklistRuleDto>>, ApiError> {
    let svc = state.forward_blacklist_service()?;
    let dto = svc
        .create(
            &body.cidr,
            body.description.as_deref(),
            body.enabled,
            body.allowed_user_ids.as_deref(),
        )
        .await?;
    state.refresh_network_acl().await?;
    Ok(success(&state, dto))
}

#[tracing::instrument(skip(state, body))]
pub async fn update_rule(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Path(id): Path<String>,
    Json(body): Json<UpdateForwardBlacklistRequest>,
) -> Result<Json<ApiResponse<ForwardBlacklistRuleDto>>, ApiError> {
    let svc = state.forward_blacklist_service()?;
    let dto = svc
        .update(
            &id,
            body.cidr.as_deref(),
            body.description.as_deref(),
            body.enabled,
            body.allowed_user_ids.as_deref(),
        )
        .await?;
    state.refresh_network_acl().await?;
    Ok(success(&state, dto))
}

#[tracing::instrument(skip(state))]
pub async fn delete_rule(
    State(state): State<AppState>,
    RequireAdmin(_): RequireAdmin,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<()>>, ApiError> {
    let svc = state.forward_blacklist_service()?;
    svc.delete(&id).await?;
    state.refresh_network_acl().await?;
    Ok(success(&state, ()))
}
