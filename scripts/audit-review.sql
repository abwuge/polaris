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
-- caches. Also distinguish original command output embedded in the frequently
-- changing execution state from the separate, transactionally committed set.
-- The snapshot measures stored JSON, not cumulative disk write traffic.
WITH controls AS (
    SELECT c.task_id, c.agent_id, r.body IS NOT NULL AS separate,
           coalesce(r.body, json_extract(c.body, '$.review.acceptance_checks')) AS receipts,
           json_extract(c.body, '$.review.outcome.check_results') AS decision_copy
    FROM context_state c LEFT JOIN context_state r
        ON r.task_id = c.task_id AND r.agent_id = c.agent_id AND r.stream = 'acceptance-checks'
    WHERE c.stream = 'execution'
), reviews AS (
    SELECT task_id, substr(stream, 8) AS agent_id,
           json_extract(body, '$.last_verdict[1].check_results') AS cached_copy
    FROM context_state WHERE stream LIKE 'review:%'
)
SELECT count(*) AS roles_with_receipts,
       sum(CASE WHEN NOT separate THEN length(CAST(receipts AS BLOB)) ELSE 0 END)
           AS inline_receipt_bytes,
       sum(CASE WHEN separate THEN length(CAST(receipts AS BLOB)) ELSE 0 END)
           AS separate_receipt_bytes,
       count(*) FILTER (WHERE receipts = decision_copy) AS control_copies,
       count(*) FILTER (WHERE receipts = cached_copy) AS reviewer_copies,
       sum(CASE WHEN receipts = decision_copy THEN length(CAST(receipts AS BLOB)) ELSE 0 END)
           AS control_duplicate_bytes,
       sum(CASE WHEN receipts = cached_copy THEN length(CAST(receipts AS BLOB)) ELSE 0 END)
           AS reviewer_duplicate_bytes
FROM controls LEFT JOIN reviews USING (task_id, agent_id)
WHERE json_array_length(receipts) > 0;

-- For the same end-of-task snapshot, compare decoded event JSON with the
-- exact branch evidence sent to the root reviewer. The source log is untouched.
WITH RECURSIVE branch(task, subject, id) AS (
    SELECT task_id, id, id FROM agent_nodes WHERE role = 'assistant' AND parent_id IS NULL
    UNION
    SELECT a.task_id, b.subject, a.id FROM agent_nodes a JOIN branch b
        ON a.task_id = b.task AND a.parent_id = b.id
), projected AS (
    SELECT e.task_id,
           length(CAST(e.kind_json AS BLOB)) AS before_bytes,
           CASE WHEN b.id IS NOT NULL
                     AND e.kind_type NOT IN ('role_activity', 'quality_review', 'executor_exited')
                     AND NOT (e.agent_id = b.subject AND e.kind_type = 'agent_changed')
                THEN length(CAST(CASE WHEN e.kind_type = 'agent_changed'
                     THEN json_set(e.kind_json, '$.node.instruction', '', '$.node.result', '')
                     ELSE e.kind_json END AS BLOB)) END AS after_bytes
    FROM events e LEFT JOIN branch b ON e.task_id = b.task AND e.agent_id = b.id
)
SELECT substr(task_id, 1, 6) AS task, count(*) AS previous_rows, sum(before_bytes) AS previous_bytes,
       count(after_bytes) AS review_rows, coalesce(sum(after_bytes), 0) AS review_bytes
FROM projected GROUP BY task_id ORDER BY previous_bytes DESC;
