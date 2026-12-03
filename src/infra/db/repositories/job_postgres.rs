use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use uuid::Uuid;

use std::str::FromStr;

use crate::domain::entities::Job;
use crate::domain::repositories::{JobRepository, RepoError};
use crate::domain::value_objects::{JobId, JobMode, JobStatus, SessionId, UserId};
use crate::infra::db::postgres_connection::PgPool;
use crate::infra::db::schema::jobs;

use super::error_mapping::{map_diesel_error, map_pool_error};

#[derive(Queryable, Selectable)]
#[diesel(table_name = jobs)]
struct JobRow {
    id: Uuid,
    session_id: Option<Uuid>,
    user_id: Uuid,
    line_user_id: Option<String>,
    user_message: String,
    mode: String,
    status: String,
    attempts: i32,
    max_attempts: i32,
    locked_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    failed_reason: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    reply_token: Option<String>,
}

impl JobRow {
    fn into_entity(self) -> Job {
        Job::from_existing(
            JobId::from_uuid(self.id),
            JobMode::from_str(&self.mode).expect("invalid job_mode in DB"),
            self.session_id.map(SessionId::from_uuid),
            UserId::from_uuid(self.user_id),
            self.line_user_id
                .expect("legacy LINE job must have LINE identity"),
            self.user_message,
            JobStatus::from_str(&self.status).expect("invalid job_status in DB"),
            self.attempts,
            self.max_attempts,
            self.locked_at,
            self.completed_at,
            self.failed_reason,
            self.reply_token,
            self.created_at,
            self.updated_at,
        )
    }
}

#[derive(Insertable)]
#[diesel(table_name = jobs)]
struct NewJobRow<'a> {
    id: &'a Uuid,
    session_id: Option<&'a Uuid>,
    user_id: &'a Uuid,
    line_user_id: &'a str,
    user_message: &'a str,
    mode: &'a str,
    status: &'a str,
    attempts: i32,
    max_attempts: i32,
    locked_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    failed_reason: Option<&'a str>,
    reply_token: Option<&'a str>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl<'a> NewJobRow<'a> {
    fn from_entity(entity: &'a Job) -> Self {
        Self {
            id: entity.id().as_uuid(),
            session_id: entity.session_id().map(|s| s.as_uuid()),
            user_id: entity.user_id().as_uuid(),
            line_user_id: entity.line_user_id(),
            user_message: entity.user_message(),
            mode: entity.mode().as_str(),
            status: entity.status().as_str(),
            attempts: entity.attempts(),
            max_attempts: entity.max_attempts(),
            locked_at: entity.locked_at().copied(),
            completed_at: entity.completed_at().copied(),
            failed_reason: entity.failed_reason(),
            reply_token: entity.reply_token(),
            created_at: *entity.created_at(),
            updated_at: *entity.updated_at(),
        }
    }
}

pub struct JobPostgres {
    pool: Arc<PgPool>,
}

impl JobPostgres {
    pub fn new(pool: Arc<PgPool>) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl JobRepository for JobPostgres {
    async fn create(&self, job: &Job) -> Result<(), RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let new_row = NewJobRow::from_entity(job);

        diesel::insert_into(jobs::table)
            .values(&new_row)
            .execute(&mut conn)
            .await
            .map_err(|e| map_diesel_error("job.create", e))?;

        Ok(())
    }

    async fn create_many(&self, jobs: &[Job]) -> Result<(), RepoError> {
        if jobs.is_empty() {
            return Ok(());
        }
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let rows: Vec<NewJobRow> = jobs.iter().map(NewJobRow::from_entity).collect();

        diesel::insert_into(jobs::table)
            .values(&rows)
            .execute(&mut conn)
            .await
            .map_err(|e| map_diesel_error("job.create_many", e))?;

        Ok(())
    }

    async fn find_by_id(&self, id: &JobId) -> Result<Option<Job>, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let result = jobs::table
            .find(id.as_uuid())
            .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(
                "context_version IS NULL AND line_user_id IS NOT NULL",
            ))
            .first::<JobRow>(&mut conn)
            .await
            .optional()
            .map_err(|e| map_diesel_error("job.find_by_id", e))?;

        Ok(result.map(|row| row.into_entity()))
    }

    async fn lock_pending_job(&self, job_id: &JobId) -> Result<Option<Job>, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let result = jobs::table
            .find(job_id.as_uuid())
            .filter(jobs::status.eq("pending"))
            .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(
                "context_version IS NULL",
            ))
            .for_update()
            .skip_locked()
            .first::<JobRow>(&mut conn)
            .await
            .optional()
            .map_err(|e| map_diesel_error("job.lock_pending_job", e))?;

        Ok(result.map(|row| row.into_entity()))
    }

    async fn mark_processing_if_pending(&self, job: &Job) -> Result<bool, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        // Compare-and-set: only one worker can flip a row out of 'pending'. A concurrent worker
        // that also read the job while it was pending will match 0 rows here (status is now
        // 'processing') and learn it lost the claim — no second push.
        let rows_affected = diesel::update(
            jobs::table
                .filter(jobs::id.eq(job.id().as_uuid()))
                .filter(jobs::status.eq("pending"))
                .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(
                    "context_version IS NULL",
                )),
        )
        .set((
            jobs::status.eq(job.status().as_str()),
            jobs::attempts.eq(job.attempts()),
            jobs::locked_at.eq(job.locked_at()),
            jobs::updated_at.eq(job.updated_at()),
        ))
        .execute(&mut conn)
        .await
        .map_err(|e| map_diesel_error("job.mark_processing_if_pending", e))?;

        Ok(rows_affected == 1)
    }

    async fn find_and_lock_pending_jobs(&self, limit: i64) -> Result<Vec<Job>, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let results = jobs::table
            .filter(jobs::status.eq("pending"))
            .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(
                "context_version IS NULL",
            ))
            .order(jobs::created_at.asc())
            .limit(limit)
            .for_update()
            .skip_locked()
            .load::<JobRow>(&mut conn)
            .await
            .map_err(|e| map_diesel_error("job.find_and_lock_pending_jobs", e))?;

        Ok(results.into_iter().map(|row| row.into_entity()).collect())
    }

    async fn find_stale_processing_jobs(
        &self,
        threshold_seconds: i64,
    ) -> Result<Vec<Job>, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let threshold = Utc::now() - chrono::Duration::seconds(threshold_seconds);

        let results = jobs::table
            .filter(jobs::status.eq("processing"))
            .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(
                "context_version IS NULL",
            ))
            .filter(jobs::locked_at.lt(threshold))
            .load::<JobRow>(&mut conn)
            .await
            .map_err(|e| map_diesel_error("job.find_stale_processing_jobs", e))?;

        Ok(results.into_iter().map(|row| row.into_entity()).collect())
    }

    async fn has_active_job_for_session(&self, session_id: &SessionId) -> Result<bool, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let count: i64 = jobs::table
            .filter(jobs::session_id.eq(session_id.as_uuid()))
            .filter(jobs::mode.eq(JobMode::RoleplayMessage.as_str()))
            .filter(jobs::status.eq_any(&["pending", "processing"]))
            .count()
            .get_result(&mut conn)
            .await
            .map_err(|e| map_diesel_error("job.has_active_job_for_session", e))?;

        Ok(count > 0)
    }

    async fn update(&self, job: &Job) -> Result<(), RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;

        let rows_affected = diesel::update(jobs::table.find(job.id().as_uuid()))
            .set((
                jobs::status.eq(job.status().as_str()),
                jobs::attempts.eq(job.attempts()),
                jobs::locked_at.eq(job.locked_at()),
                jobs::completed_at.eq(job.completed_at()),
                jobs::failed_reason.eq(job.failed_reason()),
                jobs::updated_at.eq(job.updated_at()),
            ))
            .execute(&mut conn)
            .await
            .map_err(|e| map_diesel_error("job.update", e))?;

        if rows_affected == 0 {
            return Err(RepoError::NotFound(format!("Job {} not found", job.id())));
        }

        Ok(())
    }
}
