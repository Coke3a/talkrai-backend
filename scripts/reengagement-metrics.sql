-- Read-only re-engagement nudge monitoring (run 1-2 weeks after enabling the nightly cron).
-- Every query is a plain SELECT inside a READ ONLY transaction; nothing here writes.
-- Day boundaries use Asia/Bangkok. Window: sends from the last 14 days; adjust the interval to taste.
BEGIN READ ONLY;

-- 1. Sends per stage: rows created, rows actually delivered, and how many used the static fallback text
--    (the share is the model's rejection/failure rate; high values mean the prompt or validator needs work).
SELECT stage,
 count(*) AS sends,
 count(*) FILTER(WHERE delivered_at IS NOT NULL) AS delivered,
 count(*) FILTER(WHERE used_fallback) AS fallback_sends,
 round(100.0*count(*) FILTER(WHERE used_fallback)/nullif(count(*),0),1) AS fallback_pct
FROM reengagement_sends
WHERE sent_at>=now()-interval '14 days'
GROUP BY stage ORDER BY stage;

-- 2. Reply rate per stage: share of delivered nudges followed by a user message in the same story
--    within 24 hours of delivered_at. Only role='user' messages count; the nudge itself is not one.
SELECT r.stage,
 count(*) AS delivered,
 count(*) FILTER(WHERE EXISTS(
  SELECT 1 FROM messages m
  WHERE m.session_id=r.session_id AND m.role='user'
   AND m.created_at>r.delivered_at AND m.created_at<=r.delivered_at+interval '24 hours'
 )) AS replied_24h,
 round(100.0*count(*) FILTER(WHERE EXISTS(
  SELECT 1 FROM messages m
  WHERE m.session_id=r.session_id AND m.role='user'
   AND m.created_at>r.delivered_at AND m.created_at<=r.delivered_at+interval '24 hours'
 ))/nullif(count(*),0),1) AS replied_24h_pct
FROM reengagement_sends r
WHERE r.delivered_at IS NOT NULL AND r.delivered_at>=now()-interval '14 days'
GROUP BY r.stage ORDER BY r.stage;

-- 3. Block proxy per stage: share of nudged users whose account is now status='inactive' (unfollowed or
--    blocked the OA) with updated_at within 24 hours of the send. A proxy only: any other update to the
--    row in that window that leaves the user inactive is counted too.
SELECT r.stage,
 count(*) AS sends,
 count(*) FILTER(WHERE u.status='inactive' AND u.updated_at>=r.sent_at AND u.updated_at<=r.sent_at+interval '24 hours') AS inactive_within_24h,
 round(100.0*count(*) FILTER(WHERE u.status='inactive' AND u.updated_at>=r.sent_at AND u.updated_at<=r.sent_at+interval '24 hours')/nullif(count(*),0),1) AS inactive_within_24h_pct
FROM reengagement_sends r JOIN users u ON u.id=r.user_id
WHERE r.sent_at>=now()-interval '14 days'
GROUP BY r.stage ORDER BY r.stage;

-- 4. Comeback gift per stage: nudges that carried a gift, gifts claimed (bonus_granted_at set by the
--    first LINE turn within comeback_claim_hours), claim rate, and the matching credit_grants rows
--    (grant_kind='comeback', period_key = the send id) as a cross-check that the two counts agree.
SELECT r.stage,
 count(*) FILTER(WHERE r.bonus_credits>0) AS gift_offers,
 count(*) FILTER(WHERE r.bonus_credits>0 AND r.bonus_granted_at IS NOT NULL) AS gift_claims,
 round(100.0*count(*) FILTER(WHERE r.bonus_credits>0 AND r.bonus_granted_at IS NOT NULL)/nullif(count(*) FILTER(WHERE r.bonus_credits>0),0),1) AS claim_pct,
 count(g.period_key) AS comeback_grant_rows,
 coalesce(sum(g.amount),0) AS credits_granted
FROM reengagement_sends r
LEFT JOIN credit_grants g ON g.user_id=r.user_id AND g.grant_kind='comeback' AND g.period_key=r.id::text
WHERE r.sent_at>=now()-interval '14 days'
GROUP BY r.stage ORDER BY r.stage;

-- 5. Daily volume (Bangkok send date) by stage, to spot a stalled cron or a quota-capped night.
SELECT sent_on,stage,count(*) AS sends
FROM reengagement_sends
WHERE sent_on>=(now() AT TIME ZONE 'Asia/Bangkok')::date-14
GROUP BY sent_on,stage ORDER BY sent_on DESC,stage;

ROLLBACK;
