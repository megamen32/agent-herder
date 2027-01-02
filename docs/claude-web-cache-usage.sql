-- Offline evidence query; see claude-web-cache-usage.md for inputs and interpretation.
-- Retain account, thread and call keys only inside this statement.
WITH
bounds AS (
    SELECT 1000 * strftime('%s', @from) AS lo, 1000 * strftime('%s', @until) AS hi
),
source AS MATERIALIZED (
    SELECT CAST(readfile(@usage) AS TEXT) AS data
),
threads AS MATERIALIZED (
    SELECT a.key AS account_key, t.key AS thread_key, t.value AS data,
           json_extract(t.value, '$.from') <= lo
             AND json_extract(t.value, '$.through') >= hi AS covered
    FROM source, json_each(source.data, '$.accounts') a,
         json_each(a.value, '$.threads') t, bounds
),
calls AS MATERIALIZED (
    SELECT account_key, thread_key, c.key AS call_key, t.covered,
           json_extract(c.value, '$.at') AS at,
           json_extract(c.value, '$.model') AS model,
           json_extract(c.value, '$.tokens[0]') AS fresh,
           json_extract(c.value, '$.tokens[1]') AS output,
           json_extract(c.value, '$.tokens[2]') AS hit,
           json_extract(c.value, '$.tokens[3]') AS written
    FROM threads t, json_each(t.data, '$.calls') c
    WHERE at >= (SELECT lo FROM bounds) AND at < (SELECT hi FROM bounds)
),
ordered AS (
    SELECT *,
           count(*) OVER (PARTITION BY account_key, thread_key, at) AS same_time
    FROM calls WHERE covered
),
pairs AS (
    SELECT *,
           lead(at) OVER w AS next_at,
           lead(same_time) OVER w AS next_same_time,
           lead(model) OVER w AS next_model,
           lead(fresh) OVER w AS next_fresh,
           lead(hit) OVER w AS next_hit,
           lead(written) OVER w AS next_written,
           hit + written AS prefix
    FROM ordered
    WINDOW w AS (PARTITION BY account_key, thread_key ORDER BY at, call_key)
),
gap_bands(lo_min, hi_min) AS (VALUES (0,5),(5,30),(30,60),(60,120),(120,NULL)),
-- Anthropic Messages API reference rates per million tokens, checked 2027-01-02.
-- For each warming scenario, assume every write is billed at that scenario's TTL.
prices(model, input_rate, output_rate, read_rate, write_5m, write_1h) AS (
    VALUES ('claude-opus-5-6',4.0,20.0,0.2,5.0,8.0),
           ('claude-sonnet-5-6',2.0,10.0,0.1,2.5,4.0)
),
scenarios(scenario, trigger_min, expiry_min, protected_until_min) AS (
    VALUES ('warm 5m',4,5,9), ('warm 1h',55,60,115),
           ('compact 27m / read',27,NULL,NULL), ('compact 27m / fresh',27,NULL,NULL)
),
spend AS (
    SELECT p.model, s.scenario,
           sum(fresh*input_rate + output*output_rate + hit*read_rate
                 + written*CASE WHEN scenario='warm 5m' THEN write_5m ELSE write_1h END) / 1e6 AS usd
    FROM ordered o JOIN prices p USING (model) CROSS JOIN scenarios s
    GROUP BY p.model, s.scenario
),
-- Count attempted actions, even if the next observed call is absent, uses another
-- model, or comes too late for one warm to help. Require room to observe a return
-- for the whole benefit horizon (for compaction, use 115 min, also capping returns).
attempts AS (
    SELECT p.*, s.scenario, s.expiry_min, s.protected_until_min, input_rate, read_rate,
           CASE WHEN scenario='warm 5m' THEN write_5m ELSE write_1h END AS write_rate,
           (next_at - at) / 60000.0 AS gap_min
    FROM pairs p JOIN prices USING (model) CROSS JOIN scenarios s CROSS JOIN bounds
    WHERE same_time=1 AND prefix>0
      AND at + 60000 * coalesce(protected_until_min, 115) <= hi
      AND (next_at IS NULL OR next_at - at > 60000 * trigger_min)
),
potential AS (
    SELECT *,
           CASE WHEN next_same_time=1 AND model=next_model
                    AND gap_min >= expiry_min AND gap_min < protected_until_min
                THEN max(prefix-next_hit, 0) ELSE 0 END AS warm_room,
           CASE WHEN next_same_time=1 AND model=next_model AND gap_min < 115
                THEN prefix ELSE 0 END AS compact_room
    FROM attempts
),
deltas AS (
    SELECT model, scenario, count(*) AS attempts, sum(next_at IS NULL) AS no_next_call,
           sum(CASE
                 WHEN expiry_min IS NOT NULL AND warm_room>0 THEN
                   min(warm_room,next_written)*(write_rate-read_rate)
                   + min(max(warm_room-next_written,0),next_fresh)*(input_rate-read_rate)
                 WHEN expiry_min IS NULL AND compact_room>0 THEN
                   min(compact_room,next_written)*write_rate
                   + min(max(compact_room-next_written,0),next_fresh)*input_rate
                   + min(max(compact_room-next_written-next_fresh,0),next_hit)*read_rate
                 ELSE 0 END) / 1e6 AS gross,
           sum(prefix * CASE WHEN scenario='compact 27m / fresh'
                             THEN input_rate ELSE read_rate END) / 1e6 AS action_input
    FROM potential
    GROUP BY model, scenario
),
report AS (
    SELECT 'coverage' AS section, model, 'calls / fully covered' AS band,
           count(*) AS n, sum(covered IS 1) AS covered_or_hits,
           NULL AS cached_token_pct, NULL AS no_next_call, NULL AS gross_usd,
           NULL AS action_input_usd, NULL AS net_before_other_costs_usd, NULL AS net_pct_of_recorded_spend
    FROM calls GROUP BY model HAVING count(*)>=100
    UNION ALL
    SELECT 'gap', model, printf('%d–%s min', b.lo_min, coalesce(b.hi_min, '∞')),
           count(*), sum(next_hit>0),
           round(100.0 * sum(next_hit) / nullif(sum(next_hit + next_fresh + next_written),0), 1),
           NULL, NULL, NULL, NULL, NULL
    FROM pairs CROSS JOIN gap_bands b
    WHERE same_time=1 AND next_same_time=1 AND next_model=model
      AND next_at-at >= b.lo_min*60000
      AND (b.hi_min IS NULL OR next_at-at < b.hi_min*60000)
    GROUP BY model, b.lo_min HAVING count(*)>=30
    UNION ALL
    SELECT 'replay', model, scenario, attempts, NULL, NULL, no_next_call,
           round(gross,2), round(action_input,2), round(gross-action_input,2),
           round(100.0*(gross-action_input)/nullif(usd,0),2)
    FROM deltas JOIN spend USING (model,scenario) WHERE attempts>=30
)
SELECT * FROM report ORDER BY section, model, band;
