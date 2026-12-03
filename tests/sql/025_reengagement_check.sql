-- Behavioural checks for migration 025 (comeback gift claimed inside admit_turn). Runs in one transaction and rolls back.
-- Fixed UUIDs: users ...251 (LINE gift), ...252 (web turn), ...253 (expired offer), ...254 (turn in progress),
-- ...255 (two live offers); character ...25c1, scene ...2551, stories ...25a1-...25a5, sends ...25f1-...25f4 (one per
-- user, same suffix) plus ...25f5/...25f6 for user ...255.
BEGIN;

INSERT INTO users(id,line_user_id,display_name,terms_accepted_at,account_status,last_check_in_on) VALUES
('00000000-0000-0000-0000-000000000251','Ureeng1','R1',now(),'active',NULL),
('00000000-0000-0000-0000-000000000252','Ureeng2','R2',now(),'active',(now() AT TIME ZONE 'Asia/Bangkok')::date),
('00000000-0000-0000-0000-000000000253','Ureeng3','R3',now(),'active',(now() AT TIME ZONE 'Asia/Bangkok')::date),
('00000000-0000-0000-0000-000000000254','Ureeng4','R4',now(),'active',(now() AT TIME ZONE 'Asia/Bangkok')::date),
('00000000-0000-0000-0000-000000000255','Ureeng5','R5',now(),'active',(now() AT TIME ZONE 'Asia/Bangkok')::date);
INSERT INTO credit_balances(user_id,balance) VALUES
('00000000-0000-0000-0000-000000000251',0),
('00000000-0000-0000-0000-000000000252',10),
('00000000-0000-0000-0000-000000000253',10),
('00000000-0000-0000-0000-000000000254',10),
('00000000-0000-0000-0000-000000000255',0);
INSERT INTO app_config(key,value) VALUES('daily_checkin_weekly_credits','1,1,1,1,1,1,1') ON CONFLICT DO NOTHING;
INSERT INTO characters(id,name,personality,speaking_style,background,system_prompt)
VALUES('00000000-0000-0000-0000-0000000025c1','Char','p','s','b','sp');
INSERT INTO scenes(id,character_id,name,location,time_of_day,atmosphere,situation_prompt,opening_narrator,opening_dialogue)
VALUES('00000000-0000-0000-0000-000000002551','00000000-0000-0000-0000-0000000025c1','S1','l','day','a','sp','n','d');
INSERT INTO roleplay_sessions(id,user_id,character_id,scene_id,interaction_channel,status) VALUES
('00000000-0000-0000-0000-0000000025a1','00000000-0000-0000-0000-000000000251','00000000-0000-0000-0000-0000000025c1','00000000-0000-0000-0000-000000002551','line','active'),
('00000000-0000-0000-0000-0000000025a2','00000000-0000-0000-0000-000000000252','00000000-0000-0000-0000-0000000025c1','00000000-0000-0000-0000-000000002551','web','active'),
('00000000-0000-0000-0000-0000000025a3','00000000-0000-0000-0000-000000000253','00000000-0000-0000-0000-0000000025c1','00000000-0000-0000-0000-000000002551','line','active'),
('00000000-0000-0000-0000-0000000025a4','00000000-0000-0000-0000-000000000254','00000000-0000-0000-0000-0000000025c1','00000000-0000-0000-0000-000000002551','line','active'),
('00000000-0000-0000-0000-0000000025a5','00000000-0000-0000-0000-000000000255','00000000-0000-0000-0000-0000000025c1','00000000-0000-0000-0000-000000002551','line','active');
INSERT INTO reengagement_sends(id,user_id,session_id,stage,sent_on,sent_at,delivered_at,bonus_credits) VALUES
('00000000-0000-0000-0000-0000000025f1','00000000-0000-0000-0000-000000000251','00000000-0000-0000-0000-0000000025a1',1,(now() AT TIME ZONE 'Asia/Bangkok')::date,now()-interval '1 hour',now()-interval '1 hour',8),
('00000000-0000-0000-0000-0000000025f2','00000000-0000-0000-0000-000000000252','00000000-0000-0000-0000-0000000025a2',1,(now() AT TIME ZONE 'Asia/Bangkok')::date,now()-interval '1 hour',now()-interval '1 hour',8),
('00000000-0000-0000-0000-0000000025f3','00000000-0000-0000-0000-000000000253','00000000-0000-0000-0000-0000000025a3',3,(now() AT TIME ZONE 'Asia/Bangkok')::date-2,now()-interval '49 hours',now()-interval '49 hours',8),
('00000000-0000-0000-0000-0000000025f4','00000000-0000-0000-0000-000000000254','00000000-0000-0000-0000-0000000025a4',7,(now() AT TIME ZONE 'Asia/Bangkok')::date,now()-interval '1 hour',now()-interval '1 hour',8),
('00000000-0000-0000-0000-0000000025f5','00000000-0000-0000-0000-000000000255','00000000-0000-0000-0000-0000000025a5',1,(now() AT TIME ZONE 'Asia/Bangkok')::date-2,now()-interval '47 hours',now()-interval '47 hours',8),
('00000000-0000-0000-0000-0000000025f6','00000000-0000-0000-0000-000000000255','00000000-0000-0000-0000-0000000025a5',3,(now() AT TIME ZONE 'Asia/Bangkok')::date,now()-interval '1 hour',now()-interval '1 hour',8);
-- User 4's story already has a reply in flight.
INSERT INTO jobs(session_id,user_id,line_user_id,user_message,origin,kind,status)
VALUES('00000000-0000-0000-0000-0000000025a4','00000000-0000-0000-0000-000000000254','Ureeng4','busy','line','turn','pending');

-- 1. A LINE turn claims the delivered gift on top of the daily check-in.
DO $$ DECLARE r jsonb; daily integer; BEGIN
 r:=admit_turn('00000000-0000-0000-0000-000000000251','00000000-0000-0000-0000-0000000025a1','line','turn','line:g1','{"content":"hi","reply_token":"t"}');
 ASSERT r->>'status'='pending', '1: LINE turn should be pending, got '||r::text;
 SELECT amount INTO daily FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000251' AND grant_kind='daily';
 ASSERT (SELECT balance FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000251')=0+daily+8, '1: balance should be 0 + daily + 8';
 ASSERT (SELECT reserved FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000251')=2, '1: reserved should be 2';
 ASSERT (SELECT bonus_granted_at FROM reengagement_sends WHERE id='00000000-0000-0000-0000-0000000025f1') IS NOT NULL, '1: send should be marked granted';
 ASSERT EXISTS(SELECT 1 FROM credit_transactions WHERE user_id='00000000-0000-0000-0000-000000000251' AND type='bonus' AND amount=8 AND description='ของขวัญต้อนรับกลับ'), '1: comeback transaction missing';
END $$;

-- 2. The job records what was granted; available_after is the spendable balance before this turn's reservation
--    (reserved was 0 before the turn, so it equals the balance).
DO $$ DECLARE g jsonb; BEGIN
 SELECT grants INTO g FROM jobs WHERE user_id='00000000-0000-0000-0000-000000000251' AND request_key='line:g1';
 ASSERT g->>'comeback'='8', '2: grants.comeback should be 8, got '||coalesce(g::text,'null');
 ASSERT (g->>'available_after')::int=(SELECT balance FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000251'), '2: available_after should be the balance before the reservation, got '||g::text;
 ASSERT (g->>'daily')::int=(SELECT amount FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000251' AND grant_kind='daily') AND g->>'streak'='1', '2: grants.daily/streak wrong, got '||g::text;
END $$;

-- 3. After that turn settles, the next LINE turn grants nothing more.
UPDATE jobs SET status='completed' WHERE request_key='line:g1';
DO $$ DECLARE r jsonb; BEGIN
 r:=admit_turn('00000000-0000-0000-0000-000000000251','00000000-0000-0000-0000-0000000025a1','line','turn','line:g2','{"content":"again","reply_token":"t"}');
 ASSERT r->>'status'='pending', '3: second LINE turn should be pending, got '||r::text;
 ASSERT (SELECT count(*) FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000251' AND grant_kind='comeback')=1, '3: exactly one comeback grant';
 ASSERT (SELECT balance FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000251')=(SELECT amount FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000251' AND grant_kind='daily')+8, '3: balance must not change';
 ASSERT (SELECT grants FROM jobs WHERE user_id='00000000-0000-0000-0000-000000000251' AND request_key='line:g2') IS NULL, '3: second turn should record no grants';
END $$;

-- 4. A web turn never claims the gift.
DO $$ DECLARE r jsonb; BEGIN
 r:=admit_turn('00000000-0000-0000-0000-000000000252','00000000-0000-0000-0000-0000000025a2','web','turn','g4','{"content":"hi","expected_version":0}');
 ASSERT r->>'status'='pending', '4: web turn should be pending, got '||r::text;
 ASSERT (SELECT balance FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000252')=10, '4: web turn must not add credits';
 ASSERT (SELECT bonus_granted_at FROM reengagement_sends WHERE id='00000000-0000-0000-0000-0000000025f2') IS NULL, '4: offer must stay unclaimed';
 ASSERT NOT EXISTS(SELECT 1 FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000252' AND grant_kind='comeback'), '4: no comeback grant';
 ASSERT (SELECT grants FROM jobs WHERE user_id='00000000-0000-0000-0000-000000000252' AND request_key='g4') IS NULL, '4: no grants recorded';
END $$;

-- 5. An offer delivered 49 h ago (claim window 48 h) has expired.
DO $$ DECLARE r jsonb; BEGIN
 r:=admit_turn('00000000-0000-0000-0000-000000000253','00000000-0000-0000-0000-0000000025a3','line','turn','line:g5','{"content":"hi","reply_token":"t"}');
 ASSERT r->>'status'='pending', '5: LINE turn should be pending, got '||r::text;
 ASSERT (SELECT balance FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000253')=10, '5: expired offer must not add credits';
 ASSERT (SELECT bonus_granted_at FROM reengagement_sends WHERE id='00000000-0000-0000-0000-0000000025f3') IS NULL, '5: expired offer must stay unclaimed';
 ASSERT NOT EXISTS(SELECT 1 FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000253' AND grant_kind='comeback'), '5: no comeback grant';
END $$;

-- 6. A turn rejected as TURN_IN_PROGRESS claims nothing.
DO $$ DECLARE r jsonb; BEGIN
 r:=admit_turn('00000000-0000-0000-0000-000000000254','00000000-0000-0000-0000-0000000025a4','line','turn','line:g6','{"content":"hi","reply_token":"t"}');
 ASSERT r->>'error'='TURN_IN_PROGRESS', '6: should be TURN_IN_PROGRESS, got '||r::text;
 ASSERT (SELECT balance||'/'||reserved FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000254')='10/0', '6: rejected turn must not change credits';
 ASSERT (SELECT bonus_granted_at FROM reengagement_sends WHERE id='00000000-0000-0000-0000-0000000025f4') IS NULL, '6: offer must stay unclaimed';
 ASSERT NOT EXISTS(SELECT 1 FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000254' AND grant_kind='comeback'), '6: no comeback grant';
END $$;

-- 7. Two live offers (stage 1 still inside its window when stage 3 arrives): two consecutive LINE turns claim only one,
--    because comeback_cooldown_days blocks a second gift.
DO $$ DECLARE r jsonb; BEGIN
 r:=admit_turn('00000000-0000-0000-0000-000000000255','00000000-0000-0000-0000-0000000025a5','line','turn','line:g7a','{"content":"hi","reply_token":"t"}');
 ASSERT r->>'status'='pending', '7: first LINE turn should be pending, got '||r::text;
 UPDATE jobs SET status='completed' WHERE user_id='00000000-0000-0000-0000-000000000255' AND request_key='line:g7a';
 r:=admit_turn('00000000-0000-0000-0000-000000000255','00000000-0000-0000-0000-0000000025a5','line','turn','line:g7b','{"content":"again","reply_token":"t"}');
 ASSERT r->>'status'='pending', '7: second LINE turn should be pending, got '||r::text;
 ASSERT (SELECT count(*) FROM credit_grants WHERE user_id='00000000-0000-0000-0000-000000000255' AND grant_kind='comeback')=1, '7: exactly one comeback grant';
 ASSERT (SELECT balance FROM credit_balances WHERE user_id='00000000-0000-0000-0000-000000000255')=8, '7: balance should be 0 + 8 once';
 ASSERT (SELECT bonus_granted_at FROM reengagement_sends WHERE id='00000000-0000-0000-0000-0000000025f6') IS NOT NULL, '7: newest offer should be the one claimed';
 ASSERT (SELECT bonus_granted_at FROM reengagement_sends WHERE id='00000000-0000-0000-0000-0000000025f5') IS NULL, '7: older offer must stay unclaimed';
 ASSERT (SELECT grants FROM jobs WHERE user_id='00000000-0000-0000-0000-000000000255' AND request_key='line:g7b') IS NULL, '7: second turn should record no grants';
END $$;

-- 8. Schema version and seeded configuration.
DO $$ BEGIN
 ASSERT talkrai_schema_version()=25, '8: schema version should be 25';
 ASSERT (SELECT count(*) FROM app_config WHERE key IN ('reengagement_cooldown_hours','reengagement_quota_reserve','comeback_bonus_credits','comeback_bonus_below_credits','comeback_claim_hours','comeback_cooldown_days'))=6, '8: six config keys should be seeded';
END $$;

ROLLBACK;
