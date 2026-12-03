use std::sync::Arc;

use chrono::NaiveDate;

use crate::domain::entities::Job;
use crate::domain::repositories::{AppConfigRepository, JobRepository, ReengagementRepository};
use crate::domain::services::line_client::LineClient;
use crate::domain::value_objects::JobMode;
use crate::usecases::UsecaseError;

const DEFAULT_COOLDOWN_HOURS: i64 = 48;
const DEFAULT_QUOTA_RESERVE: i64 = 80;
const DEFAULT_BATCH_CAP: i64 = 2000;

pub struct EnqueueReengagementResult {
    pub enqueued: usize,
    pub capped: bool,
    /// True when the push quota could not be read or left nothing above the reserve.
    pub quota_skipped: bool,
}

impl EnqueueReengagementResult {
    fn skipped() -> Self {
        Self {
            enqueued: 0,
            capped: false,
            quota_skipped: true,
        }
    }
}

/// Selects nudge targets behind a push-quota gate and enqueues one reminder job per target.
/// Only enqueues — the actual LINE pushes run through the existing job pipeline.
pub struct EnqueueReengagementRemindersUseCase {
    reengagement_repo: Arc<dyn ReengagementRepository>,
    job_repo: Arc<dyn JobRepository>,
    config_repo: Arc<dyn AppConfigRepository>,
    line_client: Arc<dyn LineClient>,
}

impl EnqueueReengagementRemindersUseCase {
    pub fn new(
        reengagement_repo: Arc<dyn ReengagementRepository>,
        job_repo: Arc<dyn JobRepository>,
        config_repo: Arc<dyn AppConfigRepository>,
        line_client: Arc<dyn LineClient>,
    ) -> Self {
        Self {
            reengagement_repo,
            job_repo,
            config_repo,
            line_client,
        }
    }

    /// `today` is the Asia/Bangkok date (supplied by the caller via `bangkok_today()`).
    pub async fn execute(
        &self,
        today: NaiveDate,
    ) -> Result<EnqueueReengagementResult, UsecaseError> {
        // Fail closed: if LINE's remaining quota is unknown, send nothing.
        let remaining = match self.line_client.remaining_push_quota().await {
            Ok(remaining) => remaining,
            Err(e) => {
                tracing::warn!(error = %e, "push quota unavailable; skipping re-engagement run");
                return Ok(EnqueueReengagementResult::skipped());
            }
        };

        let cooldown_hours = self
            .config_i64("reengagement_cooldown_hours", DEFAULT_COOLDOWN_HOURS)
            .await?;
        let quota_reserve = self
            .config_i64("reengagement_quota_reserve", DEFAULT_QUOTA_RESERVE)
            .await?;
        let batch_cap = self
            .config_i64("reengagement_batch_cap", DEFAULT_BATCH_CAP)
            .await?;

        let allowed = remaining.saturating_sub(quota_reserve);
        if allowed <= 0 {
            tracing::warn!(
                remaining,
                quota_reserve,
                "push quota at or below reserve; skipping re-engagement run"
            );
            return Ok(EnqueueReengagementResult::skipped());
        }
        let cap = batch_cap.min(allowed);

        let targets = self
            .reengagement_repo
            .find_targets(today, cooldown_hours, cap)
            .await?;

        if targets.is_empty() {
            tracing::info!(enqueued = 0, allowed, "re-engagement run found no targets");
            return Ok(EnqueueReengagementResult {
                enqueued: 0,
                capped: false,
                quota_skipped: false,
            });
        }

        let jobs: Vec<Job> = targets
            .into_iter()
            .map(|t| {
                Job::new(
                    JobMode::ReengagementReminder,
                    Some(t.session_id),
                    t.user_id,
                    t.line_user_id,
                    String::new(),
                )
            })
            .collect();
        let enqueued = jobs.len();
        self.job_repo.create_many(&jobs).await?;

        let capped = enqueued as i64 >= cap;
        if capped {
            tracing::warn!(
                enqueued,
                cap,
                "re-engagement batch hit the cap; remainder deferred to the next run"
            );
        }
        tracing::info!(enqueued, allowed, "re-engagement jobs enqueued");

        Ok(EnqueueReengagementResult {
            enqueued,
            capped,
            quota_skipped: false,
        })
    }

    async fn config_i64(&self, key: &str, default: i64) -> Result<i64, UsecaseError> {
        let raw = self.config_repo.get(key).await?;
        Ok(raw.and_then(|v| v.parse().ok()).unwrap_or(default))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use uuid::Uuid;

    use crate::domain::repositories::{NudgeTarget, RepoError, SendState};
    use crate::domain::services::line_client::{LineMessage, LineProfile};
    use crate::domain::services::line_client_error::LineClientError;
    use crate::domain::value_objects::{JobId, SessionId, UserId};

    struct FakeTargets {
        targets: Vec<NudgeTarget>,
        /// Records the (cooldown_hours, batch_cap) of each `find_targets` call.
        calls: Mutex<Vec<(i64, i64)>>,
    }

    #[async_trait]
    impl ReengagementRepository for FakeTargets {
        async fn find_targets(
            &self,
            _: NaiveDate,
            cooldown_hours: i64,
            batch_cap: i64,
        ) -> Result<Vec<NudgeTarget>, RepoError> {
            self.calls.lock().unwrap().push((cooldown_hours, batch_cap));
            Ok(self.targets.clone())
        }
        async fn load_send_state(
            &self,
            _: &UserId,
            _: &SessionId,
            _: NaiveDate,
        ) -> Result<Option<SendState>, RepoError> {
            unimplemented!()
        }
        async fn reserve_send(
            &self,
            _: &UserId,
            _: &SessionId,
            _: i16,
            _: NaiveDate,
            _: i32,
        ) -> Result<Option<Uuid>, RepoError> {
            unimplemented!()
        }
        async fn complete_send(
            &self,
            _: Uuid,
            _: &SessionId,
            _: &str,
            _: bool,
        ) -> Result<(), RepoError> {
            unimplemented!()
        }
        async fn release_send(&self, _: Uuid) -> Result<(), RepoError> {
            unimplemented!()
        }
    }

    /// What matters of a created job: (mode, session, user, line user id).
    type Created = (JobMode, Option<SessionId>, UserId, String);

    #[derive(Default)]
    struct FakeJobs {
        created: Mutex<Vec<Created>>,
    }

    #[async_trait]
    impl JobRepository for FakeJobs {
        async fn create(&self, _: &Job) -> Result<(), RepoError> {
            unimplemented!()
        }
        async fn create_many(&self, jobs: &[Job]) -> Result<(), RepoError> {
            self.created.lock().unwrap().extend(jobs.iter().map(|j| {
                (
                    j.mode().clone(),
                    j.session_id().cloned(),
                    j.user_id().clone(),
                    j.line_user_id().to_string(),
                )
            }));
            Ok(())
        }
        async fn find_by_id(&self, _: &JobId) -> Result<Option<Job>, RepoError> {
            unimplemented!()
        }
        async fn lock_pending_job(&self, _: &JobId) -> Result<Option<Job>, RepoError> {
            unimplemented!()
        }
        async fn mark_processing_if_pending(&self, _: &Job) -> Result<bool, RepoError> {
            unimplemented!()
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
        async fn update(&self, _: &Job) -> Result<(), RepoError> {
            unimplemented!()
        }
    }

    struct FakeConfig(HashMap<String, String>);

    #[async_trait]
    impl AppConfigRepository for FakeConfig {
        async fn get(&self, key: &str) -> Result<Option<String>, RepoError> {
            Ok(self.0.get(key).cloned())
        }
        async fn get_many(&self, _: &[&str]) -> Result<HashMap<String, String>, RepoError> {
            Ok(HashMap::new())
        }
    }

    /// Only `remaining_push_quota` matters; `None` makes it fail.
    struct FakeLine {
        remaining: Option<i64>,
    }

    #[async_trait]
    impl LineClient for FakeLine {
        fn verify_signature(&self, _: &[u8], _: &str) -> Result<bool, LineClientError> {
            unimplemented!()
        }
        async fn push_messages(&self, _: &str, _: Vec<LineMessage>) -> Result<(), LineClientError> {
            unimplemented!()
        }
        async fn remaining_push_quota(&self) -> Result<i64, LineClientError> {
            self.remaining.ok_or(LineClientError::ApiError {
                status: 500,
                message: "quota lookup failed".into(),
            })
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

    fn target(line_user_id: &str) -> NudgeTarget {
        NudgeTarget {
            user_id: UserId::new(),
            line_user_id: line_user_id.to_string(),
            session_id: SessionId::new(),
        }
    }

    struct Harness {
        usecase: EnqueueReengagementRemindersUseCase,
        targets: Arc<FakeTargets>,
        jobs: Arc<FakeJobs>,
    }

    fn harness(
        remaining: Option<i64>,
        config: &[(&str, &str)],
        targets: Vec<NudgeTarget>,
    ) -> Harness {
        let targets = Arc::new(FakeTargets {
            targets,
            calls: Mutex::new(Vec::new()),
        });
        let jobs = Arc::new(FakeJobs::default());
        let config = FakeConfig(
            config
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
        let usecase = EnqueueReengagementRemindersUseCase::new(
            targets.clone(),
            jobs.clone(),
            Arc::new(config),
            Arc::new(FakeLine { remaining }),
        );
        Harness {
            usecase,
            targets,
            jobs,
        }
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 3).unwrap()
    }

    #[tokio::test]
    async fn quota_error_enqueues_nothing() {
        let h = harness(None, &[], vec![target("U1")]);

        let result = h.usecase.execute(today()).await.unwrap();

        assert_eq!(result.enqueued, 0);
        assert!(!result.capped);
        assert!(result.quota_skipped);
        assert!(h.targets.calls.lock().unwrap().is_empty());
        assert!(h.jobs.created.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn quota_at_or_below_reserve_enqueues_nothing() {
        let h = harness(Some(80), &[], vec![target("U1")]);

        let result = h.usecase.execute(today()).await.unwrap();

        assert_eq!(result.enqueued, 0);
        assert!(result.quota_skipped);
        assert!(h.targets.calls.lock().unwrap().is_empty());
        assert!(h.jobs.created.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn quota_reserve_caps_batch() {
        let h = harness(Some(100), &[], vec![]);

        let result = h.usecase.execute(today()).await.unwrap();

        assert_eq!(result.enqueued, 0);
        assert!(!result.quota_skipped);
        // Default reserve 80 leaves 20, below the default batch cap of 2000.
        assert_eq!(*h.targets.calls.lock().unwrap(), vec![(48, 20)]);
    }

    #[tokio::test]
    async fn config_overrides_cooldown_reserve_and_cap() {
        let h = harness(
            Some(1000),
            &[
                ("reengagement_cooldown_hours", "72"),
                ("reengagement_quota_reserve", "100"),
                ("reengagement_batch_cap", "50"),
            ],
            vec![],
        );

        h.usecase.execute(today()).await.unwrap();

        assert_eq!(*h.targets.calls.lock().unwrap(), vec![(72, 50)]);
    }

    #[tokio::test]
    async fn unlimited_quota_does_not_overflow() {
        let h = harness(Some(i64::MAX), &[], vec![]);

        let result = h.usecase.execute(today()).await.unwrap();

        assert!(!result.quota_skipped);
        assert_eq!(*h.targets.calls.lock().unwrap(), vec![(48, 2000)]);
    }

    #[tokio::test]
    async fn jobs_carry_session() {
        let t1 = target("U1");
        let t2 = target("U2");
        let h = harness(Some(1000), &[], vec![t1.clone(), t2.clone()]);

        let result = h.usecase.execute(today()).await.unwrap();

        assert_eq!(result.enqueued, 2);
        assert!(!result.capped);
        assert!(!result.quota_skipped);
        let created = h.jobs.created.lock().unwrap();
        assert_eq!(created.len(), 2);
        for ((mode, session_id, user_id, line_user_id), t) in created.iter().zip([&t1, &t2]) {
            assert_eq!(mode, &JobMode::ReengagementReminder);
            assert_eq!(session_id.as_ref(), Some(&t.session_id));
            assert_eq!(user_id, &t.user_id);
            assert_eq!(line_user_id, &t.line_user_id);
        }
    }

    #[tokio::test]
    async fn reports_capped_when_batch_fills_the_allowance() {
        // remaining 82 - reserve 80 = 2 allowed; two targets fill it.
        let h = harness(Some(82), &[], vec![target("U1"), target("U2")]);

        let result = h.usecase.execute(today()).await.unwrap();

        assert_eq!(result.enqueued, 2);
        assert!(result.capped);
    }
}
