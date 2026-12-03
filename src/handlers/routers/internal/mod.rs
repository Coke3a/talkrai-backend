use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::services::reengagement::NudgeStage;
use crate::domain::value_objects::ids::SessionId;
use crate::handlers::app::AppState;
use crate::handlers::auth::InternalAuth;
use crate::handlers::routers::error_response::ApiError;
use crate::infra::clock::bangkok_today;
use crate::usecases::UsecaseError;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/jobs/daily-reengagement", post(daily_reengagement_handler))
        .route("/reengagement/preview", post(preview_reengagement_handler))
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

#[derive(Deserialize)]
struct PreviewRequest {
    session_id: Uuid,
    stage: i64,
    to_line_user_id: String,
}

#[derive(Serialize)]
struct PreviewResponse {
    content: String,
    used_fallback: bool,
}

fn parse_stage(days: i64) -> Option<NudgeStage> {
    NudgeStage::from_days_since(days)
}

/// Owner-only dry run: composes the nudge for a story and pushes it to the given LINE user without
/// recording a send or a gift. The content is returned to the caller but never logged.
async fn preview_reengagement_handler(
    State(state): State<AppState>,
    _auth: InternalAuth,
    Json(body): Json<PreviewRequest>,
) -> Result<Json<PreviewResponse>, ApiError> {
    let stage = parse_stage(body.stage)
        .ok_or_else(|| UsecaseError::Validation("stage must be 1, 3 or 7".to_string()))?;
    let session_id = SessionId::from_uuid(body.session_id);
    let composed = state
        .reengagement_send_usecase
        .preview(&session_id, stage, &body.to_line_user_id)
        .await?;
    Ok(Json(PreviewResponse {
        content: composed.content,
        used_fallback: composed.used_fallback,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_rejects_stage_2() {
        assert!(parse_stage(2).is_none());
        assert!(parse_stage(0).is_none());
        assert!(parse_stage(8).is_none());
    }

    #[test]
    fn preview_accepts_stages_1_3_7() {
        assert_eq!(parse_stage(1), Some(NudgeStage::OneDay));
        assert_eq!(parse_stage(3), Some(NudgeStage::ThreeDays));
        assert_eq!(parse_stage(7), Some(NudgeStage::SevenDays));
    }
}
