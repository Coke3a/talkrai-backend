-- Re-engagement nudges: one row per nudge sent (at most one per user per sent_on day), the comeback gift
-- a nudge may carry, and jobs.grants recording what a turn granted so LINE delivery can show a receipt.
-- A LINE turn claims an unclaimed gift delivered within comeback_claim_hours inside admit_turn, after all
-- validation and the daily check-in, before the reservation; the credit_grants key makes the claim once-only.
CREATE TABLE reengagement_sends (
 id uuid PRIMARY KEY DEFAULT gen_random_uuid(), user_id uuid NOT NULL REFERENCES users(id), session_id uuid NOT NULL REFERENCES roleplay_sessions(id),
 stage smallint NOT NULL CHECK(stage IN (1,3,7)), sent_on date NOT NULL, sent_at timestamptz NOT NULL DEFAULT now(), delivered_at timestamptz,
 used_fallback boolean NOT NULL DEFAULT false, bonus_credits integer NOT NULL DEFAULT 0 CHECK(bonus_credits>=0), bonus_granted_at timestamptz,
 message_id uuid REFERENCES messages(id), UNIQUE(user_id,sent_on)
);
CREATE INDEX reengagement_sends_user_delivered ON reengagement_sends(user_id,delivered_at DESC);
ALTER TABLE reengagement_sends ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON reengagement_sends FROM PUBLIC;
DO $$ BEGIN
 IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname='anon') THEN REVOKE ALL ON reengagement_sends FROM anon; END IF;
 IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname='authenticated') THEN REVOKE ALL ON reengagement_sends FROM authenticated; END IF;
 IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname='service_role') THEN GRANT ALL ON reengagement_sends TO service_role; END IF;
END $$;

ALTER TABLE jobs ADD COLUMN grants jsonb;

CREATE OR REPLACE FUNCTION admit_turn(p_user uuid,p_session uuid,p_origin text,p_kind text,p_key text,p jsonb) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE s roleplay_sessions; u users; old jobs; busy_origin text; j uuid; today date:=(now() AT TIME ZONE 'Asia/Bangkok')::date; streak integer; amount integer; curve integer[]; added integer; daily_added integer:=0; comeback integer:=0; rs reengagement_sends; available_after integer;
BEGIN
 IF p_kind<>'turn' THEN RETURN jsonb_build_object('error','VALIDATION_ERROR'); END IF;
 SELECT * INTO u FROM users WHERE id=p_user FOR UPDATE;
 IF NOT FOUND OR u.account_status<>'active' THEN RETURN jsonb_build_object('error','ACCOUNT_SUSPENDED'); END IF;
 SELECT * INTO old FROM jobs WHERE user_id=p_user AND request_key=p_key;
 IF FOUND THEN
  IF (old.request_payload-'reply_token')<>(p-'reply_token') OR old.session_id<>p_session OR old.kind<>p_kind OR old.origin<>p_origin THEN RETURN jsonb_build_object('error','IDEMPOTENCY_MISMATCH'); END IF;
  RETURN jsonb_build_object('id',old.id,'status',old.status,'kind',old.kind,'session_id',old.session_id,'result',old.result,'error',old.failed_reason);
 END IF;
 IF (SELECT count(*) FROM jobs WHERE user_id=p_user AND created_at>now()-interval '1 minute')>=30 THEN RETURN jsonb_build_object('error','RATE_LIMITED'); END IF;
 SELECT * INTO s FROM roleplay_sessions WHERE id=p_session AND user_id=p_user FOR UPDATE;
 IF NOT FOUND THEN RETURN jsonb_build_object('error','NOT_FOUND'); END IF;
 IF s.status<>'active' THEN RETURN jsonb_build_object('error','STORY_ENDED'); END IF;
 IF NOT EXISTS(SELECT 1 FROM scenes sc JOIN characters c ON c.id=sc.character_id WHERE sc.id=s.scene_id AND sc.is_active AND c.is_active) THEN RETURN jsonb_build_object('error','SCENE_UNAVAILABLE'); END IF;
 IF u.terms_accepted_at IS NULL THEN RETURN jsonb_build_object('error','TERMS_REQUIRED'); END IF;
 -- One reply at a time per story; other stories of the same user run concurrently.
 SELECT origin INTO busy_origin FROM jobs WHERE session_id=p_session AND mode='roleplay_message' AND status IN('pending','processing') LIMIT 1;
 IF FOUND THEN RETURN jsonb_build_object('error',CASE WHEN busy_origin=p_origin THEN 'TURN_IN_PROGRESS' ELSE 'TURN_IN_PROGRESS_ELSEWHERE' END); END IF;
 -- Fairness: at most 3 in-flight replies per user so one user cannot hold the shared worker pool.
 IF (SELECT count(*) FROM jobs WHERE user_id=p_user AND mode='roleplay_message' AND status IN('pending','processing'))>=3 THEN RETURN jsonb_build_object('error','RATE_LIMITED'); END IF;
 IF p_origin='web' AND s.context_version<>(p->>'expected_version')::bigint THEN RETURN jsonb_build_object('error','STALE_VERSION'); END IF;
 IF length(btrim(p->>'content')) NOT BETWEEN 1 AND 4000 THEN RETURN jsonb_build_object('error','VALIDATION_ERROR'); END IF;
 IF u.last_check_in_on IS DISTINCT FROM today THEN
  streak:=CASE WHEN u.last_check_in_on=today-1 THEN u.check_in_streak+1 ELSE 1 END;
  SELECT string_to_array(value,',')::integer[] INTO curve FROM app_config WHERE key='daily_checkin_weekly_credits';
  IF array_length(curve,1)<>7 OR curve IS NULL THEN RAISE EXCEPTION 'Invalid daily grant configuration'; END IF;
  amount:=curve[((streak-1)%7)+1];
  INSERT INTO credit_grants(user_id,grant_kind,period_key,amount) VALUES(p_user,'daily',today::text,amount) ON CONFLICT DO NOTHING;
  GET DIAGNOSTICS added=ROW_COUNT;
  IF added=1 THEN
   UPDATE users SET check_in_streak=streak,longest_streak=greatest(longest_streak,streak),last_check_in_on=today WHERE id=p_user;
   UPDATE credit_balances SET balance=balance+amount,updated_at=now() WHERE user_id=p_user;
   IF amount>0 THEN INSERT INTO credit_transactions(user_id,type,amount,balance_after,description) SELECT p_user,'bonus',amount,balance,'Daily check-in' FROM credit_balances WHERE user_id=p_user; END IF;
   daily_added:=amount;
  END IF;
 END IF;
 -- Comeback gift: only a LINE turn claims it (the nudge was a LINE message); credit_grants keyed by the send id keeps it once-only.
 IF p_origin='line' THEN
  SELECT * INTO rs FROM reengagement_sends WHERE user_id=p_user AND bonus_credits>0 AND bonus_granted_at IS NULL AND delivered_at IS NOT NULL AND delivered_at>now()-make_interval(hours=>coalesce((SELECT value::int FROM app_config WHERE key='comeback_claim_hours'),48)) AND NOT EXISTS(SELECT 1 FROM credit_grants g WHERE g.user_id=p_user AND g.grant_kind='comeback' AND g.created_at>now()-make_interval(days=>coalesce((SELECT value::int FROM app_config WHERE key='comeback_cooldown_days'),7))) ORDER BY delivered_at DESC LIMIT 1 FOR UPDATE;
  IF FOUND THEN
   INSERT INTO credit_grants(user_id,grant_kind,period_key,amount) VALUES(p_user,'comeback',rs.id::text,rs.bonus_credits) ON CONFLICT DO NOTHING;
   GET DIAGNOSTICS added=ROW_COUNT;
   IF added=1 THEN
    UPDATE credit_balances SET balance=balance+rs.bonus_credits,updated_at=now() WHERE user_id=p_user;
    INSERT INTO credit_transactions(user_id,type,amount,balance_after,description) SELECT p_user,'bonus',rs.bonus_credits,balance,'ของขวัญต้อนรับกลับ' FROM credit_balances WHERE user_id=p_user;
    UPDATE reengagement_sends SET bonus_granted_at=now() WHERE id=rs.id;
    comeback:=rs.bonus_credits;
   END IF;
  END IF;
 END IF;
 -- Spendable balance after gifts and before this turn's reservation, shown on the LINE receipt.
 SELECT balance-reserved INTO available_after FROM credit_balances WHERE user_id=p_user;
 UPDATE credit_balances SET reserved=reserved+2 WHERE user_id=p_user AND balance-reserved>=2;
 IF NOT FOUND THEN RETURN jsonb_build_object('error','INSUFFICIENT_CREDITS'); END IF;
 INSERT INTO jobs(session_id,user_id,line_user_id,user_message,origin,kind,request_key,request_payload,context_version,checkpoint,target_message_id,reservation,reply_token,grants)
 VALUES(p_session,p_user,CASE WHEN p_origin='line' THEN u.line_user_id END,coalesce(p->>'content',''),p_origin,p_kind,p_key,p,s.context_version,to_jsonb(s),NULL,2,p->>'reply_token',CASE WHEN daily_added>0 OR comeback>0 THEN jsonb_build_object('daily',daily_added,'streak',streak,'comeback',comeback,'available_after',available_after) END) RETURNING id INTO j;
 RETURN jsonb_build_object('id',j,'status','pending','kind',p_kind,'session_id',p_session,'result',null,'error',null);
END $$;

INSERT INTO app_config(key,value) VALUES('reengagement_cooldown_hours','48'),('reengagement_quota_reserve','80'),('comeback_bonus_credits','8'),('comeback_bonus_below_credits','4'),('comeback_claim_hours','48'),('comeback_cooldown_days','7') ON CONFLICT(key) DO NOTHING;

CREATE OR REPLACE FUNCTION talkrai_schema_version() RETURNS integer LANGUAGE sql STABLE AS $$ SELECT 25 $$;
