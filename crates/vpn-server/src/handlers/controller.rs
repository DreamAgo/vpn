//! Active/standby controller status, probed by peer controllers and operators.

use axum::{extract::State, Json};
use vpn_core::AppError;

use crate::{controller_ha::Status, error::ApiError, state::AppState};

pub async fn status(State(state): State<AppState>) -> Result<Json<Status>, ApiError> {
    state
        .controller
        .as_ref()
        .map(|controller| Json(controller.status()))
        .ok_or_else(|| AppError::ResourceNotFound("控制器主备".into()).into())
}
