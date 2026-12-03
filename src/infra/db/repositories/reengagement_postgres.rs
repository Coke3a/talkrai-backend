// diesel QueryableByName derive output trips this lint on clippy ≥1.99
#![allow(clippy::redundant_field_names)]

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use diesel::{
    sql_query,
    sql_types::{
        BigInt, Bool, Date, Integer, Nullable, SmallInt, Text, Timestamptz, Uuid as SqlUuid,
    },
    OptionalExtension, QueryableByName,
};
use diesel_async::scoped_futures::ScopedFutureExt;
use diesel_async::{AsyncConnection, RunQueryDsl};
use uuid::Uuid;

use crate::domain::repositories::{NudgeTarget, ReengagementRepository, RepoError, SendState};
use crate::domain::value_objects::{SessionId, UserId};
use crate::infra::db::postgres_connection::PgPool;

use super::error_mapping::{map_diesel_error, map_pool_error};

pub struct ReengagementPostgres {
    pool: Arc<PgPool>,
}

impl ReengagementPostgres {
    pub fn new(pool: Arc<PgPool>) -> Self {
        Self { pool }
    }
}

#[derive(QueryableByName)]
struct TargetRow {
    #[diesel(sql_type=SqlUuid)]
    user_id: Uuid,
    #[diesel(sql_type=Text)]
    line_user_id: String,
    #[diesel(sql_type=SqlUuid)]
    session_id: Uuid,
}

#[derive(QueryableByName)]
struct SendStateRow {
    #[diesel(sql_type=BigInt)]
    days_since: i64,
    #[diesel(sql_type=Integer)]
    available_credits: i32,
    #[diesel(sql_type=Nullable<Timestamptz>)]
    last_gift_granted_at: Option<DateTime<Utc>>,
    #[diesel(sql_type=Bool)]
    has_pending_turn: bool,
}

#[derive(QueryableByName)]
struct IdRow {
    #[diesel(sql_type=SqlUuid)]
    id: Uuid,
}

#[async_trait]
impl ReengagementRepository for ReengagementPostgres {
    async fn find_targets(
        &self,
        today: NaiveDate,
        cooldown_hours: i64,
        batch_cap: i64,
    ) -> Result<Vec<NudgeTarget>, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;
        // Only user messages since the start of today-7 (Bangkok) are scanned: a story whose latest
        // user message is older has no row and is correctly skipped.
        // The cooldown counts Bangkok send dates, not hours: stages 1 and 3 are two calendar days
        // apart, so a 48 h window would skip stage 3 for anyone whose stage-1 send went out later
        // in that evening's batch than this run. 48 h blocks sends dated today-1 and today only.
        let rows=sql_query("WITH last AS (SELECT s.user_id,u.line_user_id,s.id AS session_id,max(m.created_at) AS last_at FROM roleplay_sessions s JOIN users u ON u.id=s.user_id JOIN messages m ON m.session_id=s.id AND m.role='user' AND m.created_at>=(($1-7)::timestamp AT TIME ZONE 'Asia/Bangkok') WHERE s.status='active' AND s.interaction_channel='line' AND u.status='active' AND u.account_status='active' AND u.line_user_id IS NOT NULL GROUP BY s.user_id,u.line_user_id,s.id) SELECT l.user_id,l.line_user_id,l.session_id FROM last l WHERE (l.last_at AT TIME ZONE 'Asia/Bangkok')::date IN($1-1,$1-3,$1-7) AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.session_id=l.session_id AND j.mode='roleplay_message' AND j.status IN('pending','processing')) AND NOT EXISTS(SELECT 1 FROM reengagement_sends r WHERE r.user_id=l.user_id AND (r.sent_on=$1 OR r.sent_on>$1-ceil($2::numeric/24)::int)) ORDER BY l.last_at DESC LIMIT $3")
            .bind::<Date, _>(today)
            .bind::<BigInt, _>(cooldown_hours)
            .bind::<BigInt, _>(batch_cap)
            .load::<TargetRow>(&mut conn)
            .await
            .map_err(|e| map_diesel_error("reengagement.find_targets", e))?;
        Ok(rows
            .into_iter()
            .map(|row| NudgeTarget {
                user_id: UserId::from_uuid(row.user_id),
                line_user_id: row.line_user_id,
                session_id: SessionId::from_uuid(row.session_id),
            })
            .collect())
    }

    async fn load_send_state(
        &self,
        user_id: &UserId,
        session_id: &SessionId,
        today: NaiveDate,
    ) -> Result<Option<SendState>, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;
        let row=sql_query("SELECT ($3-(max(m.created_at) AT TIME ZONE 'Asia/Bangkok')::date)::int8 AS days_since,coalesce((SELECT greatest(cb.balance-cb.reserved,0) FROM credit_balances cb WHERE cb.user_id=s.user_id),0) AS available_credits,(SELECT max(r.bonus_granted_at) FROM reengagement_sends r WHERE r.user_id=s.user_id) AS last_gift_granted_at,EXISTS(SELECT 1 FROM jobs j WHERE j.session_id=s.id AND j.mode='roleplay_message' AND j.status IN('pending','processing')) AS has_pending_turn FROM roleplay_sessions s JOIN messages m ON m.session_id=s.id AND m.role='user' WHERE s.id=$2 AND s.user_id=$1 AND s.status='active' AND s.interaction_channel='line' GROUP BY s.id,s.user_id")
            .bind::<SqlUuid, _>(user_id.as_uuid())
            .bind::<SqlUuid, _>(session_id.as_uuid())
            .bind::<Date, _>(today)
            .get_result::<SendStateRow>(&mut conn)
            .await
            .optional()
            .map_err(|e| map_diesel_error("reengagement.load_send_state", e))?;
        Ok(row.map(|row| SendState {
            days_since: row.days_since,
            available_credits: row.available_credits,
            last_gift_granted_at: row.last_gift_granted_at,
            has_pending_turn: row.has_pending_turn,
        }))
    }

    async fn reserve_send(
        &self,
        user_id: &UserId,
        session_id: &SessionId,
        stage: i16,
        today: NaiveDate,
        bonus_credits: i32,
    ) -> Result<Option<Uuid>, RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;
        let row=sql_query("INSERT INTO reengagement_sends(user_id,session_id,stage,sent_on,bonus_credits) VALUES($1,$2,$3,$4,$5) ON CONFLICT(user_id,sent_on) DO NOTHING RETURNING id")
            .bind::<SqlUuid, _>(user_id.as_uuid())
            .bind::<SqlUuid, _>(session_id.as_uuid())
            .bind::<SmallInt, _>(stage)
            .bind::<Date, _>(today)
            .bind::<Integer, _>(bonus_credits)
            .get_result::<IdRow>(&mut conn)
            .await
            .optional()
            .map_err(|e| map_diesel_error("reengagement.reserve_send", e))?;
        Ok(row.map(|row| row.id))
    }

    async fn complete_send(
        &self,
        send_id: Uuid,
        session_id: &SessionId,
        content: &str,
        used_fallback: bool,
    ) -> Result<(), RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;
        let session_uuid = *session_id.as_uuid();
        // context_version and message_count stay as they are: bumping them would make a turn that
        // is already in flight fail settle_turn with STALE_VERSION.
        conn.transaction::<_, diesel::result::Error, _>(|conn| {
            async move {
                let message = sql_query("INSERT INTO messages(session_id,role,content,mood) SELECT id,'character',$2,mood FROM roleplay_sessions WHERE id=$1 RETURNING id")
                    .bind::<SqlUuid, _>(session_uuid)
                    .bind::<Text, _>(content)
                    .get_result::<IdRow>(conn)
                    .await?;
                let updated = sql_query("UPDATE reengagement_sends SET delivered_at=now(),message_id=$2,used_fallback=$3 WHERE id=$1 AND session_id=$4 AND delivered_at IS NULL")
                    .bind::<SqlUuid, _>(send_id)
                    .bind::<SqlUuid, _>(message.id)
                    .bind::<Bool, _>(used_fallback)
                    .bind::<SqlUuid, _>(session_uuid)
                    .execute(conn)
                    .await?;
                // A released, already completed or mismatched send must not leave a stray message.
                if updated == 0 {
                    return Err(diesel::result::Error::NotFound);
                }
                Ok(())
            }
            .scope_boxed()
        })
        .await
        .map_err(|e| map_diesel_error("reengagement.complete_send", e))?;
        Ok(())
    }

    async fn release_send(&self, send_id: Uuid) -> Result<(), RepoError> {
        let mut conn = self.pool.get().await.map_err(map_pool_error)?;
        sql_query("DELETE FROM reengagement_sends WHERE id=$1 AND delivered_at IS NULL")
            .bind::<SqlUuid, _>(send_id)
            .execute(&mut conn)
            .await
            .map_err(|e| map_diesel_error("reengagement.release_send", e))?;
        Ok(())
    }
}
