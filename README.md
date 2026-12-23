# Polaris

This project is no longer maintained. Issues and pull requests are not monitored.

Polaris was a vibe-coded experiment in autonomous long-term agent memory, built inside a custom AI agent workspace (~240k lines of code across Rust, Svelte, and 8 plugins). After a month of real use, I shut it down. The repository stays online as a postmortem of the architectural bets that failed.

## Why the Project Stopped

### 1. A 230k-line workspace swallowed a 5k-line thesis
Polaris started because existing coding agents lacked good long-term memory. Exploring that inside a custom app meant also maintaining a 74k-line UI, an executor and multi-role runtime, Git worktree coordination, WebRTC P2P, computer use, background patrols, and 7 custom plugin protocols. In practice, over 90% of manual tasks (127 of 139) and 75% of uncached task compute went into fixing Polaris itself instead of other projects. If the actual problem is memory, attach it to existing agents through lifecycle hooks or adapters rather than building another workspace around it.

### 2. Vibe-coding adds patches instead of deleting bad primitives
Rust's type system, ~1,000 tests, `clippy -D warnings`, and explicit simplicity rules in `AGENTS.md` did not stop entropy. When a primitive was wrong, AI patched around it instead of deleting it: synchronous subagent delegation accrued layers of interrupt-and-resume workarounds, and mandatory blocking QA became slow bureaucracy before being ripped out on the final day for a lightweight advisory critique. Meanwhile, dead machinery kept piling up: an auto-calibration subsystem logged 14k+ behavior events without ever applying a change, and 12 of 71 SQLite tables stayed empty. Soft prose rules do not constrain AI-assisted growth; without hard mechanical budgets the agent itself cannot raise, iteration converges on a patch pile.

## What Failed in Long-Term Agent Memory

Polaris built most of the fashionable ideas in agent memory: dual-clock strength decay, witness-verified background reflection, idle consolidation ("dreaming"), a 6k-line self-growing context tree with KV cache slots, and a full management UI (24k lines of Rust, 33 tables, 63 of 149 runtime tuning knobs). Four structural assumptions broke:

### 1. Error logs cannot legislate policy
Polaris's reflection schema required every extracted error lesson to prescribe a future action. When removing an enum variant broke deserialization of old SQLite rows, the log proved only a fact (removing the variant broke old rows). Forced to emit a rule, the model fell back on pretraining habits and saved a policy telling future runs to keep backward compatibility, directly contradicting `AGENTS.md`. Passing project rules into a large reflection prompt does not fix this, because local error context outweighs distant norms. Separate raw observations (`Evidence`) from active policies (`Claims`), and never give automated extractors write authority over user-defined rules.

### 2. Authority and frequency are separate dimensions
Putting explicit user corrections into the same probabilistic retrieval pool as general memories caused them to be dropped routinely when scored against unrelated query terms (nearly 90% of Turn-0 candidate evaluations dropped them). Conversely, stuffing every important rule into a fixed always-on prefix overflows any practical token budget once you accumulate a few dozen rules, and traps revoked rules inside an immutable system prompt. Keep the always-on prefix tiny (a few hundred tokens) and trigger high-authority conditional rules deterministically at the relevant action boundary (matching paths, commands, or concrete tool errors).

### 3. Heavy retrieval and consolidation machinery made recall worse
The 6k-line context tree recorded 0 cache-slot hits (its warm-prefix fork had 0 production callers) and pushed average injection from ~8 items/turn (legacy) and ~3.5 (flat) up to ~20 items/turn. Background reflection burned ~59M tokens across 536 jobs, and 882 idle consolidation passes still left exact duplicate lessons behind. Two deeper limits also surfaced in postmortem review: top-K similarity lookup cannot reliably detect contradictory rules phrased differently (conflict checks need structured condition matching alongside similarity), and near-duplicates are safer to collapse at display time than destructively merge on write.

### 4. The operator of agent memory is the agent, not a human clicking a dashboard
Across ~390 tasks, every table built for human curation (confirmations, challenges, feedback, and manual expiry) stayed at 0 rows despite thousands of lines of UI and a force-directed graph. Once an agent runs dozens or hundreds of tasks, nobody audits memory rows by hand. Human control collapses to three conversational workflows:

- **Accountability**: asking why a rule was missed (`explain` across both retrieval and client-side delivery or truncation, since only the host knows what actually reached the model).
- **Delegated cleanup**: letting a constrained agent organize duplicates and stale entries without permission to overwrite user rules or count its own summaries as independent evidence.
- **Safe batch undo**: reverting a cleanup batch without clobbering manual edits made afterward.

## Reference

Code and design documents remain as-is under [`docs/`](docs/). Licensed under [AGPL-3.0-only](LICENSE).
