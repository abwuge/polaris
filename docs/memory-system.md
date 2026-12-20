# Autonomous Memory System

Polaris treats memory as **traceable historical evidence**. Extraction, revision, conflict resolution, consolidation, and archiving run autonomously without approval queues—while keeping inspection, editing, undo, restoration, pause, and per-task opt-out available at any time. Current user goals, acceptance criteria, and live tool observations always take precedence over historical memory.

Core types and settings live in [`crates/polaris-core/src/memory.rs`](../crates/polaris-core/src/memory.rs). The runtime handles admission, scoping, budgeting, versioning, and audit receipts; query encoding and local embedding inference are implemented by plugins.

## Authority Boundaries

| Information | Authoritative source |
|---|---|
| Active goal, user guidance, executed steps | Current role conversation & persisted execution context |
| Source code, configs, deployment & task state | Live workspace, environment, and task table |
| Specific tool output, check receipt, past message | Original task messages, events, and receipts (with task ID & timestamp) |
| User preferences, design decisions, causal lessons, source navigation clues | Versioned long-term memory with applicability conditions and witness quotes |
| Prior investigation on the same topic | Historical public sources, content SHA-256 hashes, and memory revisions |

## Decision-Time Recall

- Initial and routine turns retrieve relevant memory for the current request, scoped by workspace, role permissions, expiry, and revision validity.
- When an active role receives a new check result, complete file read, or delegation receipt that shifts its decision context, Polaris can re-check for newly relevant candidate memories using the same permission scope.
- As the assistant prepares to deliver verified changes, it and the independent reviewer can recall public corrections that followed a previous delivery in the same project. The link to that delivery works without an embedding provider or matching keywords. A correction can inform a default within its scope. The current request and permissions still govern what the assistant may do.
- When a local embedding encoder is available, a completed in-scope file read can also trigger a sanitized local-only recall check before the next decision (no extra LLM call, no replacement of tool receipts, and no arbitrary command output indexing).
- If new candidates surface mid-plan, planned-but-unexecuted side effects return to the main model for re-evaluation; already executed actions are never rolled back.
- Once a memory enters a role's active window, subsequent turns append only deltas (edits, reactivations, removals) rather than rewriting the accepted prompt prefix.

## Tool Observations, Publications & Role Handoff

Structured reads, inspections, commands, and conversation lookups produce reusable investigation records while the original task retains raw receipts:

- **File references** carry path, SHA-256 hash, and exact byte range; **message references** carry task ID, message ID, content hash, and range; **memory references** carry ID and revision.
- Ordinary requests do not inject historical tool outputs automatically—history retrieval activates on explicit `recall`, `conversation.find_activity` / `conversation.read`, or user-referenced sessions.
- **`publications` & `trace_publication`**: Roles can read a task's public deliveries in reverse chronological order via `conversation.read` (`view: "publications"`), inspect the public tool intents behind a report via `conversation_trace_publication`, and open a specific receipt via `view: "observation"` using exact UTF-8 byte cursors.
- **`ancestor_sources`**: Delegated children receive matching paths, intents, and cursors explored by ancestors within the same task (without raw command output or sibling leakage), and can query `conversation_ancestor_sources` on demand.
- Every reuse re-verifies source visibility, permissions, opt-out status, and file hashes—historical commands are never re-executed automatically.

## Evidence, Reflection & Maintenance

- **Authorship** comes from the stored task and its owner. For a direct request, the initial statement contains the user's text. For onboarding and new tasks from card replies, only the explicit user note qualifies. Patrol dossiers remain with the executing task. Delegated goals supply context only. Tool observations and QA receipts can still support operational lessons.
- **Evidence capture** retains the task ID, source kind, content hash and truncation flags. Text can be stored verbatim. A complete first statement that matches the goal appears once in the reflection request with its evidence ID. Private role DMs stay outside shared reflection.
- **Inline checkpoints & background queue**: When an execution role reports progress or completes a required check—and shares its model binding with reflection without a separate reflection budget—it may attach a `memory_reflection` payload on its next normal action. Referenced sources are marked consumed; any remaining evidence is processed asynchronously after the task completes.
- **Typed entries & witness verification**: New memories must specify a purpose (`user_preference`, `design_decision`, `causal_lesson`, or `source_navigation`) and cite eligible evidence. The store verifies witness quotes directly against raw sources, marks first-time causal recommendations as tentative, and suppresses overlapping duplicate rewrites within the same SQLite transaction.
- **Transactional recovery & budgeting**: Proposals, source links, witness spans, and cursors commit atomically in SQLite. Interrupted jobs resume on server restart; transient failures back off exponentially. Optional per-output and daily UTC token budgets reserve before dispatch and settle against provider-reported usage.

## Memory Strength, Decay & Archiving

Every memory is versioned and auditable. **Strength** (resistance to automatic overwrite/archiving) is distinct from **confidence** (trustworthiness of the claim) and is computed locally on demand without extra LLM calls. Shared decay math lives in [`crates/polaris-runtime/src/adaptive.rs`](../crates/polaris-runtime/src/adaptive.rs) and memory policy in [`crates/polaris-runtime/src/memory/adaptation.rs`](../crates/polaris-runtime/src/memory/adaptation.rs):

- **Base resistance (`B`)**: Starts from purpose (`user_preference` `2.5`, manual decision `2.0`, `design_decision` `1.4`, `source_navigation` `0.8`, other `1.0`), scaled by `0.6 + 0.4 × confidence` (× `0.3` if conflicted, × `0.55` if tentative/inferred, floor `0.2`).
- **Independent reinforcement**: Counts distinct supporting tasks and explicit "correct" feedback (`n`), setting `R = 1 − 1 / max(1, n)`. Initial resistance is `B × (1 + R / 2)`, and both dual-clock half-lives scale by `firmness × (1 + 0.6 × R)` (floor `1.0`). Routine recalls and maintenance checks do not extend half-life.
- **Dual-clock decay & negative feedback erosion**: Without fresh support, strength decays along two weighted clocks — same-scope subsequent memory-enabled tasks (`Δtasks`) and elapsed calendar days (`Δdays`) — plus cross-task `"inapplicable"` feedback erosion:
  - Combined halvings: `w × (Δtasks / H_tasks) + (1 − w) × (Δdays / H_days)`, calibrated by purpose (`user_preference`: `45 tasks / 180d`, `w = 70%`; `design_decision`: `40 tasks / 150d`, `w = 75%`; `causal_lesson`/default: `35 tasks / 120d`, `w = 75%`; `source_navigation`: `20 tasks / 60d`, `w = 85%`).
  - Cross-task negative feedback: Each distinct memory-enabled task marking the current claim revision `"inapplicable"` multiplies strength by `(1 − erosion_pct / 100)` (default `0.75^k`); repeated marks in the same task count once, and rewriting the claim resets prior-claim feedback.
  - Dormancy protection & auto-archive: Active, non-inferred `user_preference` records with `Δtasks = 0` and `inapplicable = 0` hold a dormancy floor (default `0.35`) so idle projects do not archive standing preferences purely from calendar time. Otherwise, when strength drops below the archive threshold (default `0.08`), idle maintenance auto-archives the entry (preserving full text and version history for restoration) unless maintenance is paused.
- **Revision threshold & runtime tuning**: Automatic updates require newer verifiable evidence (weights: explicit long-term user correction `5.0`, other durable user evidence `1.25`, QA result `1.1`, tool observation `0.85`; counter-evidence half-lives default to `730d` for corrections and `90d` otherwise). Total supporting weight must exceed current resistance `+ 0.1` to revise or `+ 0.3` to supersede/archive. Isolated one-off exceptions do not overturn standing rules. All dual-clock half-lives, activity weights, dormancy floor, erosion rate, archive threshold, and challenge half-lives are configurable immediately via the `decay` group in [`crates/polaris-core/src/tuning.rs`](../crates/polaris-core/src/tuning.rs).

## Idle Consolidation

When a workspace is idle with no pending reflection jobs, Polaris pairs recently updated memories with related peers via shared sources, existing links, lexical similarity, and embeddings. Each pair is tracked by its exact revision tuple so unchanged pairs are never re-evaluated. Consolidation may link related records, merge duplicates, mark supersession, flag technical conflicts, or propose tentative cross-task generalizations—always preserving original evidence and undo history.

## Recall Scoping, Budgeting & Receipts

- **Tree-first navigation & associative activation**: Once cross-session recall history establishes valid nodes in `context_tree_nodes`, subsequent tasks navigate the logical context tree first (deterministic index + label/summary/role scoring, escalating to an optional independent lightweight `memory.router` model only on genuinely ambiguous competing branches with summary-only inputs). High-confidence tree paths materialize ordered `(memory_id, version)` references directly—narrowing evaluation to the navigated path, its 1-hop `memory_links` semantic neighbors, standing chat corrections, and prior active items instead of scanning the full corpus—while novel or low-confidence turns fall back to supplemental lexical/semantic retrieval and record new hits in `dynamic_additions`.
- **Self-growing logical tree & exact invalidation**: Tree nodes live in `context_tree_nodes` / `context_tree_refs` and reference only `(memory_id, memory_version)` without duplicating fact text; navigation summaries update only when `membership_hash` changes. Idle maintenance (`dream_once` / `evolve_context_tree`) asynchronously promotes high-reuse cross-session common prefixes (strictly separating same-session repeats from cross-session tasks), grows topic/role child branches without duplicating parent refs, merges redundant siblings, and demotes negatively rated branches with stability hysteresis. Any memory edit, supersession, archive, deletion, or expiry transactionally invalidates only affected tree nodes, their descendants, and linked physical cache slots while preserving unrelated sibling branches.
- **Matching**: Automatic recall combines lexical and semantic matching (whole-word matching for English identifiers; cross-workspace global memories require explicit topical overlap or strong semantic signal). Recall thresholds and calibration parameters live in [`crates/polaris-core/src/tuning.rs`](../crates/polaris-core/src/tuning.rs).
- **Context & token budgeting**: Optional memory materials are sized against the connection's declared context window, remaining task token budget, serialized input size, and recent actual usage. Under tight task budgets, optional memory is dropped first before trimming earlier re-openable tool bodies or failing with a clear estimate.
- **Receipts & feedback**: Every recall writes a compact usage receipt recording selected revisions, read ranges, candidate rankings, agent/turn/model/protocol/connection metadata, traversed `tree_path`, `decision_source`, `dynamic_additions`, `prompt_cache_key`, provider-reported `observed_input_tokens` / `observed_cached_tokens` (never fabricated when omitted), sources, and exclusion counts. Users can mark receipts as **correct**, **not applicable** (scoped to that task and role), or **incorrect** (marks the current version `conflict` and lowers confidence).

## Local Embeddings Plugin & Remote Embeddings

Optional local vector inference is provided by [`plugins/local-memory-embeddings`](../plugins/local-memory-embeddings/):

- Uses FastEmbed `7.1.0` (ONNX Runtime CPU, 2 inference threads) with [`intfloat/multilingual-e5-small`](https://huggingface.co/intfloat/multilingual-e5-small) pinned to revision `614241f622f53c4eeff9890bdc4f31cfecc418b3` (`query:` / `passage:` prefixes, mean pooling + L2 normalization, 384 dims, 512-token window with tokenizer-verified chunking).
- Model files (~487 MB) are verified against `model-manifest.json` (SHA-256 + byte size) and cached under `<data-dir>/plugin-data/local-memory-embeddings/models/multilingual-e5-small/614241f622f53c4eeff9890bdc4f31cfecc418b3/`. Downloads support resumable range requests and optional `HF_ENDPOINT`, or you can point the plugin to a pre-verified local directory for fully offline inference.
- Float32 vectors are stored in SQLite and scanned directly after scope filtering—no external vector database is needed. Changing model/chunking strategy creates a separate index space automatically.
- **Remote embeddings**: Built into the core as an opt-in provider supporting OpenAI-compatible `/embeddings` endpoints using existing provider credentials. Embedding choice affects vector generation only; autonomous reflection still uses the configured LLM.

## User Controls

The Memory UI supports filtering by project and status, inspecting relation graphs, viewing raw source evidence and version history, editing, archiving, restoring, undoing changes, pausing maintenance globally, and opting individual tasks out of memory.

## Testing & Benchmarking

Core workspace tests (`cargo test --workspace --locked`) cover the full memory lifecycle with deterministic mocks without consuming API quota. Optional live and benchmark runners use isolated temporary databases:

```sh
# Optional live LLM smoke test (consumes API tokens; writes only to a temp DB)
cargo run --release --locked -p polaris-api-models --example memory-smoke

# Offline local embedding & SQLite scan benchmark (writes only to target/memory-bench/bench.db)
cargo build --release --locked -p polaris-runtime --example memory_bench
cargo build --release --locked --manifest-path plugins/local-memory-embeddings/Cargo.toml
POLARIS_MEMORY_PLUGIN="$PWD/target/release/polaris-local-memory-embeddings" \
POLARIS_MEMORY_SPACE=multilingual-e5-small-window-weighted-v2 \
POLARIS_MEMORY_PLUGIN_CONFIG='{"model-dir":""}' \
target/release/examples/memory_bench
```
