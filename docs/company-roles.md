# Task Tree, Roles & Verification

Polaris starts every task in a single **assistant** conversation and scales into a multi-role command tree only when the work requires it. (For the original pre-implementation brainstorm—including the elastic command tree and asynchronous supervision concepts—see the [archived initial design draft](supervisor-agent-design.md).)

## Roles

- **`assistant`**: Root of the command tree. Owns the user's goal and final delivery. Uses the planning model and can handle simple work directly (read, edit, run commands) or delegate sub-tasks.
- **`tech_director`**: Owns a subsystem that requires planning. Can work directly or delegate further.
- **`executor`**: Uses a worker model to execute concrete, well-scoped instructions and reports blockers when information is missing.
- **`quality_gate`**: Independent semantic reviewer created when accumulated operations require verification beyond deterministic receipts.

Every runtime member has its own UUID, parent link, instructions, and status. Multiple members may share a role; hierarchy depth and team size emerge dynamically from delegation.

## Delegation, Parallelism & Merging

- A parent role can read, edit, run commands, report progress, delegate, or submit completion. Deterministic sequential operations may be batched in one decision (up to 8 actions); each runs in order with its own receipt, stopping on failure or a new user message.
- Each delegated child runs in an isolated copy of the workspace with branch-local criteria and checks runnable on its work alone.
- Verified child changes merge serially into the parent workspace. Cross-child checks (`integration_checks`) run on the parent after merging. On conflict or failure, modified child copies are retained and their paths are reported for recovery.
- Starting a root task preserves the selected branch and its index. Polaris uses a detached worktree for a clean Git checkout or concurrent Git work. A lone task in a dirty checkout can work in place with the user's edits.
- Approved changes from an isolated task land on the original branch in completion order. A branch switch, temporary lock or ongoing Git operation defers integration until the checkout is ready. Polaris keeps local edits in place and refuses to overwrite ignored files. A content conflict triggers a new review after resolution.
- Polaris uses the configured Git identity and signing policy. If signing fails, restore access and select **Resume Task**. Polaris can retry Git without another model call, even after a restart. It checks the task checkout's HEAD, changed files and index against the approved revision. If they changed, restore the reviewed version or send a message requesting a new review.
- Multiple top-level tasks can run in parallel in the same directory. Active peer snapshots surface other running or queued tasks so sessions can coordinate ownership and handoff timing before modifying shared files.

### Shared Exploration Before Forking

When at least two fresh children in one `delegate` call share the same role, connection, model, and reasoning effort—and need substantial common workspace research—the parent can provide `shared_context`:

1. The first child explores read-only (`read`, `inspect`) up to the split point while siblings wait.
2. All children in the group fork from that sealed native session (Responses native replay / provider message history, or ACP `session/fork` on Antigravity) and execute their individual branches in parallel.
3. Shared exploration is recorded once in run details; if the provider lacks support, produces no material, or is stopped, siblings fall back cleanly to independent execution.

### Model Selection & Economy Tier

- **Default bindings**: Standard API connections generate a role plan on first auto-selection and persist it per task. Whole-task agent plugins (such as Antigravity) default automatic roles to the primary model without an extra planning call.
- **Explicit overrides**: `delegate.tasks[].model` and `reasoning_effort` select specific models or levels per child; nested children inherit their direct parent's reasoning effort unless explicitly overridden.
- **All-roles lock**: Enabling **Use this model and effort for all roles** on a new task overrides role preferences across assistant, technical directors, executors, QA, and reflection for that task and its follow-up turns without changing global settings.
- **Economy tier (`economy: true`)**: When a parent delegates a new executor with a settled approach, narrow file ownership, and a deterministic check, it can opt into an economy worker model (e.g., Neon → Hydrogen when discovered on the same connection at the same effort). QA continues using its configured model, and verified branch-local checks can be reused during integration without repeating branch investigation.

## Evidence-Driven Verification & Independent QA

Tasks start from plain natural language—there is no separate "chat" vs. "agent" mode. Verification obligations accumulate from actual tool evidence, independent of delivery method (`reply`, `deliver`, `done`):

- **`inspect` / `read`**: Structured read-only tools; require no extra model verification.
- **`replace`**: Replaces one unique exact match and verifies via byte read-back. Payload size (`old + new` UTF-8 bytes) defaults to `replace_kib = 64` KiB.
- **Local documentation threshold (`document_edit_bytes`)**: Within a turn, edits limited to a single Markdown file at the repo root or under `docs/` whose cumulative replacement bytes stay within `document_edit_bytes` (default `4096` bytes; `0` forces QA on all doc edits) and match write receipts pass local verification unless another review obligation applies. Source code, configs, multi-file edits, mode/symlink changes, and `edit` full writes always require independent review.
- **`run`**: Executes a shell command and persists its receipt. `required: true` marks an acceptance check that must pass; it does not lower shell risk. Passing checks can be reused within the same turn while workspace fingerprint, check list, and user request version are unchanged.
- **Independent QA (`quality_gate`)** runs after delegated merges, full writes, opaque shell commands, external side effects, unverified claims, or explicit `review_criteria`. The reviewer compares the requested outcome with what each check actually exercised. It can inspect receipts, expand raw outputs or run verification commands in the subject's workspace. It reports missing work, unsupported claims and unjustified constraints, or approves the result when the evidence covers the request.

All runtime defaults (such as `replace_kib`, `document_edit_bytes`, `child_idle_secs`, `update_drain_secs`) are centralized in [`crates/polaris-core/src/tuning.rs`](../crates/polaris-core/src/tuning.rs).

## Supervision, Interruption & Updates

- Waiting on children never reduces a parent's own tool or execution capability. Active agents expose typed wait reasons (`AgentWaitReason`) and targets so the UI distinguishes waiting on children, QA, peer tasks, or user replies.
- The runtime notifies a parent once if a direct child fails unexpectedly while siblings run, or if a direct child has no activity for `child_idle_secs` (default `90s`). Supervision notices are evidence, not user instructions.
- A finished child stays in a waiting state until its changes merge successfully. Canceling a task stops the entire subtree while retaining any published unmerged recovery copies.
- When an external dependency or missing authorization blocks all remaining essential work, a role can pause cleanly via `blocked`; the user can resume the same task later.
- Closing the desktop window hides Polaris to the background (macOS menu bar / Windows system tray) while keeping `polaris-server` and running tasks alive. Graceful server updates wait up to `update_drain_secs` (default `60s`) for active work, memory maintenance, and autonomous tasks to reach a safe handoff point; on timeout, the existing server stays active and reopens admission.

## Configuration & Providers

Configure connections in **Settings → Models & Accounts**. Built-in API connections ship with the core binary; optional subscription backends are installed as plugins via **Settings → Plugins**. Verified model capabilities and cost metadata live in [`crates/polaris-runtime/src/llm/models/catalog.json`](../crates/polaris-runtime/src/llm/models/catalog.json).

- Credentials are stored in `~/.polaris/credentials/<provider-id>` (or `$POLARIS_HOME/credentials/`), with directory mode `0700` and file mode `0600`.
- Task step, token, duration, and retry limits are unlimited by default and can be configured under **Settings → Execution & Context**.
- Task pages default to the assistant's main conversation; see [Role Conversations](role-conversations.md) for group chat, DMs, and message routing, and [Autonomous Memory System](memory-system.md) for memory lifecycle and controls.
- For ChatGPT subscription setup, see [Sign in with ChatGPT](chatgpt-sign-in.md).

### Antigravity Subscription Plugin

1. Install the official [Antigravity CLI](https://antigravity.google/docs/getting-started/?tab=cli) on the machine running `polaris-server` and verify login with `agy login --status` (or sign in via `agy login`).
2. Build and install `plugins/antigravity-agent` (`./scripts/build-plugins.sh antigravity-agent`), then connect the subscription under **Settings → Models & Accounts**.
3. To switch Google accounts, remove the connection in Polaris and reconnect (disconnecting stops Polaris sessions without logging out the local CLI).

Each role runs in its own [`agy acp`](https://antigravity.google/docs/ide/extensions/acp/) session with Polaris supplying role tools via MCP and managing workspaces, delegation, merging, and QA. Because the CLI manages internal sub-calls, leave per-task token limits empty when using an agent connection (use duration/step limits instead), and leave reflection token limits empty or bind reflection to a connection that supports token budgets. Follow [Antigravity Terms (§5–6)](https://antigravity.google/terms/) and check quota via [`agy usage`](https://antigravity.google/docs/cli/commands/usage/).

### Live Smoke Examples

Two optional examples exercise real API models (and consume API tokens) against isolated temporary databases:

- `cargo run -p polaris-runtime --example configure-company` — reads keys from stdin to configure planner/worker models.
- `cargo run -p polaris-api-models --example company-smoke -- --premature` / `--delegate` — verifies premature-completion rework and dual-executor isolation/merge/QA.
