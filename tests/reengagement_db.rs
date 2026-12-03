// diesel QueryableByName derive output trips this lint on clippy ≥1.99
#![allow(clippy::redundant_field_names)]

use chrono::NaiveDate;
use diesel::{
    sql_query,
    sql_types::{BigInt, Bool, Date, Integer, Nullable, Text, Uuid as SqlUuid},
    QueryableByName,
};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use std::sync::Arc;
use talkrai_backend::{
    domain::{
        repositories::{NudgeTarget, ReengagementRepository},
        value_objects::{SessionId, UserId},
    },
    infra::db::{
        postgres_connection::{create_pool, PgPool},
        repositories::reengagement_postgres::ReengagementPostgres,
    },
};
use uuid::Uuid;

#[derive(QueryableByName)]
struct Today {
    #[diesel(sql_type=Date)]
    today: NaiveDate,
}
#[derive(QueryableByName)]
struct LastMessage {
    #[diesel(sql_type=SqlUuid)]
    id: Uuid,
    #[diesel(sql_type=Text)]
    role: String,
    #[diesel(sql_type=Text)]
    content: String,
    #[diesel(sql_type=Nullable<Text>)]
    mood: Option<String>,
    #[diesel(sql_type=Nullable<SqlUuid>)]
    turn_id: Option<Uuid>,
}
#[derive(QueryableByName)]
struct Sent {
    #[diesel(sql_type=Bool)]
    delivered: bool,
    #[diesel(sql_type=Nullable<SqlUuid>)]
    message_id: Option<Uuid>,
    #[diesel(sql_type=Bool)]
    used_fallback: bool,
}
#[derive(QueryableByName)]
struct Counters {
    #[diesel(sql_type=Integer)]
    message_count: i32,
    #[diesel(sql_type=BigInt)]
    context_version: i64,
    #[diesel(sql_type=BigInt)]
    messages: i64,
}

struct Story {
    user: Uuid,
    session: Uuid,
}

async fn setup() -> (Arc<PgPool>, ReengagementPostgres, NaiveDate) {
    let pool = Arc::new(create_pool(&std::env::var("TEST_DATABASE_URL").unwrap(), 4).unwrap());
    talkrai_backend::infra::db::schema_check::ensure_ready(&pool)
        .await
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    let today = sql_query("SELECT (now() AT TIME ZONE 'Asia/Bangkok')::date AS today")
        .get_result::<Today>(&mut conn)
        .await
        .unwrap()
        .today;
    drop(conn);
    (pool.clone(), ReengagementPostgres::new(pool), today)
}

/// An active LINE friend with one story (6 credits) whose only user message was sent `days_ago`
/// Bangkok days before `today` at Bangkok wall-clock `time`, answered by the character 30 s later.
async fn story(
    conn: &mut AsyncPgConnection,
    today: NaiveDate,
    channel: &str,
    days_ago: i32,
    time: &str,
) -> Story {
    let user = Uuid::new_v4();
    let character = Uuid::new_v4();
    let scene = Uuid::new_v4();
    let session = Uuid::new_v4();
    sql_query("INSERT INTO users(id,line_user_id,display_name,status) VALUES($1,$1::text,'Nudge test','active')").bind::<SqlUuid,_>(user).execute(conn).await.unwrap();
    sql_query("INSERT INTO characters(id,name,personality,speaking_style,background,system_prompt,gender) VALUES($1,'Test','Test','Test','Test','Test','female')").bind::<SqlUuid,_>(character).execute(conn).await.unwrap();
    sql_query("INSERT INTO scenes(id,character_id,name,location,time_of_day,atmosphere,situation_prompt,opening_narrator,opening_dialogue) VALUES($1,$2,'Test','Test','Test','Test','Test','Test','Test')").bind::<SqlUuid,_>(scene).bind::<SqlUuid,_>(character).execute(conn).await.unwrap();
    sql_query("INSERT INTO roleplay_sessions(id,user_id,character_id,scene_id,interaction_channel) VALUES($1,$2,$3,$4,$5)")
        .bind::<SqlUuid, _>(session)
        .bind::<SqlUuid, _>(user)
        .bind::<SqlUuid, _>(character)
        .bind::<SqlUuid, _>(scene)
        .bind::<Text, _>(channel)
        .execute(conn)
        .await
        .unwrap();
    sql_query("INSERT INTO credit_balances(user_id,balance) VALUES($1,6)")
        .bind::<SqlUuid, _>(user)
        .execute(conn)
        .await
        .unwrap();
    sql_query("INSERT INTO messages(session_id,role,content,created_at) VALUES($1,'user','hi',((($2-$3)+$4::time) AT TIME ZONE 'Asia/Bangkok')),($1,'character','hello',((($2-$3)+$4::time) AT TIME ZONE 'Asia/Bangkok')+interval '30 seconds')")
        .bind::<SqlUuid, _>(session)
        .bind::<Date, _>(today)
        .bind::<Integer, _>(days_ago)
        .bind::<Text, _>(time)
        .execute(conn)
        .await
        .unwrap();
    Story { user, session }
}

/// The shared test database holds other tests' users: keep only this test's stories, in result order.
fn mine(targets: Vec<NudgeTarget>, stories: &[&Story]) -> Vec<Uuid> {
    targets
        .into_iter()
        .filter(|t| stories.iter().any(|s| *t.user_id.as_uuid() == s.user))
        .map(|t| {
            assert_eq!(t.line_user_id, t.user_id.to_string());
            *t.session_id.as_uuid()
        })
        .collect()
}

fn ids(story: &Story) -> (UserId, SessionId) {
    (
        UserId::from_uuid(story.user),
        SessionId::from_uuid(story.session),
    )
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn targets_by_calendar_days() {
    let (pool, repo, today) = setup().await;
    let mut conn = pool.get().await.unwrap();
    // The reply to the 23:59 message lands after midnight: only user messages date the story.
    let late_yesterday = story(&mut conn, today, "line", 1, "23:59").await;
    let two_days = story(&mut conn, today, "line", 2, "12:00").await;
    let early_three_days = story(&mut conn, today, "line", 3, "00:01").await;
    let eight_days = story(&mut conn, today, "line", 8, "12:00").await;
    drop(conn);
    let found = mine(
        repo.find_targets(today, 48, 100_000).await.unwrap(),
        &[&late_yesterday, &two_days, &early_three_days, &eight_days],
    );
    assert_eq!(
        found,
        vec![late_yesterday.session, early_three_days.session],
        "day 1 and day 3 only, most recent first"
    );
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn targets_respect_cooldown_and_channel() {
    let (pool, repo, today) = setup().await;
    let mut conn = pool.get().await.unwrap();
    let cooled = story(&mut conn, today, "line", 1, "12:00").await;
    sql_query("INSERT INTO reengagement_sends(user_id,session_id,stage,sent_on,sent_at,delivered_at) VALUES($1,$2,1,$3-1,now()-interval '24 hours',now()-interval '24 hours')")
        .bind::<SqlUuid, _>(cooled.user)
        .bind::<SqlUuid, _>(cooled.session)
        .bind::<Date, _>(today)
        .execute(&mut conn)
        .await
        .unwrap();
    let on_web = story(&mut conn, today, "web", 1, "12:00").await;
    let busy = story(&mut conn, today, "line", 1, "12:00").await;
    sql_query("INSERT INTO jobs(session_id,user_id,line_user_id,user_message,status) VALUES($1,$2,$2::text,'hi','pending')")
        .bind::<SqlUuid, _>(busy.session)
        .bind::<SqlUuid, _>(busy.user)
        .execute(&mut conn)
        .await
        .unwrap();
    let eligible = story(&mut conn, today, "line", 1, "12:00").await;
    // Stage 1 went out yesterday evening, under 48 h ago: stage 3 must still go out today.
    let spaced = story(&mut conn, today, "line", 3, "12:00").await;
    sql_query("INSERT INTO reengagement_sends(user_id,session_id,stage,sent_on,sent_at,delivered_at) VALUES($1,$2,1,$3-2,now()-interval '47 hours',now()-interval '47 hours')")
        .bind::<SqlUuid, _>(spaced.user)
        .bind::<SqlUuid, _>(spaced.session)
        .bind::<Date, _>(today)
        .execute(&mut conn)
        .await
        .unwrap();
    drop(conn);
    let found = mine(
        repo.find_targets(today, 48, 100_000).await.unwrap(),
        &[&cooled, &on_web, &busy, &eligible, &spaced],
    );
    assert_eq!(found, vec![eligible.session, spaced.session]);
    // Leave no pending job behind for other suites' workers.
    let mut conn = pool.get().await.unwrap();
    sql_query("UPDATE jobs SET status='failed' WHERE session_id=$1")
        .bind::<SqlUuid, _>(busy.session)
        .execute(&mut conn)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn reserve_send_is_once_per_day() {
    let (pool, repo, today) = setup().await;
    let mut conn = pool.get().await.unwrap();
    let s = story(&mut conn, today, "line", 1, "12:00").await;
    drop(conn);
    let (user, session) = ids(&s);
    assert!(repo
        .reserve_send(&user, &session, 1, today, 8)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        repo.reserve_send(&user, &session, 1, today, 0)
            .await
            .unwrap(),
        None
    );
    // Cooldown 0 blocks no earlier day, so only the same-day rule can exclude this user.
    let found = mine(repo.find_targets(today, 0, 100_000).await.unwrap(), &[&s]);
    assert!(
        found.is_empty(),
        "today's reservation also removes the user from today's targets"
    );
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn complete_send_appends_history() {
    let (pool, repo, today) = setup().await;
    let mut conn = pool.get().await.unwrap();
    let s = story(&mut conn, today, "line", 3, "12:00").await;
    sql_query(
        "UPDATE roleplay_sessions SET mood='shy',message_count=5,context_version=3 WHERE id=$1",
    )
    .bind::<SqlUuid, _>(s.session)
    .execute(&mut conn)
    .await
    .unwrap();
    drop(conn);
    let (user, session) = ids(&s);
    let send = repo
        .reserve_send(&user, &session, 3, today, 0)
        .await
        .unwrap()
        .unwrap();
    repo.complete_send(send, &session, "*มองโทรศัพท์* หายไปไหนมา", true)
        .await
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    let last = sql_query("SELECT id,role,content,mood,turn_id FROM messages WHERE session_id=$1 ORDER BY sequence DESC LIMIT 1")
        .bind::<SqlUuid, _>(s.session)
        .get_result::<LastMessage>(&mut conn)
        .await
        .unwrap();
    assert_eq!(last.role, "character");
    assert_eq!(last.content, "*มองโทรศัพท์* หายไปไหนมา");
    assert_eq!(last.mood.as_deref(), Some("shy"));
    assert_eq!(last.turn_id, None);
    let sent = sql_query("SELECT delivered_at IS NOT NULL AS delivered,message_id,used_fallback FROM reengagement_sends WHERE id=$1")
        .bind::<SqlUuid, _>(send)
        .get_result::<Sent>(&mut conn)
        .await
        .unwrap();
    assert!(sent.delivered);
    assert_eq!(sent.message_id, Some(last.id));
    assert!(sent.used_fallback);
    drop(conn);
    // A second completion of the same send is refused and appends nothing.
    assert!(repo
        .complete_send(send, &session, "again", false)
        .await
        .is_err());
    let mut conn = pool.get().await.unwrap();
    let counters = sql_query("SELECT s.message_count,s.context_version,(SELECT count(*) FROM messages m WHERE m.session_id=s.id) AS messages FROM roleplay_sessions s WHERE s.id=$1")
        .bind::<SqlUuid, _>(s.session)
        .get_result::<Counters>(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        (
            counters.message_count,
            counters.context_version,
            counters.messages
        ),
        (5, 3, 3),
        "a pending turn must not go stale: counters untouched, one nudge appended"
    );
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn release_send_frees_the_day() {
    let (pool, repo, today) = setup().await;
    let mut conn = pool.get().await.unwrap();
    let s = story(&mut conn, today, "line", 7, "12:00").await;
    drop(conn);
    let (user, session) = ids(&s);
    let first = repo
        .reserve_send(&user, &session, 7, today, 8)
        .await
        .unwrap()
        .unwrap();
    repo.release_send(first).await.unwrap();
    let second = repo
        .reserve_send(&user, &session, 7, today, 8)
        .await
        .unwrap();
    assert!(second.is_some());
    assert_ne!(second, Some(first));
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn send_state_reports_days_credits_gift_and_pending_turn() {
    let (pool, repo, today) = setup().await;
    let mut conn = pool.get().await.unwrap();
    let s = story(&mut conn, today, "line", 3, "12:00").await;
    sql_query("UPDATE credit_balances SET reserved=2 WHERE user_id=$1")
        .bind::<SqlUuid, _>(s.user)
        .execute(&mut conn)
        .await
        .unwrap();
    drop(conn);
    let (user, session) = ids(&s);
    let state = repo
        .load_send_state(&user, &session, today)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.days_since, 3);
    assert_eq!(state.available_credits, 4, "balance 6 minus 2 reserved");
    assert_eq!(state.last_gift_granted_at, None);
    assert!(!state.has_pending_turn);

    let mut conn = pool.get().await.unwrap();
    sql_query("INSERT INTO reengagement_sends(user_id,session_id,stage,sent_on,sent_at,delivered_at,bonus_credits,bonus_granted_at) VALUES($1,$2,7,$3-7,now()-interval '7 days',now()-interval '7 days',8,now()-interval '6 days')")
        .bind::<SqlUuid, _>(s.user)
        .bind::<SqlUuid, _>(s.session)
        .bind::<Date, _>(today)
        .execute(&mut conn)
        .await
        .unwrap();
    sql_query("INSERT INTO jobs(session_id,user_id,line_user_id,user_message,status) VALUES($1,$2,$2::text,'hi','processing')")
        .bind::<SqlUuid, _>(s.session)
        .bind::<SqlUuid, _>(s.user)
        .execute(&mut conn)
        .await
        .unwrap();
    drop(conn);
    let state = repo
        .load_send_state(&user, &session, today)
        .await
        .unwrap()
        .unwrap();
    assert!(state.last_gift_granted_at.is_some());
    assert!(state.has_pending_turn);

    // Once the story is no longer the active LINE story there is nothing to nudge.
    let mut conn = pool.get().await.unwrap();
    sql_query("UPDATE jobs SET status='failed' WHERE session_id=$1")
        .bind::<SqlUuid, _>(s.session)
        .execute(&mut conn)
        .await
        .unwrap();
    sql_query("UPDATE roleplay_sessions SET status='ended' WHERE id=$1")
        .bind::<SqlUuid, _>(s.session)
        .execute(&mut conn)
        .await
        .unwrap();
    drop(conn);
    assert!(repo
        .load_send_state(&user, &session, today)
        .await
        .unwrap()
        .is_none());
}
