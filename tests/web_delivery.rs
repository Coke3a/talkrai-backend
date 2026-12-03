// diesel QueryableByName derive output trips this lint on clippy ≥1.99
#![allow(clippy::redundant_field_names)]

use async_trait::async_trait;
use diesel::{
    sql_query,
    sql_types::{Text, Uuid as SqlUuid},
    QueryableByName,
};
use diesel_async::RunQueryDsl;
use std::sync::{Arc, Mutex};
use talkrai_backend::{
    domain::services::{
        line_client::{LineClient, LineMessage, LineProfile},
        line_client_error::LineClientError,
    },
    infra::{db::postgres_connection::create_pool, line::shared_delivery::deliver_pending},
};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Both tests drive `deliver_pending`, which claims any pending LINE job in the shared database;
/// running them concurrently would let one test deliver the other's job.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct ControlledLine {
    keys: Mutex<Vec<Uuid>>,
    batch_sizes: Mutex<Vec<usize>>,
    batches: Mutex<Vec<Vec<LineMessage>>>,
    entered: Semaphore,
    release: Semaphore,
}
#[async_trait]
impl LineClient for ControlledLine {
    fn verify_signature(&self, _: &[u8], _: &str) -> Result<bool, LineClientError> {
        unreachable!()
    }
    async fn push_messages(&self, _: &str, _: Vec<LineMessage>) -> Result<(), LineClientError> {
        panic!("outbox must use its persisted retry key")
    }
    async fn push_messages_with_retry_key(
        &self,
        _: &str,
        messages: Vec<LineMessage>,
        key: Uuid,
    ) -> Result<(), LineClientError> {
        self.keys.lock().unwrap().push(key);
        self.batch_sizes.lock().unwrap().push(messages.len());
        self.batches.lock().unwrap().push(messages);
        self.entered.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        Ok(())
    }
    async fn reply_messages(&self, _: &str, _: Vec<LineMessage>) -> Result<(), LineClientError> {
        unreachable!()
    }
    async fn get_profile(&self, _: &str) -> Result<LineProfile, LineClientError> {
        unreachable!()
    }
    async fn link_rich_menu(&self, _: &str, _: &str) -> Result<(), LineClientError> {
        unreachable!()
    }
    async fn unlink_rich_menu(&self, _: &str) -> Result<(), LineClientError> {
        unreachable!()
    }
    async fn show_loading_animation(&self, _: &str, _: Option<u32>) -> Result<(), LineClientError> {
        unreachable!()
    }
    async fn verify_liff_token(&self, _: &str) -> Result<LineProfile, LineClientError> {
        unreachable!()
    }
}
fn flex_alt_and_sender(message: &LineMessage) -> (&str, &str) {
    match message {
        LineMessage::Flex {
            alt_text,
            sender_name,
            ..
        } => (alt_text.as_str(), sender_name.as_str()),
        _ => panic!("expected a flex message"),
    }
}
#[derive(QueryableByName)]
struct Status {
    #[diesel(sql_type=Text)]
    delivery_status: String,
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn outbox_fences_stale_workers_and_reuses_retry_key() {
    let _serial = SERIAL.lock().await;
    let pool = Arc::new(create_pool(&std::env::var("TEST_DATABASE_URL").unwrap(), 4).unwrap());
    talkrai_backend::infra::db::schema_check::ensure_ready(&pool)
        .await
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    let owner = Uuid::new_v4();
    let character = Uuid::new_v4();
    let scene = Uuid::new_v4();
    let story = Uuid::new_v4();
    let job = Uuid::new_v4();
    sql_query("INSERT INTO users(id,line_user_id,display_name,status) VALUES($1,$1::text,'Delivery test','active')").bind::<SqlUuid,_>(owner).execute(&mut conn).await.unwrap();
    sql_query("INSERT INTO characters(id,name,personality,speaking_style,background,system_prompt,gender) VALUES($1,'Test','Test','Test','Test','Test','female')").bind::<SqlUuid,_>(character).execute(&mut conn).await.unwrap();
    sql_query("INSERT INTO scenes(id,character_id,name,location,time_of_day,atmosphere,situation_prompt,opening_narrator,opening_dialogue) VALUES($1,$2,'Test','Test','Test','Test','Test','Test','Test')").bind::<SqlUuid,_>(scene).bind::<SqlUuid,_>(character).execute(&mut conn).await.unwrap();
    sql_query(
        "INSERT INTO roleplay_sessions(id,user_id,character_id,scene_id) VALUES($1,$2,$3,$4)",
    )
    .bind::<SqlUuid, _>(story)
    .bind::<SqlUuid, _>(owner)
    .bind::<SqlUuid, _>(character)
    .bind::<SqlUuid, _>(scene)
    .execute(&mut conn)
    .await
    .unwrap();
    // Two turns left: the first delivery attempt carries the low-credit card.
    sql_query("INSERT INTO credit_balances(user_id,balance) VALUES($1,4)")
        .bind::<SqlUuid, _>(owner)
        .execute(&mut conn)
        .await
        .unwrap();
    sql_query("INSERT INTO jobs(id,session_id,user_id,line_user_id,user_message,origin,status,delivery_status,completed_at,result) VALUES($1,$2,$3,$3::text,'hello','line','completed','pending',now(),'{\"content\":\"Hello\"}')").bind::<SqlUuid,_>(job).bind::<SqlUuid,_>(story).bind::<SqlUuid,_>(owner).execute(&mut conn).await.unwrap();
    drop(conn);
    let line = Arc::new(ControlledLine {
        keys: Mutex::new(vec![]),
        batch_sizes: Mutex::new(vec![]),
        batches: Mutex::new(vec![]),
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
    });
    let first = tokio::spawn(deliver_pending(
        pool.clone(),
        line.clone(),
        "https://app.talkrai.app".into(),
        "https://liff.line.me/test".into(),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), line.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    // Another worker cannot take the in-flight job.
    deliver_pending(
        pool.clone(),
        line.clone(),
        "https://app.talkrai.app".into(),
        "https://liff.line.me/test".into(),
    )
    .await
    .unwrap();
    assert_eq!(*line.keys.lock().unwrap(), vec![job]);
    let mut conn = pool.get().await.unwrap();
    sql_query("UPDATE jobs SET delivery_retry_at=now()-interval '1 second' WHERE id=$1")
        .bind::<SqlUuid, _>(job)
        .execute(&mut conn)
        .await
        .unwrap();
    drop(conn);
    let second = tokio::spawn(deliver_pending(
        pool.clone(),
        line.clone(),
        "https://app.talkrai.app".into(),
        "https://liff.line.me/test".into(),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), line.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    // The old worker finishes after a replacement has claimed the job.
    line.release.add_permits(1);
    first.await.unwrap().unwrap();
    let mut conn = pool.get().await.unwrap();
    let status = sql_query("SELECT delivery_status FROM jobs WHERE id=$1")
        .bind::<SqlUuid, _>(job)
        .get_result::<Status>(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        status.delivery_status, "pending",
        "stale completion cannot acknowledge the replacement lease"
    );
    drop(conn);
    line.release.add_permits(1);
    second.await.unwrap().unwrap();
    assert_eq!(*line.keys.lock().unwrap(), vec![job, job]);
    assert_eq!(
        *line.batch_sizes.lock().unwrap(),
        vec![2, 1],
        "reply + low-credit card first; a retry carries the reply alone"
    );
    let mut conn = pool.get().await.unwrap();
    let status = sql_query("SELECT delivery_status FROM jobs WHERE id=$1")
        .bind::<SqlUuid, _>(job)
        .get_result::<Status>(&mut conn)
        .await
        .unwrap();
    assert_eq!(status.delivery_status, "delivered");
    // A process crash on the last claim must become terminal after lease expiry.
    sql_query("UPDATE jobs SET delivery_status='pending',delivery_attempts=10,delivery_retry_at=now()-interval '1 second' WHERE id=$1").bind::<SqlUuid,_>(job).execute(&mut conn).await.unwrap();
    drop(conn);
    deliver_pending(
        pool.clone(),
        line,
        "https://app.talkrai.app".into(),
        "https://liff.line.me/test".into(),
    )
    .await
    .unwrap();
    let mut conn = pool.get().await.unwrap();
    let status = sql_query("SELECT delivery_status FROM jobs WHERE id=$1")
        .bind::<SqlUuid, _>(job)
        .get_result::<Status>(&mut conn)
        .await
        .unwrap();
    assert_eq!(status.delivery_status, "failed");
}

#[tokio::test]
#[ignore = "requires isolated migrated PostgreSQL via TEST_DATABASE_URL"]
async fn delivery_puts_receipt_before_reply() {
    let _serial = SERIAL.lock().await;
    let pool = Arc::new(create_pool(&std::env::var("TEST_DATABASE_URL").unwrap(), 4).unwrap());
    talkrai_backend::infra::db::schema_check::ensure_ready(&pool)
        .await
        .unwrap();
    let mut conn = pool.get().await.unwrap();
    let owner = Uuid::new_v4();
    let character = Uuid::new_v4();
    let scene = Uuid::new_v4();
    let story = Uuid::new_v4();
    let job = Uuid::new_v4();
    sql_query("INSERT INTO users(id,line_user_id,display_name,status) VALUES($1,$1::text,'Receipt test','active')").bind::<SqlUuid,_>(owner).execute(&mut conn).await.unwrap();
    sql_query("INSERT INTO characters(id,name,personality,speaking_style,background,system_prompt,gender) VALUES($1,'Test','Test','Test','Test','Test','female')").bind::<SqlUuid,_>(character).execute(&mut conn).await.unwrap();
    sql_query("INSERT INTO scenes(id,character_id,name,location,time_of_day,atmosphere,situation_prompt,opening_narrator,opening_dialogue) VALUES($1,$2,'Test','Test','Test','Test','Test','Test','Test')").bind::<SqlUuid,_>(scene).bind::<SqlUuid,_>(character).execute(&mut conn).await.unwrap();
    sql_query(
        "INSERT INTO roleplay_sessions(id,user_id,character_id,scene_id) VALUES($1,$2,$3,$4)",
    )
    .bind::<SqlUuid, _>(story)
    .bind::<SqlUuid, _>(owner)
    .bind::<SqlUuid, _>(character)
    .bind::<SqlUuid, _>(scene)
    .execute(&mut conn)
    .await
    .unwrap();
    // Plenty of credits left after the reply: no low-credit card in the batch.
    sql_query("INSERT INTO credit_balances(user_id,balance) VALUES($1,11)")
        .bind::<SqlUuid, _>(owner)
        .execute(&mut conn)
        .await
        .unwrap();
    sql_query("INSERT INTO jobs(id,session_id,user_id,line_user_id,user_message,origin,status,delivery_status,completed_at,result) VALUES($1,$2,$3,$3::text,'กลับมาแล้ว','line','completed','pending',now(),'{\"content\":\"Hello\"}')").bind::<SqlUuid,_>(job).bind::<SqlUuid,_>(story).bind::<SqlUuid,_>(owner).execute(&mut conn).await.unwrap();
    // What admit_turn records when the turn claimed a comeback gift.
    sql_query("UPDATE jobs SET grants='{\"daily\":3,\"streak\":2,\"comeback\":8,\"available_after\":11}'::jsonb WHERE id=$1").bind::<SqlUuid,_>(job).execute(&mut conn).await.unwrap();
    drop(conn);
    let line = Arc::new(ControlledLine {
        keys: Mutex::new(vec![]),
        batch_sizes: Mutex::new(vec![]),
        batches: Mutex::new(vec![]),
        entered: Semaphore::new(0),
        release: Semaphore::new(1),
    });
    deliver_pending(
        pool,
        line.clone(),
        "https://app.talkrai.app".into(),
        "https://liff.line.me/test".into(),
    )
    .await
    .unwrap();
    assert_eq!(*line.keys.lock().unwrap(), vec![job]);
    let batches = line.batches.lock().unwrap();
    assert_eq!(batches[0].len(), 2, "receipt + reply, no credit card");
    let (receipt, receipt_sender) = flex_alt_and_sender(&batches[0][0]);
    assert!(receipt.contains("+8"), "receipt alt: {receipt}");
    assert_eq!(receipt_sender, "", "receipt is a system card");
    assert_eq!(
        flex_alt_and_sender(&batches[0][1]),
        ("Hello", "Test"),
        "character bubble follows the receipt"
    );
}
