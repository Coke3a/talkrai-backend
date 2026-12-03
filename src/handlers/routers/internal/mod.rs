use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;

use crate::handlers::app::AppState;
use crate::handlers::auth::InternalAuth;
use crate::handlers::routers::error_response::ApiError;
use crate::infra::clock::bangkok_today;

pub fn router() -> Router<AppState> {
    Router::new().route("/jobs/daily-reengagement", post(daily_reengagement_handler))
}

#[derive(Serialize)]
struct DailyReengagementResponse {
    enqueued: usize,
    capped: bool,
    quota_skipped: bool,
}

/// Daily trigger for the external scheduler. Enqueues one reminder job per eligible story, capped
/// by the remaining LINE push quota; the sender's per-day reservation keeps repeat calls safe.
async fn daily_reengagement_handler(
    State(state): State<AppState>,
    _auth: InternalAuth,
) -> Result<Json<DailyReengagementResponse>, ApiError> {
    let today = bangkok_today();
    let result = state.enqueue_reengagement_usecase.execute(today).await?;
    Ok(Json(DailyReengagementResponse {
        enqueued: result.enqueued,
        capped: result.capped,
        quota_skipped: result.quota_skipped,
    }))
}
