# Evaluating models on project work

Use the next useful deliverable in the real workspace. Pick one question that could change a default, such as whether a model uses a returned byte offset, recovers from a failing check, or hands a bounded task to an appropriate worker. Decide how to verify the deliverable before starting. If an existing run answers the question, use it.

In Polaris, open **Run Details → Task model usage**. Each row groups receipts by model, role, connection and effort. Expand the receipt count to see individual settlements. Opening a partial history loads older metering records in pages of up to 128, without loading past conversations. The header shows coverage until the task history is complete. If a page fails, retry from the panel. The totals above the panel can also include child conversations.

## Start with recorded work

From the project root, run the read-only report with Python 3.11 or newer.

```sh
python3 scripts/audit-models.py
python3 scripts/audit-models.py --workspace "$PWD" --since 2026-12-01 --json
python3 scripts/audit-models.py --task "$TASK_ID" --task "$NEXT_TASK_ID" --json
```

The report opens a single read-only SQLite snapshot under `POLARIS_HOME` or `~/.polaris`. Use `--data-dir` for another local installation. Dates refer to task creation in UTC. Explicit IDs can span projects. The numbered cases follow the supplied order and repeated IDs count once. The report omits identifiers, paths, prompts, chat text, tool arguments, errors and credentials. Model IDs, connection protocol names and effort names remain visible.

Look at these fields together.

| Question | Evidence | Interpretation |
| --- | --- | --- |
| Which model ran? | Role activity, exact model ID, connection alias and selected effort | A usage receipt takes precedence over the node assignment in effect at settlement, then a matching saved plan. Connection numbers are local to a snapshot. Each deleted connection with a recorded ID gets its own `retired#N` alias. Conflicting or missing evidence stays mixed or unresolved. |
| What did the user wait for? | Case `from_creation_s`, median elapsed seconds and finished root seconds | Case times start at task creation and include admission and pauses. They show the first root tool receipt, first approval and first root success reached before another request. The sum of completed root attempts excludes idle gaps. Parallel roles can overlap. |
| Was the result acceptable? | First verdict per reviewed task and role, rejected reviews, final task status | An unreviewed task has no first verdict. Inspect the change, checks and subsequent corrections. A passing review can miss an error. |
| Where did time go after approval? | Explicit case `post_approval` | Wall time runs from the first passing root review to the first recorded root success. It includes Git waits, pauses and retries. Later instructions mark the interval as changed. Missing endpoints give no interval. |
| What did it cost? | Known uncached input, cached input, input without cache details and output | Input includes cache reads. Sum the three input categories once. Missing receipts stay unknown. A native agent can settle many actions in a single usage event. Prices and billing rules depend on the connection. |
| What merits investigation? | Same-path read sequences, inspection followed by reads, failed tools, timeouts and rechecks | A file may need multiple ranges. A failing command may be a deliberate test. Verify representative receipts before changing guidance. |

For mixed attempts the JSON field `usage_breakdown` separates settlements. A later model switch cannot assign earlier costs to a new connection of the same name. The selected effort describes the host request. A provider may handle that setting internally.

For a halted task, check `integration_wait`. A root role can exit with a failure after a passing review while Git needs attention. The report distinguishes manual and automatic retries. `first_pass_to_queue_s` covers the interval from the first passing verdict until the pending integration was recorded. It can include additional work and excludes time spent waiting in the queue. The report omits the interval when another request intervenes.

Role totals include reviewers. Task-specific memory extraction appears separately under `reflections` and in each case's `reflection`. Count confirmed usage only, including any reported on an incomplete response. Reservations, missing receipts, timeouts and first progress are separate signals. Check the time sample count before comparing medians. A reused agent session can still miss the provider's cache. Global idle maintenance is outside the task scope.

Independent child conversations have their own scope. Use [Parallel Task Auditing](audit-tasks.md) to include owned tasks and separate concurrent time. The latest matching executor checkpoint can identify a native agent or API transport and prompt preset. It cannot reconstruct earlier presets or prove what the provider cached.

## Check how a model used its tools

For specific tasks, add `--decisions`. This opt-in analysis reads local executor history, including literal search results, to compare search positions with the file ranges actually read. It emits counts per actor, without the text, paths or IDs.

```sh
python3 scripts/audit-models.py --task "$TASK_ID" --decisions --json
```

- Compare `covers_hit` with `reads_of_located_files`. A read can cover a search result while starting earlier for context. `starts_at_hit` counts exact starts. Only consecutive reads after the search are included, and the path must match. An older run without byte positions has no such samples.
- `starts_at_next_offset` counts exact continuations among consecutive successful same-file reads after a partial page. Other positions can be intentional. `split_utf8` counts reads rejected at a UTF-8 boundary.
- `replace_conflicts` counts host rejections among `replacements`. Check `rereads_after_conflict` and `immediate_replace_retries` for the next operation on that same path. A new match can be correct without a read. Check the actual result before changing guidance.
- `shared_context_requests` and `economy_requests` describe planner requests. Check the actual worker bindings, reviews and usage separately. A mixed history cannot establish which model made each decision.
- `tool_to_recall_ms` measures wall time from the final public receipt of each decision to the next recall record. A grouped lookup contributes one sample after its last executed item. Explicit memory lookups advance the timeline without a public tool sample. The report requires a single actor in that role, exact receipt IDs in execution order, strictly ordered timestamps, one initial recall and one further record per decision. A missing or ambiguous match excludes that actor’s timing. The median, nearest-rank p95, maximum, total and count over one second help distinguish repeated delays from one long pause. This interval can include scheduling, catalog queries or other host work. It does not measure total model time or prove a cause.
- `read_bytes` measures file bytes returned. One request can read multiple ranges. Sizes and tool counts alone cannot establish provider usage or latency.
- `probes` covers workspace overviews, lists, searches and reads. `probe_errors` counts explicit error receipts. For file reads, compare `probe_partial_reads` with `probe_reads` and `probe_overlapping_bytes` with `probe_read_bytes`. The latter pair uses UTF-8 positions within each workspace and file. Reading a position three times counts two repeats. These positions can contain revised text. A repeat can also provide useful context for a new question. The actor count spans its task, while each guidance segment starts with empty ranges.
- `read_plans` counts decisions containing only file reads. Compare `grouped_read_plans` with this count, then `recorded_read_ranges` with `read_ranges_requested`. A failure or intervention may prevent later ranges from running. `grouped_read_ranges_executed` includes failed attempts. Mixed plans and histories without plan metadata contribute to `reads` only. Two consecutive reads need not belong to one decision. The same fields with `inspect` or `probe` in place of `read` count grouped inspections and same-workspace probes. Only executed items have their own receipts. A read may cover a hit from any search in the preceding inspection group.

## Compare model guidance across tasks

With `--decisions`, look for **Host guidance** or JSON `guidance_groups`. Each group lists the input case numbers, the number of executed steps and observable choices. Use the same work type, role, connection, exact model, requested effort and transport for a comparison. Inspect the task's outcome and cost separately. Earlier operations without a recorded profile stay outside these groups.

Polaris records the choice once at the first executed operation and again if the selection changes. The marker stays in local executor history. The transport distinguishes native agents, API functions and JSON plans. The preset identifies the selected family. Scope `model` means an exact hint, `family` the family's general hint and `shared` no supplemental hint. The revision is a short digest of that hint alone. It omits the shared instructions, tool schemas and user input. A recorded selection cannot prove how an external agent applied it.

When a model or hint changes mid-task, the next segment starts a fresh sequence of observations. A read in the new segment cannot earn a search hit from the preceding segment. The case still has one task-level outcome. Compare results on similar work and keep a change only when its targeted behavior improves without a new failure.

## Observe without repeating work

The application can run an ordinary task while the observer attaches. Node.js 22 or newer is required. Keep the local log outside the checkout. It includes task IDs for matching to the database.

```sh
node scripts/audit-task.mjs --watch "$TASK_ID" --out "$RUN_DIR/case1/events.ndjson"
python3 scripts/audit-batch.py --task "case1=$TASK_ID" --model "$MODEL_ID" --observer-dir "$RUN_DIR"
```

The observer subscribes once and records each event sequence number once across snapshots and live updates. A late attachment can miss early events outside the snapshot. Check `not_captured_count`. The initial snapshot includes the task's cumulative usage, even for a finished task. Use the latest progress record for totals. A timeout ends observation and leaves the task running. Reattach with a fresh output path, or read the final report after the task settles. A paused integration can succeed later.

To evaluate a new model, select it on the next authorized task in Polaris. The CLI also accepts a **new task** with a goal file, or a **new message** with `--task` and `--goal-file`. Both can spend quota and change files. Use the observer above for existing work.

```sh
node scripts/audit-task.mjs --workspace "$PWD" --goal-file "$GOAL_FILE" \
  --provider "$CONNECTION_ID" --model "$MODEL_ID" --effort "$EFFORT" \
  --all-roles false --memory true --out "$RUN_DIR/case2/events.ndjson"
```

Set `--all-roles false` to exercise the usual reviewer and delegation choices. Pinning all roles is useful when checking a connection's end-to-end support. The submission helper defaults to all roles pinned, high effort and memory off. Specify the intended values explicitly. The task's authority and review criteria stay the same across models. Keep local edits, credentials, signing requirements and tool restrictions in scope.

## Turn evidence into a prompt change

1. Record the model ID, provider protocol, effort, transport, effective profile, task family and acceptance check. Keep direct and autonomous work separate.
2. Identify an observable decision. For example, after a literal search, did the next read start at the returned `@byte` offset? Did a replacement use a unique anchor? Did a model retry an irreversible operation after a timeout?
3. Locate the cause. Missing cursors, duplicate receipts and Git coordination failures belong in the runtime. Reserve model-specific hints for behavior a prompt can influence. An external agent retains its native session and execution policy.
4. Try one small change. **Settings → Runtime → Per-model prompt profiles** applies an exact model override. **Auto** chooses by family and protocol. **Generic** keeps the shared contract. In code, use the scoped guidance in [prompt.rs](../crates/polaris-runtime/src/executor/prompt.rs). Keep tool schemas, user instructions, role permissions, memory scope and independent acceptance checks intact.
5. Check the next comparable real task. A restored checkpoint can retain its prior preset. Confirm the current binding and watch the specific decision, new failures and cost. Compare similar tasks and similar cache conditions. A single task per model supports a case study. Ranking models or estimating causal savings requires comparable work.

### Examples of testable guidance

These hypotheses came from individual project tasks. Check them again when a model version, effort, connection or host changes.

| Model | Decision to inspect on the next relevant task | Acceptance signal |
| --- | --- | --- |
| GPT-6.3 Astra | Scope a source search and handle a blocked operation | A short targeted read follows the search. Blocked signing preserves verified work and requests authorization. |
| GPT-6.2 Sol | Locate an input missing in a concurrent checkout | The model checks the checkout and the dependency once before trying more paths. It groups short independent reads when the transport allows. |
| Gemini 4 Neon | Continue a paged UTF-8 read | The next offset belongs to that file. Inspect and receipt cursors remain separate. |
| Gemini 4 Hydrogen | Read several files or encounter a missing project dependency | Returned offsets guide reads. A prerequisite changes before the same failing check is attempted again. |
| Claude Sonnet 5.5 | Summarize activity triggered by a project change | The report distinguishes the trigger from completed work and uses workspace-relative paths. |
| Claude Opus 5.5 | Edit repeated or recently changed text | A unique match or a fresh read resolves the conflict before the file changes. |

Use `also` for up to three additional independent lookups with `read`, `inspect` or `autonomous_probe_workspace`. The host splits 8 KiB of content across the items. Each retains its own cursor and receipt. A probe group shares one workspace and can mix list, search and read. Request an overview separately. The first failure stops the group. Keep dependent lookups sequential. When comparing tool frequency, distinguish one provider turn with four ranges from four turns. In an active agent callback, identical workspace policy, foreground status and long-term task data appear once alongside the ordered lookups. If an item fails or this state changes, replies retain each original. The scripted regressions below measure serialized request and callback bytes. Actual token use comes from provider receipts.

For a controlled regression, replay the relevant decision locally with scripted model replies. These checks exercise actual role and receipt handling without new paid work.

```sh
python3 -m unittest discover -s scripts -p 'test_audit*.py'
node --test scripts/test_audit_task.mjs
cargo test --locked -p polaris-runtime --lib executor::prompt
cargo test --locked -p polaris-runtime --lib llm::models::selection
cargo test --locked -p polaris-runtime --test company read_ranges:: -- --nocapture
cargo test --locked -p polaris-runtime --lib live_probe_group_fits -- --nocapture
```
