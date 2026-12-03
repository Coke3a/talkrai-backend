use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

use crate::domain::repositories::RepoError;
use crate::domain::value_objects::{SessionId, UserId};

/// A user whose active LINE story went quiet 1, 3 or 7 Bangkok calendar days ago.
#[derive(Debug, Clone, PartialEq)]
pub struct NudgeTarget {
    pub user_id: UserId,
    pub line_user_id: String,
    pub session_id: SessionId,
}

/// What the sender re-checks right before a nudge goes out.
#[derive(Debug, Clone, PartialEq)]
pub struct SendState {
    /// `today` minus the Bangkok date of the story's latest user message.
    pub days_since: i64,
    /// `greatest(balance - reserved, 0)`.
    pub available_credits: i32,
    pub last_gift_granted_at: Option<DateTime<Utc>>,
    pub has_pending_turn: bool,
}

#[async_trait]
pub trait ReengagementRepository: Send + Sync {
    /// `today` is the Asia/Bangkok date supplied by the caller. Users with a send dated within
    /// the last `ceil(cooldown_hours / 24)` Bangkok days or on `today`, or a reply in flight on
    /// the story, are left out.
    async fn find_targets(
        &self,
        today: NaiveDate,
        cooldown_hours: i64,
        batch_cap: i64,
    ) -> Result<Vec<NudgeTarget>, RepoError>;

    /// None when the session is no longer the user's active LINE story or has no user message.
    async fn load_send_state(
        &self,
        user_id: &UserId,
        session_id: &SessionId,
        today: NaiveDate,
    ) -> Result<Option<SendState>, RepoError>;

    /// None when a send already exists for (user, today).
    async fn reserve_send(
        &self,
        user_id: &UserId,
        session_id: &SessionId,
        stage: i16,
        today: NaiveDate,
        bonus_credits: i32,
    ) -> Result<Option<Uuid>, RepoError>;

    /// Inserts the character message (session mood) and sets delivered_at, message_id,
    /// used_fallback — one transaction. Fails, appending nothing, when the send is no longer
    /// an undelivered reservation for this session.
    async fn complete_send(
        &self,
        send_id: Uuid,
        session_id: &SessionId,
        content: &str,
        used_fallback: bool,
    ) -> Result<(), RepoError>;

    async fn release_send(&self, send_id: Uuid) -> Result<(), RepoError>;
}
