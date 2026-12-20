# Context Management

Every model session has a single persisted owner for its active context window. Execution steps, user guidance, memory deltas, role chats, and QA submit only newly arrived items—business logs, search cursors, and review records remain separate and are never used to reconstruct prompts. Successful model responses and committed business cursors are saved in the same SQLite transaction; uncommitted input batches remain verbatim across interruptions, and committed batches reload their original response by ID without re-generating.

Default thresholds and timeouts referenced below are defined in [`crates/polaris-core/src/tuning.rs`](../crates/polaris-core/src/tuning.rs).

## Automatic Compaction

Automatic compaction is enabled by default under **Settings → Execution & Context**. Execution history is strictly append-only during normal runs—it is not rewritten when tools finish, turns end, or tasks resume.

- **Triggers**: When a connection publishes model context capacity, compaction triggers proactively once the last reported input + output tokens reach `compact_at_pct` (default `90%`). Without published capacity, compaction triggers on context-length overflow errors (such as OpenAI's [`context_length_exceeded`](https://developers.openai.com/api/docs/guides/agents-api/errors)). Advanced settings also allow setting a serialized UTF-8 byte trigger for the active window.
- **OpenAI Responses remote compaction**: GPT models on Responses connections call `POST /responses/compact` with the exact committed provider replay (original messages, tool outputs, assistant outputs, encrypted reasoning items, model, and cache key—never reconstructed or reordered). The returned `output` replaces the active provider replay verbatim; any trailing pending tool call stays outside compaction and is re-attached afterward. If a gateway does not support `/responses/compact`, Polaris fails explicitly rather than silently switching strategies.
  - References: [OpenAI Compaction](https://developers.openai.com/api/docs/guides/compaction), [Codex Prompting Guide](https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide).
- **Working summary (other models)**: Non-Responses models compact committed old messages into a working summary using the same model (without injecting long-term memory). Oversized inputs chunk on UTF-8 boundaries; every accepted summary must be strictly shorter than its input. Unprocessed tool results and configured recent messages remain verbatim.
- **Safety & limits**: At most one compaction runs per decision; failures preserve the existing window and report the error. Compaction counts toward task usage, cancellation, and time limits. Summaries are historical evidence and never alter goals or replace actual checks.

## Native Tools & Streaming Recovery

- **Transport**: OpenAI Responses nodes prefer WebSocket (`model_connect_secs = 15s`, `model_idle_secs = 300s`), falling back to HTTP SSE when upgrade is unsupported. When the native window and parameters match, WebSocket sends only incremental items plus the previous response ID, rebuilding from the persisted native replay if continuation fails.
- **Tool execution**: Each node exposes role-scoped function definitions (at most one function call per round). Validated tool items can begin executing while streaming continues, returning results via `function_call_output` with the matching `call_id`. Live previews never enter chat history or expose raw reasoning / incomplete arguments.
- **Command deadlines**. The command timeout includes draining stdout and stderr. Polaris records a timeout as a failed tool call (`exit=-2`) with incomplete output, including the last available progress when a stream exceeded the capture limit. The executor can inspect partial changes and decide how to recover. Polaris never reruns the command automatically. A required check still needs a passing result. A program that exits with code `124` keeps its own exit code.
- **Retries & outage recovery**: Transient disconnects, idle timeouts, and recoverable upstream errors before call confirmation retry up to `max_retries` (default `10`), honoring `Retry-After` or exponential backoff from `retry_delay_ms` (`200ms`) with `retry_jitter_pct` (`10%`), falling back to HTTP on the final attempt. Connection outages use a bounded outage wait budget (up to 15 minutes) to probe until connectivity returns, and retry backoff yields immediately when a graceful server update begins draining. Auth errors, insufficient balance, and explicit incomplete responses do not retry.
- **Repetition cutoff**: Sustained degenerate output aborts the stream immediately. Any already-confirmed or cleanly parsed valid call passes normal permission/argument validation and is preserved without automatic replay; otherwise Polaris issues a repair turn (up to `format_repairs = 2` per decision).

## Prompt Cache & Incremental History

- Execution nodes keep a stable Responses cache key across follow-up turns and server restarts.
- **Decoupled physical cache slots**: When a fresh durable execution window activates a valid logical context-tree prefix, Polaris resolves a physical cache slot in `context_cache_slots` keyed strictly by `(provider_protocol, auth_domain, model, effort, config_hash, prefix_hash)` and pins `routed_cache_key` (`polaris:ctx:<slot>`) for that window's provider-facing `prompt_cache_key` while keeping local SQLite `context_state` streams isolated per `(task_id, agent_id)`. Cross-model tasks share logical tree nodes and selection experience without ever sharing a physical `prompt_cache_key`; only provider-reported `cached_input_tokens > 0` counts as an observed cache hit.
- **Cross-task & sub-agent native prefix forking**: `Batch::Fork` supports referencing committed `SharedWindow` checkpoints across tasks with optional logical `prefix_hash` verification. Sealed native discovery windows register warm checkpoints in `context_cache_slots`, and restoring or forking rejects any checkpoint whose source version changed or whose logical `prefix_hash` was invalidated. Direct parent-to-child forking is gated so parents never pre-read shared material on behalf of children and only fork when holding an authorized, clean prefix in the exact same physical domain.
- Original goal, current request, and delegated check requirements stay at the prefix; guidance and recall updates append chronologically.
- Memory updates append only new entries, changed fields, and activated/removed IDs. Recall limit changes, ranking shifts, and file modifications never rewrite accepted history—only explicit deletion, revocation, or disabling recall triggers a clean window rebuild.
- Role chats maintain their own durable cache keys and replays. Run details separate current-turn budget usage from lifetime task totals (input, output, and known cached reads, where cached tokens are a subset of input tokens).

## Independent QA Window Reuse

When independent QA resumes on the same task and subject across turns, it scopes pending evidence to tool outputs produced after the role's last formal public delivery (or the entire unverified span if none exists). QA reuses its role, cache key, and prior history across deliveries, appending only the new review scope and allowing long receipts to be expanded on demand by ID.

## Finite Task Budgets & Reservation Ledger

Task token, step, duration, and retry limits are unlimited by default (**Settings → Execution & Context**). When a total task token budget is configured:

- Every role (assistant, children, QA) reserves against one shared task ledger before sending a provider request, settling against provider-reported usage upon completion.
- Interrupted or unconfirmed requests leave their reservations on the ledger (tracked separately from settled usage—never zeroed out or double-counted as billed cost).
- Under tight budgets, Polaris drops optional memory first, then replaces older re-openable tool bodies with message cursors while keeping the goal, guidance, required checks, and latest observations. It never rewrites committed history or falls back to lossy summaries to bypass remote-compaction budget limits.
- Zero-cost local embedding workers continue serving query vectors under finite token budgets; optional operations with unknown pre-request cost degrade conservatively.
