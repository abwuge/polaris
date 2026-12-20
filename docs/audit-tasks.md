# Parallel Task Auditing

For model behavior, first-pass QA and post-approval wait time, see [Evaluating models on project work](model-evaluation.md).

`scripts/audit-batch.py` summarizes explicitly specified tasks and their descendant sub-tasks. It reads only the local SQLite database and optional sampling files—it does not invoke models, modify settings, or export chat bodies, tool output, commands, file paths, or account details.

```sh
python3 scripts/audit-batch.py --model gemini-4-neon \
  --task one=00000000-0000-4000-8000-000000000001 \
  --task two=00000000-0000-4000-8000-000000000002 \
  --out ./task-audit.json
```

Replace the example UUIDs with real task IDs. By default the script reads `~/.polaris/polaris.db` (override with `--data-dir`) and refuses to overwrite an existing `--out` file. Run its unit tests with `python3 -B scripts/test_audit_batch.py`.

## Reported Metrics

- **Timing**: Measured from server task creation to terminal state, partitioned by active concurrency so overlapping tasks are not summed as wall-clock time. Tool duration comes from persisted execution receipts; remaining time includes scheduling, retries, and model requests rather than provider latency alone.
- **Token usage**: Summed strictly from persisted non-zero role usage events. `input_tokens` already includes cached input reads (never add cached tokens on top); deltas may reflect cache writes and do not represent unique text, uploaded bytes, or peak context size. Missing provider receipts remain null rather than zero. Periodic UI progress snapshots are cumulative, not additional consumption.
- **QA & coordination**: A role's draft completion claim is distinct from a QA verdict. Authenticated project messages, recipient plugin cursor advances, and delivery completion are tracked separately—plugin receipt does not prove a model read or adopted a message, and multiple reads of a file do not imply identical byte ranges.
- **System resources (`--resources`)**: Merge overlapping host samples collected via:
  ```sh
  python3 scripts/audit-resources.py --normalized --seconds 180 --interval 2 --out ./resources.jsonl
  ```
  Reports CPU, memory footprint, and I/O for `polaris-server`, its child processes, and attributable WebKit processes. This reflects host-level overhead rather than per-task cost, may miss short-lived processes, and does not measure SSD wear. `--normalized` strips raw PIDs, spawn counts, command lines, and paths, storing only counters and per-sample anonymous process indices.
- **Protocol observation (`--observer-dir`)** uses one optional directory per task label containing `events.ndjson` from `scripts/audit-task.mjs`. The subscription record must identify the requested task. The observer records each event sequence number once, including when a refreshed snapshot overlaps live updates. Progress records from snapshots and live updates contain cumulative usage for that task. Use the latest totals even if the event window covers only part of the task. Without observer data, drop rates and binding checks are omitted.

## Auditing Retries Only

To audit a single retry attempt, record each root task's last event sequence number before retrying and save a manifest with unique `slot` and `task_id` values:

```json
[{"slot":"one","task_id":"00000000-0000-4000-8000-000000000001","baseline_event_seq":278}]
```

```sh
python3 scripts/audit-batch.py --model gemini-4-neon \
  --attempt-manifest ./retry-manifest.json --out ./attempt-audit.json
```

Optional `--observer-log ./live.ndjson` accepts matching sanitized per-slot observations (`retry_sent`, `retry_ack`, event sequences, and cumulative progress). Timing starts at `retry_ack` when present, otherwise at the first new database event; tool and delivery receipts are filtered by timestamp, and progress frames are excluded from token sums.

Because child tasks have independent event sequences, retry mode tracks only the manifest's listed roots without guessing child boundaries. Absence of new events does not mean an old run re-succeeded. Task status, topic catalogs, and prior message delivery states are capture-time snapshots (pre-existing messages are listed separately). Capture the audit immediately after the retry finishes—later turns on the same task are not automatically bounded by an earlier manifest. Quota reservation ledgers and memory jobs lack shared event watermarks and are not mixed into retry totals.
