# Polaris

> [!CAUTION]
> This project is vibe-coded and has not been manually audited. It is an exploratory project focused on long-term agent memory—not recommended for everyday use yet, though concept discussions are welcome.

Polaris is an AI agent workspace built around autonomous long-term memory, on-demand multi-role execution, and evidence-backed verification.

## Why Polaris

- **Autonomous, traceable long-term memory** — Memory is maintained as versioned historical evidence rather than a static prompt blob. Polaris extracts, updates, reconciles conflicts, and retrieves relevant context automatically without approval queues, while still letting you inspect, edit, undo, or opt out per task. Current goals and live observations always take precedence.
- **On-demand multi-role delegation** — Start in a single assistant conversation; spawn technical directors and isolated parallel executors only when a task warrants it. Parallel workers can share initial exploration before forking and merge verified changes back cleanly.
- **Evidence-driven verification** — Runs deterministic checks based on actual tool evidence and invokes independent QA for complex, delegated, or high-risk changes.
- **Opt-in autonomous assistance** — Background patrol cycles surface questions, interactive HTML previews, topics, and verified work in Launchpad (`Orbit`, `Dock`, or `Tray`), with bounded pacing, daily budgets, and safe Git revert.
- **Lean core, modular plugins** — Built-in API models and remote embeddings keep the core small. Optional plugins in [`plugins/`](plugins/) add subscription backends, local memory embeddings, artifact previews, localization, and WebRTC remote access.

## Getting Started

> You probably found this project through an AI. Since that's the case, why not let AI teach you how to use it?

If you want to build or run it yourself, point your AI at this repository, [`AGENTS.md`](AGENTS.md), and [`docs/`](docs/)—everything from building the app (`Rust 1.88+` and `Node.js`) to configuring models and plugins is documented in the tree.

## Docs

- [Autonomous Memory System](docs/memory-system.md)
- [Autonomous Assistance & Launchpad](docs/autonomous-assistance.md)
- [Task Tree, Roles & Verification](docs/company-roles.md)
- [Role Conversations & Message Routing](docs/role-conversations.md)
- [Context Management](docs/context-management.md)
- [Sign in with ChatGPT](docs/chatgpt-sign-in.md)
- [Remote Access (WebRTC P2P)](docs/p2p-tunnel.md)
- [Cloudflare Pages Deployment](docs/cloudflare-pages.md)
- [Evaluating Models on Project Work](docs/model-evaluation.md)
- [Parallel Task Auditing](docs/audit-tasks.md)
- [Initial Design Draft (Archived)](docs/supervisor-agent-design.md)

## Contributing

Pull requests are welcome. Before opening a PR, read [`AGENTS.md`](AGENTS.md) for repository conventions, compatibility rules, and the full local verification commands enforced by CI.

By submitting a pull request, you agree that your contributions are licensed under the repository's [AGPL-3.0-only](LICENSE) license.

## License

Polaris, its plugin SDK, and the first-party plugins in this repository are licensed under [AGPL-3.0-only](LICENSE). Third-party dependencies remain under their respective licenses.
