-- sqlite3 -header -readonly ~/.polaris/polaris.db < scripts/audit-review.sql
-- Compare one root review and one follow-up at the end of each transcript.
-- These are serialized message bytes fetched for Rust decoding. They exclude
-- delivery metadata, SQLite page traffic and any model or provider accounting.
WITH messages AS MATERIALIZED (
    SELECT m.task_id, m.kind, m.sender_type, m.private,
           length(CAST(m.body AS BLOB)) AS bytes,
           m.sender_role = a.id OR EXISTS (
               SELECT 1 FROM chat_recipients r
               WHERE r.message_id = m.id AND r.role = a.id
           ) AS visible
    FROM agent_nodes a JOIN chat_messages m ON m.task_id = a.task_id
    WHERE a.role = 'assistant' AND a.parent_id IS NULL
)
SELECT substr(task_id, 1, 6) AS task,
       count(*) AS previous_rows,
       sum(bytes) AS previous_bytes,
       count(*) FILTER (WHERE visible AND private = 0 AND
           (sender_type IN ('user', 'conversation') OR kind = 'handoff')) AS review_rows,
       sum(CASE WHEN visible AND private = 0 AND
           (sender_type IN ('user', 'conversation') OR kind = 'handoff')
           THEN bytes ELSE 0 END) AS review_bytes,
       sum(CASE WHEN visible AND (sender_type = 'user' OR kind = 'delivery')
           THEN bytes ELSE 0 END) AS followup_bytes
FROM messages
GROUP BY task_id
ORDER BY previous_bytes DESC;

-- Count byte-identical copies of current check bodies in the two decision
-- caches. The original executor receipt must remain available for recovery.
WITH controls AS (
    SELECT task_id, agent_id,
           json_extract(body, '$.review.acceptance_checks') AS receipts,
           json_extract(body, '$.review.outcome.check_results') AS decision_copy
    FROM context_state WHERE stream = 'execution'
), reviews AS (
    SELECT task_id, substr(stream, 8) AS agent_id,
           json_extract(body, '$.last_verdict[1].check_results') AS cached_copy
    FROM context_state WHERE stream LIKE 'review:%'
)
SELECT count(*) AS roles_with_receipts,
       count(*) FILTER (WHERE receipts = decision_copy) AS control_copies,
       count(*) FILTER (WHERE receipts = cached_copy) AS reviewer_copies,
       sum(CASE WHEN receipts = decision_copy THEN length(CAST(receipts AS BLOB)) ELSE 0 END)
           AS control_duplicate_bytes,
       sum(CASE WHEN receipts = cached_copy THEN length(CAST(receipts AS BLOB)) ELSE 0 END)
           AS reviewer_duplicate_bytes
FROM controls LEFT JOIN reviews USING (task_id, agent_id)
WHERE json_array_length(receipts) > 0;
