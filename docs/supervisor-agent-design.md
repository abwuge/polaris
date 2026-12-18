# Polaris: Initial Design Draft (Archived)

> [!NOTE]
> **Historical document.** This summarizes the original pre-implementation brainstorm for Polaris. Specific numbers, probabilities, and phase plans were unverified hypotheses, and the runtime has since evolved significantly. For current architecture and behavior, see [Task Tree, Roles & Verification](company-roles.md) and [Autonomous Memory System](memory-system.md). The verbatim original Chinese draft remains in Git history.

## 1. Problem Statement

Single-agent coding loops degrade systematically on long-horizon tasks:

- **Goal drift / goal forgetting**: Intermediate tool outputs, logs, and file dumps crowd out the user's original objective.
- **Scope creep**: While fixing bug A, an unconstrained agent spots bug B and wanders off-task.
- **Premature completion**: Without external verification, an agent can declare success despite broken checks or partial edits.

## 2. Core Metaphor: An Elite Agency

Instead of a single monolithic agent or a flat "social" multi-agent chatroom, the draft modeled Polaris after an engineering agency hired by the user:

- The user is the **client / owner**—never forced into micromanagement, yet able to observe, interrupt, or take over at any time.
- Work flows through a clear **responsibility chain**: goal ownership, technical decomposition, execution, and independent quality acceptance—each with a narrow, unpolluted context window.

### §2.6 Pipelined & Speculative Execution

Rather than blocking an executor after every single tool call for synchronous LLM approval, the draft proposed asynchronous supervision:

- Executors advance continuously while lightweight checks and supervisors monitor in parallel.
- Only when drift, anomalies, or milestone boundaries occur does supervision intervene, redirect, or roll back via checkpoints.

## 3. Role Separation & §8.10 Elastic Topology

The draft explored both a simplified single-supervisor model (V1) and fine-grained separation (V2: PM / Goal Guardian, Telemetry, Analyzer, Tech Director, QA, Executor), leading to the key topology insight in **§8.10**:

- **Elastic command tree**: Simple tasks stay flat (a single root node). Complex tasks dynamically split into sub-managers and parallel executors, then merge results back up the tree—scaling emerges from the work rather than fixed org charts.
- **Flat observability & independent QA**: Verification and monitoring remain decoupled from execution so executors never grade their own homework.
- **Workspace isolation**: Parallel executors operate in isolated copies with scoped file ownership and explicit conflict handling on merge, analogous to short-lived Git branches.

## 4. Post-Hoc Learning (Archivist Concept)

A separate post-task learning loop was proposed to avoid polluting execution context with meta-reflection:

- Extract reusable lessons, preferences, and failure modes *after* actions produce real evidence.
- Store structured, retrievable long-term knowledge and feed only relevant context into future tasks.
- *(In current Polaris, this evolved into the evidence-backed [Autonomous Memory System](memory-system.md) with inline checkpoints, background reflection, decay resistance, and idle consolidation.)*

## 5. User Controllability & Permissions

- **Observability**: Live activity streams, role-tree inspection, and post-mortem auditability.
- **Controllability**: Users can steer, override, or pause at any point—with explicit guardrails so autonomy remains accountable.
- **Least-privilege boundaries**: Separate read/write/shell authority per role and isolate concurrent workers physically rather than relying solely on prompt instructions.

## 6. Key Influences

- **Multi-agent orchestration**: MetaGPT, ChatDev, AutoGen, CrewAI.
- **Long-term agent memory**: MemGPT / Letta, Reflexion, Voyager.
- **Sandboxing & verification**: Branch-isolated execution and evidence-based acceptance gates.
