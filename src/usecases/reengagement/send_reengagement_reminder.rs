use std::sync::Arc;

use chrono::{Duration, Utc};
use uuid::Uuid;

use crate::domain::entities::Job;
use crate::domain::repositories::{
    AppConfigRepository, CharacterRepository, JobRepository, MessageRepository,
    ReengagementRepository, RoleplaySessionRepository, SceneRepository,
};
use crate::domain::services::ai_client::{AiClient, AiMessage, AiRoleplayRequest};
use crate::domain::services::ai_client_error::AiClientError;
use crate::domain::services::line_client::{LineClient, LineMessage};
use crate::domain::services::reengagement::{
    fallback_nudge, gift_offer, thai_deadline_label, turns_after_claim, validate_nudge, NudgeStage,
};
use crate::domain::value_objects::{CheckInConfig, JobId, SessionId};
use crate::infra::clock::bangkok_today;
use crate::infra::line::retention_flex::{
    build_comeback_gift_flex, build_comeback_receipt_flex, comeback_gift_alt, comeback_receipt_alt,
};
use crate::infra::line::roleplay_flex::truncate_alt_text;
use crate::infra::line::shared_delivery::reply_bubble;
use crate::usecases::reengagement::nudge_prompt::{
    build_nudge_system_prompt, build_nudge_transcript,
};
use crate::usecases::UsecaseError;

const DEFAULT_BONUS_CREDITS: i32 = 8;
const DEFAULT_BONUS_BELOW_CREDITS: i32 = 4;
const DEFAULT_COOLDOWN_DAYS: i64 = 7;
const DEFAULT_CLAIM_HOURS: i64 = 48;
const DEFAULT_MAX_TOKENS: u32 = 600;
/// The first try plus one retry, then the fixed fallback copy.
const MAX_GENERATION_ATTEMPTS: u32 = 2;
const RECENT_MESSAGES: i64 = 8;
const QUICK_REPLY_TEXT: &str = "กลับมาแล้ว";
const PREVIEW_CHECKIN_CURVE_KEY: &str = "daily_checkin_weekly_credits";
const PREVIEW_STREAK: i32 = 2;

pub struct SendReengagementReminderInput {
    pub job_id: JobId,
}

/// What one nudge looks like on LINE: the character bubble, plus the gift card when offered.
pub struct Composed {
    pub messages: Vec<LineMessage>,
    pub content: String,
    pub used_fallback: bool,
}

/// Per-job worker for a `ReengagementReminder` job: re-checks the story is still quiet, reserves
/// today's send, has the character write the nudge, pushes it, and records it in the story.
pub struct SendReengagementReminderUseCase {
    job_repo: Arc<dyn JobRepository>,
    session_repo: Arc<dyn RoleplaySessionRepository>,
    character_repo: Arc<dyn CharacterRepository>,
    scene_repo: Arc<dyn SceneRepository>,
    message_repo: Arc<dyn MessageRepository>,
    reengagement_repo: Arc<dyn ReengagementRepository>,
    ai_client: Arc<dyn AiClient>,
    config_repo: Arc<dyn AppConfigRepository>,
    line_client: Arc<dyn LineClient>,
}

impl SendReengagementReminderUseCase {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        job_repo: Arc<dyn JobRepository>,
        session_repo: Arc<dyn RoleplaySessionRepository>,
        character_repo: Arc<dyn CharacterRepository>,
        scene_repo: Arc<dyn SceneRepository>,
        message_repo: Arc<dyn MessageRepository>,
        reengagement_repo: Arc<dyn ReengagementRepository>,
        ai_client: Arc<dyn AiClient>,
        config_repo: Arc<dyn AppConfigRepository>,
        line_client: Arc<dyn LineClient>,
    ) -> Self {
        Self {
            job_repo,
            session_repo,
            character_repo,
            scene_repo,
            message_repo,
            reengagement_repo,
            ai_client,
            config_repo,
            line_client,
        }
    }

    pub async fn execute(&self, input: SendReengagementReminderInput) -> Result<(), UsecaseError> {
        let mut job = self
            .job_repo
            .lock_pending_job(&input.job_id)
            .await?
            .ok_or_else(|| UsecaseError::NotFound("Job not found or already locked".into()))?;
        job.lock()?;
        // Atomic claim: bail if another worker already claimed this job between our read and now,
        // so a re-engagement reminder is never pushed twice.
        if !self.job_repo.mark_processing_if_pending(&job).await? {
            return Err(UsecaseError::NotFound(
                "Job already claimed by another worker".into(),
            ));
        }

        match self.process(&job).await {
            Ok(()) => {
                job.complete()?;
                self.job_repo.update(&job).await?;
                Ok(())
            }
            Err(e) => {
                tracing::warn!(
                    job_id = %job.id().as_uuid(),
                    user_id = %job.user_id().as_uuid(),
                    error = %e,
                    "Re-engagement reminder failed"
                );
                let _ = job.fail(e.to_string());
                let _ = self.job_repo.update(&job).await;
                Err(e)
            }
        }
    }

    /// Writes the nudge for `session_id` and builds the LINE messages. Never fails on the model:
    /// an AI error or a rejected text is retried once, then replaced by the fixed fallback.
    pub async fn compose(
        &self,
        session_id: &SessionId,
        stage: NudgeStage,
        bonus: i32,
        available: i32,
    ) -> Result<Composed, UsecaseError> {
        let session = self
            .session_repo
            .find_by_id(session_id)
            .await?
            .ok_or_else(|| UsecaseError::NotFound("Session not found".into()))?;
        let (character, scene, recent) = tokio::try_join!(
            self.character_repo.find_by_id(session.character_id()),
            self.scene_repo.find_by_id(session.scene_id()),
            self.message_repo
                .find_by_session_id(session_id, RECENT_MESSAGES)
        )?;
        let character =
            character.ok_or_else(|| UsecaseError::NotFound("Character not found".into()))?;
        let scene = scene.ok_or_else(|| UsecaseError::NotFound("Scene not found".into()))?;
        let max_tokens = self.config_or("ai_max_tokens", DEFAULT_MAX_TOKENS).await?;

        let name = character.name().as_str();
        let system_prompt = build_nudge_system_prompt(&character, &scene, &session, stage);
        let transcript = build_nudge_transcript(&recent, name);

        let (content, used_fallback) = match self
            .generate(&system_prompt, &transcript, max_tokens, stage)
            .await
        {
            Some(text) => (text, false),
            None => (fallback_nudge(stage, name), true),
        };
        tracing::info!(
            session_id = %session_id.as_uuid(),
            stage = stage.as_i16(),
            used_fallback,
            "Re-engagement nudge composed"
        );

        let location = session.current_location().unwrap_or(scene.location());
        let time_of_day = session.scene_time().unwrap_or(scene.time_of_day());
        let mut messages = vec![LineMessage::Flex {
            alt_text: truncate_alt_text(&content),
            contents: reply_bubble(&content, location, time_of_day, scene.atmosphere()),
            sender_name: name.to_string(),
            sender_icon_url: character.avatar_url().unwrap_or_default().to_string(),
            quick_reply: None,
        }];

        if bonus > 0 {
            let claim_hours = self
                .config_or("comeback_claim_hours", DEFAULT_CLAIM_HOURS)
                .await?;
            let deadline = thai_deadline_label(Utc::now() + Duration::hours(claim_hours));
            messages.push(LineMessage::Flex {
                alt_text: comeback_gift_alt(name, bonus),
                contents: build_comeback_gift_flex(
                    name,
                    bonus,
                    turns_after_claim(available, bonus),
                    &deadline,
                ),
                sender_name: String::new(),
                sender_icon_url: String::new(),
                quick_reply: None,
            });
        }

        // LINE renders a quick reply only on the last message of a push.
        if let Some(LineMessage::Flex { quick_reply, .. }) = messages.last_mut() {
            *quick_reply = Some(vec![QUICK_REPLY_TEXT.to_string()]);
        }

        Ok(Composed {
            messages,
            content,
            used_fallback,
        })
    }

    /// Owner preview: composes the nudge as a zero-credit user would get it (gift card included)
    /// and pushes it to `to_line_user_id`, preceded by a sample of the receipt card a claiming
    /// reply would show (day-2 check-in, balance 0 before). Nothing is reserved or recorded, so
    /// it uses a plain push without a retry key.
    pub async fn preview(
        &self,
        session_id: &SessionId,
        stage: NudgeStage,
        to_line_user_id: &str,
    ) -> Result<Composed, UsecaseError> {
        let bonus = self
            .config_or("comeback_bonus_credits", DEFAULT_BONUS_CREDITS)
            .await?;
        let curve = self.config_repo.get(PREVIEW_CHECKIN_CURVE_KEY).await?;
        let check_in = CheckInConfig::from_config_value(curve.as_deref());
        let daily = check_in.credits_for_streak(PREVIEW_STREAK);
        let receipt = LineMessage::Flex {
            alt_text: comeback_receipt_alt(bonus),
            contents: build_comeback_receipt_flex(
                &check_in.weekly_credits,
                PREVIEW_STREAK,
                daily,
                bonus,
                0,
                daily + bonus,
            ),
            sender_name: String::new(),
            sender_icon_url: String::new(),
            quick_reply: None,
        };

        let mut composed = self.compose(session_id, stage, bonus, 0).await?;
        // Receipt first so the quick reply stays on the last message (at most 3 of LINE's 5).
        composed.messages.insert(0, receipt);
        self.line_client
            .push_messages(to_line_user_id, composed.messages.clone())
            .await?;
        Ok(composed)
    }

    async fn process(&self, job: &Job) -> Result<(), UsecaseError> {
        let Some(session_id) = job.session_id() else {
            tracing::info!(
                job_id = %job.id().as_uuid(),
                "Re-engagement job has no session; skipping"
            );
            return Ok(());
        };

        // Re-check at send time: the user may have replied, switched story, or have a reply in
        // flight since the job was enqueued.
        let today = bangkok_today();
        let state = match self
            .reengagement_repo
            .load_send_state(job.user_id(), session_id, today)
            .await?
        {
            Some(state) if !state.has_pending_turn => state,
            Some(_) => {
                tracing::info!(
                    job_id = %job.id().as_uuid(),
                    reason = "reply_in_flight",
                    "Skipping re-engagement nudge"
                );
                return Ok(());
            }
            None => {
                tracing::info!(
                    job_id = %job.id().as_uuid(),
                    reason = "no_eligible_state",
                    "Skipping re-engagement nudge"
                );
                return Ok(());
            }
        };
        let Some(stage) = NudgeStage::from_days_since(state.days_since) else {
            tracing::info!(
                job_id = %job.id().as_uuid(),
                reason = "not_a_stage_day",
                days_since = state.days_since,
                "Skipping re-engagement nudge"
            );
            return Ok(());
        };

        let below = self
            .config_or("comeback_bonus_below_credits", DEFAULT_BONUS_BELOW_CREDITS)
            .await?;
        let bonus_credits = self
            .config_or("comeback_bonus_credits", DEFAULT_BONUS_CREDITS)
            .await?;
        let cooldown_days = self
            .config_or("comeback_cooldown_days", DEFAULT_COOLDOWN_DAYS)
            .await?;
        let bonus = gift_offer(
            state.available_credits,
            state.last_gift_granted_at,
            Utc::now(),
            below,
            bonus_credits,
            cooldown_days,
        );

        // The reservation is what keeps a re-run job (stale cleanup, poller) from pushing twice.
        let Some(send_id) = self
            .reengagement_repo
            .reserve_send(job.user_id(), session_id, stage.as_i16(), today, bonus)
            .await?
        else {
            tracing::info!(
                job_id = %job.id().as_uuid(),
                "Nudge already sent or reserved today; skipping"
            );
            return Ok(());
        };

        let composed = match self
            .compose(session_id, stage, bonus, state.available_credits)
            .await
        {
            Ok(composed) => composed,
            Err(e) => {
                self.release(send_id).await;
                return Err(e);
            }
        };
        let Composed {
            messages,
            content,
            used_fallback,
        } = composed;

        if let Err(e) = self
            .line_client
            .push_messages_with_retry_key(job.line_user_id(), messages, send_id)
            .await
        {
            self.release(send_id).await;
            return Err(UsecaseError::from(e));
        }

        // The push already reached the user, so the reservation must not stay open: until
        // complete_send lands, the gift they saw cannot be claimed and the nudge is missing from
        // the story history.
        if let Err(first) = self
            .reengagement_repo
            .complete_send(send_id, session_id, &content, used_fallback)
            .await
        {
            tracing::warn!(
                job_id = %job.id().as_uuid(),
                send_id = %send_id,
                error = %first,
                "Recording pushed re-engagement nudge failed; retrying once"
            );
            if let Err(e) = self
                .reengagement_repo
                .complete_send(send_id, session_id, &content, used_fallback)
                .await
            {
                tracing::error!(
                    job_id = %job.id().as_uuid(),
                    send_id = %send_id,
                    stage = stage.as_i16(),
                    error = %e,
                    "Re-engagement nudge pushed but not recorded"
                );
                return Err(UsecaseError::from(e));
            }
        }

        tracing::info!(
            job_id = %job.id().as_uuid(),
            user_id = %job.user_id().as_uuid(),
            stage = stage.as_i16(),
            used_fallback,
            bonus,
            "Re-engagement nudge pushed"
        );
        Ok(())
    }

    /// Up to `MAX_GENERATION_ATTEMPTS` model calls; None when none produced a valid nudge.
    /// Logs only the stage and why an attempt failed, never the text.
    async fn generate(
        &self,
        system_prompt: &str,
        transcript: &str,
        max_tokens: u32,
        stage: NudgeStage,
    ) -> Option<String> {
        for attempt in 1..=MAX_GENERATION_ATTEMPTS {
            let request = AiRoleplayRequest {
                system_prompt: system_prompt.to_string(),
                messages: vec![AiMessage {
                    role: "user".to_string(),
                    content: transcript.to_string(),
                }],
                max_tokens,
            };
            match self.ai_client.generate_roleplay_response(request).await {
                Ok(response) => match validate_nudge(&response.content_text()) {
                    Ok(text) => return Some(text),
                    Err(reason) => tracing::warn!(
                        stage = stage.as_i16(),
                        attempt,
                        reason = ?reason,
                        "Re-engagement nudge rejected"
                    ),
                },
                Err(e) => tracing::warn!(
                    stage = stage.as_i16(),
                    attempt,
                    error_kind = ai_error_kind(&e),
                    "Re-engagement nudge generation failed"
                ),
            }
        }
        None
    }

    /// Frees today's slot after a failed send. If this also fails the reservation stays and the
    /// user simply gets no nudge today, which is the safe side.
    async fn release(&self, send_id: Uuid) {
        if let Err(e) = self.reengagement_repo.release_send(send_id).await {
            tracing::warn!(
                send_id = %send_id,
                error = %e,
                "Failed to release re-engagement reservation"
            );
        }
    }

    async fn config_or<T: std::str::FromStr>(
        &self,
        key: &str,
        default: T,
    ) -> Result<T, UsecaseError> {
        let raw = self.config_repo.get(key).await?;
        Ok(raw.and_then(|v| v.trim().parse().ok()).unwrap_or(default))
    }
}

/// Error class only: parse errors can carry the model's raw output, which must not be logged.
fn ai_error_kind(err: &AiClientError) -> &'static str {
    match err {
        AiClientError::ApiError { .. } => "api",
        AiClientError::ParseError(_) => "parse",
        AiClientError::RateLimited => "rate_limited",
        AiClientError::NetworkError(_) => "network",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;

    use async_trait::async_trait;
    use chrono::NaiveDate;

    use crate::domain::entities::{Character, Message, RoleplaySession, Scene};
    use crate::domain::repositories::{NudgeTarget, RepoError, SendState};
    use crate::domain::services::ai_client::{
        AiRoleplayResponse, AiSummaryRequest, BlockType, ResponseBlock,
    };
    use crate::domain::services::line_client::LineProfile;
    use crate::domain::services::line_client_error::LineClientError;
    use crate::domain::value_objects::*;

    const NAME: &str = "มิโกะ";
    const NARRATION: &str = "มิโกะวางถาดขนมปังลงบนเคาน์เตอร์ แล้วเงยหน้าขึ้นยิ้มบางๆ";
    const DIALOGUE: &str = "ขนมปังลูกเกดที่ถามถึงวันก่อนอบเสร็จพอดีเลยนะ อยากลองชิมสักชิ้นไหม~";

    // ---- fakes ----

    struct FakeJobs {
        job: Mutex<Option<Job>>,
        statuses: Mutex<Vec<JobStatus>>,
    }

    #[async_trait]
    impl JobRepository for FakeJobs {
        async fn create(&self, _: &Job) -> Result<(), RepoError> {
            unimplemented!()
        }
        async fn create_many(&self, _: &[Job]) -> Result<(), RepoError> {
            unimplemented!()
        }
        async fn find_by_id(&self, _: &JobId) -> Result<Option<Job>, RepoError> {
            unimplemented!()
        }
        async fn lock_pending_job(&self, _: &JobId) -> Result<Option<Job>, RepoError> {
            Ok(self.job.lock().unwrap().take())
        }
        async fn mark_processing_if_pending(&self, _: &Job) -> Result<bool, RepoError> {
            Ok(true)
        }
        async fn find_and_lock_pending_jobs(&self, _: i64) -> Result<Vec<Job>, RepoError> {
            unimplemented!()
        }
        async fn find_stale_processing_jobs(&self, _: i64) -> Result<Vec<Job>, RepoError> {
            unimplemented!()
        }
        async fn has_active_job_for_session(&self, _: &SessionId) -> Result<bool, RepoError> {
            unimplemented!()
        }
        async fn update(&self, job: &Job) -> Result<(), RepoError> {
            self.statuses.lock().unwrap().push(job.status().clone());
            Ok(())
        }
    }

    struct FakeSessions;

    #[async_trait]
    impl RoleplaySessionRepository for FakeSessions {
        async fn find_by_id(&self, id: &SessionId) -> Result<Option<RoleplaySession>, RepoError> {
            Ok(Some(test_session(id.clone())))
        }
        async fn find_active_by_user_id(
            &self,
            _: &UserId,
        ) -> Result<Option<RoleplaySession>, RepoError> {
            unimplemented!()
        }
        async fn count_by_user_id(&self, _: &UserId) -> Result<i64, RepoError> {
            unimplemented!()
        }
        async fn create(&self, _: &RoleplaySession) -> Result<(), RepoError> {
            unimplemented!()
        }
        async fn update(&self, _: &RoleplaySession) -> Result<(), RepoError> {
            unimplemented!()
        }
    }

    struct FakeCharacters;

    #[async_trait]
    impl CharacterRepository for FakeCharacters {
        async fn find_by_id(&self, _: &CharacterId) -> Result<Option<Character>, RepoError> {
            Ok(Some(test_character()))
        }
        async fn find_active(&self) -> Result<Vec<Character>, RepoError> {
            unimplemented!()
        }
    }

    struct FakeScenes;

    #[async_trait]
    impl SceneRepository for FakeScenes {
        async fn find_by_id(&self, _: &SceneId) -> Result<Option<Scene>, RepoError> {
            Ok(Some(test_scene()))
        }
        async fn find_by_character_id(&self, _: &CharacterId) -> Result<Vec<Scene>, RepoError> {
            unimplemented!()
        }
        async fn find_default_by_character_id(
            &self,
            _: &CharacterId,
        ) -> Result<Option<Scene>, RepoError> {
            unimplemented!()
        }
        async fn find_all_active(&self) -> Result<Vec<Scene>, RepoError> {
            unimplemented!()
        }
    }

    struct FakeMessages;

    #[async_trait]
    impl MessageRepository for FakeMessages {
        async fn create(&self, _: &Message) -> Result<(), RepoError> {
            unimplemented!()
        }
        async fn create_many(&self, _: &[Message]) -> Result<(), RepoError> {
            unimplemented!()
        }
        async fn find_by_session_id(
            &self,
            _: &SessionId,
            _: i64,
        ) -> Result<Vec<Message>, RepoError> {
            Ok(Vec::new())
        }
        async fn count_by_user_id(&self, _: &UserId) -> Result<i64, RepoError> {
            unimplemented!()
        }
    }

    /// No rows: every key falls back to its default.
    struct FakeConfig;

    #[async_trait]
    impl AppConfigRepository for FakeConfig {
        async fn get(&self, _: &str) -> Result<Option<String>, RepoError> {
            Ok(None)
        }
        async fn get_many(&self, _: &[&str]) -> Result<HashMap<String, String>, RepoError> {
            Ok(HashMap::new())
        }
    }

    struct FakeSends {
        state: Option<SendState>,
        reservation: Option<Uuid>,
        reserve_calls: Mutex<u32>,
        /// How many complete_send calls fail before one succeeds.
        complete_failures: Mutex<u32>,
        complete_calls: Mutex<u32>,
        completed: Mutex<Vec<(Uuid, String, bool)>>,
        released: Mutex<Vec<Uuid>>,
    }

    #[async_trait]
    impl ReengagementRepository for FakeSends {
        async fn find_targets(
            &self,
            _: NaiveDate,
            _: i64,
            _: i64,
        ) -> Result<Vec<NudgeTarget>, RepoError> {
            unimplemented!()
        }
        async fn load_send_state(
            &self,
            _: &UserId,
            _: &SessionId,
            _: NaiveDate,
        ) -> Result<Option<SendState>, RepoError> {
            Ok(self.state.clone())
        }
        async fn reserve_send(
            &self,
            _: &UserId,
            _: &SessionId,
            _: i16,
            _: NaiveDate,
            _: i32,
        ) -> Result<Option<Uuid>, RepoError> {
            *self.reserve_calls.lock().unwrap() += 1;
            Ok(self.reservation)
        }
        async fn complete_send(
            &self,
            send_id: Uuid,
            _: &SessionId,
            content: &str,
            used_fallback: bool,
        ) -> Result<(), RepoError> {
            *self.complete_calls.lock().unwrap() += 1;
            {
                let mut failures = self.complete_failures.lock().unwrap();
                if *failures > 0 {
                    *failures -= 1;
                    return Err(RepoError::NotFound("complete_send failed".into()));
                }
            }
            self.completed
                .lock()
                .unwrap()
                .push((send_id, content.to_string(), used_fallback));
            Ok(())
        }
        async fn release_send(&self, send_id: Uuid) -> Result<(), RepoError> {
            self.released.lock().unwrap().push(send_id);
            Ok(())
        }
    }

    /// Replays queued block lists; once empty, every call is an AI error.
    struct FakeAi {
        replies: Mutex<VecDeque<Vec<ResponseBlock>>>,
        calls: Mutex<u32>,
    }

    #[async_trait]
    impl AiClient for FakeAi {
        async fn generate_roleplay_response(
            &self,
            _: AiRoleplayRequest,
        ) -> Result<AiRoleplayResponse, AiClientError> {
            *self.calls.lock().unwrap() += 1;
            let next = self.replies.lock().unwrap().pop_front();
            match next {
                Some(blocks) => Ok(AiRoleplayResponse {
                    blocks,
                    mood: None,
                    current_location: None,
                    scene_time: None,
                }),
                None => Err(AiClientError::ParseError("no reply queued".into())),
            }
        }
        async fn generate_summary(&self, _: AiSummaryRequest) -> Result<String, AiClientError> {
            unimplemented!()
        }
    }

    /// One recorded push: (to, messages, retry key).
    type Push = (String, Vec<LineMessage>, Option<Uuid>);

    struct FakeLine {
        push_fails: bool,
        pushes: Mutex<Vec<Push>>,
    }

    #[async_trait]
    impl LineClient for FakeLine {
        fn verify_signature(&self, _: &[u8], _: &str) -> Result<bool, LineClientError> {
            unimplemented!()
        }
        async fn push_messages(
            &self,
            line_user_id: &str,
            messages: Vec<LineMessage>,
        ) -> Result<(), LineClientError> {
            self.pushes
                .lock()
                .unwrap()
                .push((line_user_id.to_string(), messages, None));
            Ok(())
        }
        async fn push_messages_with_retry_key(
            &self,
            line_user_id: &str,
            messages: Vec<LineMessage>,
            retry_key: Uuid,
        ) -> Result<(), LineClientError> {
            self.pushes
                .lock()
                .unwrap()
                .push((line_user_id.to_string(), messages, Some(retry_key)));
            if self.push_fails {
                Err(LineClientError::ApiError {
                    status: 500,
                    message: "push failed".into(),
                })
            } else {
                Ok(())
            }
        }
        async fn get_profile(&self, _: &str) -> Result<LineProfile, LineClientError> {
            unimplemented!()
        }
        async fn link_rich_menu(&self, _: &str, _: &str) -> Result<(), LineClientError> {
            unimplemented!()
        }
        async fn unlink_rich_menu(&self, _: &str) -> Result<(), LineClientError> {
            unimplemented!()
        }
        async fn show_loading_animation(
            &self,
            _: &str,
            _: Option<u32>,
        ) -> Result<(), LineClientError> {
            unimplemented!()
        }
        async fn verify_liff_token(&self, _: &str) -> Result<LineProfile, LineClientError> {
            unimplemented!()
        }
        async fn reply_messages(
            &self,
            _: &str,
            _: Vec<LineMessage>,
        ) -> Result<(), LineClientError> {
            unimplemented!()
        }
    }

    // ---- fixtures ----

    fn test_character() -> Character {
        Character::from_existing(
            CharacterId::new(),
            CharacterName::from_trusted(NAME.to_string()),
            "ร่าเริง สดใส พูดจาน่ารัก".to_string(),
            "พูดลงท้ายด้วย ~นะ ใช้คำน่ารัก".to_string(),
            "เด็กสาวขายขนมปังในหมู่บ้านเล็กๆ".to_string(),
            "คุณเป็นเด็กสาวขายขนมปัง ชื่อมิโกะ อายุ 18 ปี".to_string(),
            Some("https://example.com/miko.png".to_string()),
            None,
            vec!["cute".to_string()],
            vec!["cheerful".to_string()],
            CharacterGender::Female,
            true,
            chrono::Utc::now(),
            chrono::Utc::now(),
        )
    }

    fn test_scene() -> Scene {
        Scene::from_existing(
            SceneId::new(),
            CharacterId::new(),
            SceneName::from_trusted("ร้านขนมปัง".to_string()),
            "ร้านขนมปังเล็กๆ ริมถนน".to_string(),
            "เช้า".to_string(),
            "อบอุ่น หอมกลิ่นขนมปัง".to_string(),
            "คุณเดินเข้ามาในร้านขนมปัง".to_string(),
            "📍 ร้านขนมปังเล็กๆ • 🕒 เช้าตรู่\nกลิ่นขนมปังอบใหม่ลอยมา".to_string(),
            "สวัสดีค่า~ ยินดีต้อนรับนะคะ".to_string(),
            true,
            true,
            false,
            RelationshipLevel::Stranger,
            CharacterMood::Neutral,
            None,
            None,
            Vec::new(),
            chrono::Utc::now(),
            chrono::Utc::now(),
        )
    }

    fn test_session(id: SessionId) -> RoleplaySession {
        RoleplaySession::from_existing(
            id,
            UserId::new(),
            CharacterId::new(),
            SceneId::new(),
            SessionStatus::Active,
            CharacterMood::Happy,
            RelationshipLevel::Acquaintance,
            25,
            None,
            None,
            None,
            chrono::Utc::now(),
            chrono::Utc::now(),
        )
    }

    fn quiet_since(days_since: i64, available_credits: i32) -> SendState {
        SendState {
            days_since,
            available_credits,
            last_gift_granted_at: None,
            has_pending_turn: false,
        }
    }

    fn valid_reply() -> Vec<ResponseBlock> {
        vec![
            ResponseBlock {
                block_type: BlockType::Narration,
                text: NARRATION.to_string(),
            },
            ResponseBlock {
                block_type: BlockType::Dialogue,
                text: DIALOGUE.to_string(),
            },
        ]
    }

    fn plain_reply(text: &str) -> Vec<ResponseBlock> {
        vec![ResponseBlock {
            block_type: BlockType::Dialogue,
            text: text.to_string(),
        }]
    }

    fn alt(message: &LineMessage) -> &str {
        match message {
            LineMessage::Flex { alt_text, .. } => alt_text.as_str(),
            LineMessage::Text { text, .. } => text.as_str(),
        }
    }

    #[derive(Default)]
    struct Setup {
        state: Option<SendState>,
        reservation: Option<Uuid>,
        replies: Vec<Vec<ResponseBlock>>,
        push_fails: bool,
        complete_failures: u32,
        job_without_session: bool,
    }

    struct Harness {
        usecase: SendReengagementReminderUseCase,
        job_id: JobId,
        jobs: Arc<FakeJobs>,
        sends: Arc<FakeSends>,
        ai: Arc<FakeAi>,
        line: Arc<FakeLine>,
    }

    impl Harness {
        fn new(setup: Setup) -> Self {
            let session_id = (!setup.job_without_session).then(SessionId::new);
            let job = Job::new(
                JobMode::ReengagementReminder,
                session_id,
                UserId::new(),
                "U-nudge".to_string(),
                String::new(),
            );
            let job_id = job.id().clone();
            let jobs = Arc::new(FakeJobs {
                job: Mutex::new(Some(job)),
                statuses: Mutex::new(Vec::new()),
            });
            let sends = Arc::new(FakeSends {
                state: setup.state,
                reservation: setup.reservation,
                reserve_calls: Mutex::new(0),
                complete_failures: Mutex::new(setup.complete_failures),
                complete_calls: Mutex::new(0),
                completed: Mutex::new(Vec::new()),
                released: Mutex::new(Vec::new()),
            });
            let ai = Arc::new(FakeAi {
                replies: Mutex::new(setup.replies.into_iter().collect()),
                calls: Mutex::new(0),
            });
            let line = Arc::new(FakeLine {
                push_fails: setup.push_fails,
                pushes: Mutex::new(Vec::new()),
            });
            let usecase = SendReengagementReminderUseCase::new(
                jobs.clone(),
                Arc::new(FakeSessions),
                Arc::new(FakeCharacters),
                Arc::new(FakeScenes),
                Arc::new(FakeMessages),
                sends.clone(),
                ai.clone(),
                Arc::new(FakeConfig),
                line.clone(),
            );
            Self {
                usecase,
                job_id,
                jobs,
                sends,
                ai,
                line,
            }
        }

        async fn run(&self) -> Result<(), UsecaseError> {
            self.usecase
                .execute(SendReengagementReminderInput {
                    job_id: self.job_id.clone(),
                })
                .await
        }

        fn last_status(&self) -> Option<JobStatus> {
            self.jobs.statuses.lock().unwrap().last().cloned()
        }
    }

    // ---- tests ----

    #[tokio::test]
    async fn pushes_bubble_and_gift_when_eligible() {
        let send_id = Uuid::new_v4();
        let h = Harness::new(Setup {
            state: Some(quiet_since(1, 0)),
            reservation: Some(send_id),
            replies: vec![valid_reply()],
            ..Default::default()
        });

        h.run().await.unwrap();

        let pushes = h.line.pushes.lock().unwrap();
        assert_eq!(pushes.len(), 1);
        let (to, messages, retry_key) = &pushes[0];
        assert_eq!(to, "U-nudge");
        assert_eq!(*retry_key, Some(send_id));
        assert_eq!(messages.len(), 2);
        match &messages[0] {
            LineMessage::Flex {
                sender_name,
                sender_icon_url,
                quick_reply,
                ..
            } => {
                assert_eq!(sender_name, NAME);
                assert_eq!(sender_icon_url, "https://example.com/miko.png");
                assert_eq!(quick_reply, &None);
            }
            LineMessage::Text { .. } => panic!("expected the character bubble"),
        }
        assert!(alt(&messages[1]).contains("+8 เครดิต"));
        match &messages[1] {
            LineMessage::Flex {
                sender_name,
                quick_reply,
                ..
            } => {
                assert_eq!(sender_name, "");
                assert_eq!(quick_reply, &Some(vec!["กลับมาแล้ว".to_string()]));
            }
            LineMessage::Text { .. } => panic!("expected the gift card"),
        }

        let expected = format!("*{NARRATION}*\n{DIALOGUE}");
        assert_eq!(
            *h.sends.completed.lock().unwrap(),
            vec![(send_id, expected, false)]
        );
        assert!(h.sends.released.lock().unwrap().is_empty());
        assert_eq!(h.last_status(), Some(JobStatus::Completed));
    }

    #[tokio::test]
    async fn no_gift_card_when_credits_enough() {
        let h = Harness::new(Setup {
            state: Some(quiet_since(3, 10)),
            reservation: Some(Uuid::new_v4()),
            replies: vec![valid_reply()],
            ..Default::default()
        });

        h.run().await.unwrap();

        let pushes = h.line.pushes.lock().unwrap();
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].1.len(), 1);
        match &pushes[0].1[0] {
            LineMessage::Flex { quick_reply, .. } => {
                assert_eq!(quick_reply, &Some(vec!["กลับมาแล้ว".to_string()]));
            }
            LineMessage::Text { .. } => panic!("expected the character bubble"),
        }
        assert_eq!(h.last_status(), Some(JobStatus::Completed));
    }

    #[tokio::test]
    async fn falls_back_after_two_invalid_generations() {
        let send_id = Uuid::new_v4();
        let h = Harness::new(Setup {
            state: Some(quiet_since(1, 10)),
            reservation: Some(send_id),
            replies: vec![plain_reply("สวัสดี"), plain_reply("สวัสดี"), valid_reply()],
            ..Default::default()
        });

        h.run().await.unwrap();

        assert_eq!(*h.ai.calls.lock().unwrap(), 2, "one retry, then fallback");
        assert_eq!(
            *h.sends.completed.lock().unwrap(),
            vec![(send_id, fallback_nudge(NudgeStage::OneDay, NAME), true)]
        );
        assert_eq!(h.line.pushes.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn falls_back_when_ai_keeps_failing() {
        let send_id = Uuid::new_v4();
        let h = Harness::new(Setup {
            state: Some(quiet_since(7, 10)),
            reservation: Some(send_id),
            ..Default::default()
        });

        h.run().await.unwrap();

        assert_eq!(*h.ai.calls.lock().unwrap(), 2);
        assert_eq!(
            *h.sends.completed.lock().unwrap(),
            vec![(send_id, fallback_nudge(NudgeStage::SevenDays, NAME), true)]
        );
    }

    #[tokio::test]
    async fn skips_when_user_returned() {
        let h = Harness::new(Setup {
            state: Some(quiet_since(0, 0)),
            reservation: Some(Uuid::new_v4()),
            replies: vec![valid_reply()],
            ..Default::default()
        });

        h.run().await.unwrap();

        assert!(h.line.pushes.lock().unwrap().is_empty());
        assert_eq!(*h.sends.reserve_calls.lock().unwrap(), 0);
        assert_eq!(*h.ai.calls.lock().unwrap(), 0);
        assert_eq!(h.last_status(), Some(JobStatus::Completed));
    }

    #[tokio::test]
    async fn skips_when_reply_in_flight() {
        let mut state = quiet_since(1, 0);
        state.has_pending_turn = true;
        let h = Harness::new(Setup {
            state: Some(state),
            reservation: Some(Uuid::new_v4()),
            ..Default::default()
        });

        h.run().await.unwrap();

        assert!(h.line.pushes.lock().unwrap().is_empty());
        assert_eq!(*h.sends.reserve_calls.lock().unwrap(), 0);
        assert_eq!(h.last_status(), Some(JobStatus::Completed));
    }

    #[tokio::test]
    async fn skips_job_without_session() {
        let h = Harness::new(Setup {
            state: Some(quiet_since(1, 0)),
            reservation: Some(Uuid::new_v4()),
            job_without_session: true,
            ..Default::default()
        });

        h.run().await.unwrap();

        assert!(h.line.pushes.lock().unwrap().is_empty());
        assert_eq!(*h.sends.reserve_calls.lock().unwrap(), 0);
        assert_eq!(h.last_status(), Some(JobStatus::Completed));
    }

    #[tokio::test]
    async fn no_push_without_reservation() {
        let h = Harness::new(Setup {
            state: Some(quiet_since(1, 0)),
            reservation: None,
            replies: vec![valid_reply()],
            ..Default::default()
        });

        h.run().await.unwrap();

        assert_eq!(*h.sends.reserve_calls.lock().unwrap(), 1);
        assert_eq!(*h.ai.calls.lock().unwrap(), 0);
        assert!(h.line.pushes.lock().unwrap().is_empty());
        assert!(h.sends.completed.lock().unwrap().is_empty());
        assert_eq!(h.last_status(), Some(JobStatus::Completed));
    }

    #[tokio::test]
    async fn push_failure_releases_reservation() {
        let send_id = Uuid::new_v4();
        let h = Harness::new(Setup {
            state: Some(quiet_since(1, 0)),
            reservation: Some(send_id),
            replies: vec![valid_reply()],
            push_fails: true,
            ..Default::default()
        });

        assert!(h.run().await.is_err());

        assert_eq!(*h.sends.released.lock().unwrap(), vec![send_id]);
        assert!(h.sends.completed.lock().unwrap().is_empty());
        assert_eq!(h.last_status(), Some(JobStatus::Failed));
    }

    #[tokio::test]
    async fn complete_send_retried_once_after_push() {
        let send_id = Uuid::new_v4();
        let h = Harness::new(Setup {
            state: Some(quiet_since(1, 0)),
            reservation: Some(send_id),
            replies: vec![valid_reply()],
            complete_failures: 1,
            ..Default::default()
        });

        h.run().await.unwrap();

        assert_eq!(h.line.pushes.lock().unwrap().len(), 1, "exactly one push");
        assert_eq!(*h.sends.complete_calls.lock().unwrap(), 2);
        assert_eq!(h.sends.completed.lock().unwrap().len(), 1);
        assert!(h.sends.released.lock().unwrap().is_empty());
        assert_eq!(h.last_status(), Some(JobStatus::Completed));
    }

    #[tokio::test]
    async fn complete_send_failing_twice_fails_job_without_release() {
        let send_id = Uuid::new_v4();
        let h = Harness::new(Setup {
            state: Some(quiet_since(1, 0)),
            reservation: Some(send_id),
            replies: vec![valid_reply()],
            complete_failures: 2,
            ..Default::default()
        });

        assert!(h.run().await.is_err());

        assert_eq!(h.line.pushes.lock().unwrap().len(), 1, "never re-pushed");
        assert_eq!(*h.sends.complete_calls.lock().unwrap(), 2);
        assert!(h.sends.completed.lock().unwrap().is_empty());
        assert!(h.sends.released.lock().unwrap().is_empty());
        assert_eq!(h.last_status(), Some(JobStatus::Failed));
    }

    #[tokio::test]
    async fn preview_pushes_gift_to_owner_and_records_nothing() {
        let h = Harness::new(Setup {
            replies: vec![valid_reply()],
            ..Default::default()
        });

        let composed = h
            .usecase
            .preview(&SessionId::new(), NudgeStage::ThreeDays, "U-owner")
            .await
            .unwrap();

        assert!(!composed.used_fallback);
        assert_eq!(composed.messages.len(), 3);
        let pushes = h.line.pushes.lock().unwrap();
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].0, "U-owner");
        assert_eq!(pushes[0].2, None);
        let messages = &pushes[0].1;
        assert_eq!(messages.len(), 3);
        // Sample receipt first: default curve, day-2 check-in (+3), 0 → 3 + 8.
        assert_eq!(alt(&messages[0]), "ได้รับของขวัญต้อนรับกลับ +8 เครดิต");
        match &messages[0] {
            LineMessage::Flex {
                contents,
                sender_name,
                quick_reply,
                ..
            } => {
                assert_eq!(sender_name, "");
                assert_eq!(quick_reply, &None);
                let rendered = serde_json::to_string(contents).unwrap();
                assert!(rendered.contains("เช็กอินวันที่ 2"));
                assert!(rendered.contains("0 → 11"));
            }
            LineMessage::Text { .. } => panic!("expected the receipt card"),
        }
        assert!(alt(&messages[2]).contains("+8 เครดิต"));
        match &messages[2] {
            LineMessage::Flex { quick_reply, .. } => {
                assert_eq!(quick_reply, &Some(vec!["กลับมาแล้ว".to_string()]));
            }
            LineMessage::Text { .. } => panic!("expected the gift card"),
        }
        assert_eq!(*h.sends.reserve_calls.lock().unwrap(), 0);
        assert!(h.sends.completed.lock().unwrap().is_empty());
        assert!(h.jobs.statuses.lock().unwrap().is_empty());
    }
}
