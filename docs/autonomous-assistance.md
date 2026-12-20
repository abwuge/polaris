# Autonomous Assistance & Launchpad

Polaris includes an opt-in **Autonomous Assistance** loop that patrols known workspaces during idle periods, surfaces proposals and questions on Launchpad, and learns from user feedback. Core types live in [`crates/polaris-core/src/autonomous.rs`](../crates/polaris-core/src/autonomous.rs), scheduling and persistence in `crates/polaris-runtime/src/autonomous/`, and orchestration in [`crates/polaris-server/src/autonomous.rs`](../crates/polaris-server/src/autonomous.rs).

## Privacy & Safe Defaults

Configure autonomous assistance under **Settings → Autonomous**. Both autonomous execution and host telemetry default to **off**:

- `enabled`: `false` — no background cycles run until enabled.
- `host_telemetry_enabled`: `false` — host usage/battery telemetry is never collected unless explicitly opted in.
- `collaboration_mode`: `auto` (selectable between `auto`, `balanced`, and `preview`). Defaults to `auto`: Polaris executes and verifies safe, reversible improvements directly (in isolated Git worktrees) and reports via a concise `done` card (with one-click safe Git revert), escalating with `ask` or `preview` only when a decision genuinely requires the user.
- `launchpad_style`: `orbit` (selectable between `orbit` floating bubbles, `dock` centered bar, and `tray` corner drawer).
- `daily_token_budget`: optional daily token soft ceiling (`None` uses adaptive pacing only).

On first setup, Polaris can run a guided onboarding conversation to capture boundaries and preferences before enabling autonomous cycles.

## Launchpad Cards & Interactive Previews

Autonomous cycles publish typed items linked to their background task (`autonomous_publish_item`):

| Kind | Purpose |
|---|---|
| `ask` | Proactive question to clarify boundaries, priorities, or onboarding choices |
| `preview` | Interactive HTML preview (`preview_html` or `preview_artifact_id`) awaiting user selection or approval |
| `topic` | Conversation starter for active or dormant workspaces |
| `done` | Completed, verified autonomous work (with optional `commit_sha` for one-click revert) |

- For an exact, verified preview the live tool reply includes the size in bytes in place of a second copy of the submitted HTML. The card and review record retain the original. Changed content and duplicate cards keep their returned details.
- Preview and topic cards can expose `quick_replies` and mark options with `data-polaris-choice="..."` or call `window.polarisPreview?.select(choice, detail)`. Polaris sends the latest selection, text details and your note. A note alone starts a conversation. Accepting a project preview from the hub starts a task in that project.
- A response closes the card and any duplicates for that opportunity when Polaris saves the message or task. Other topics from the same patrol stay open. A public reply to the assistant in a project conversation can also answer its only open card. Private messages and general hub conversations leave cards alone.
- If submission fails, the dialog keeps your input. Retrying an unchanged response reuses its request ID, including after a reconnect. Dismissed cards and cards for deleted tasks leave the active list.
- **Safe Git revert**: For completed autonomous work that recorded a `commit_sha`, Launchpad offers a safe revert that refuses to run on a dirty working tree so uncommitted user edits are never overwritten.

## Scheduling, Deduplication & Feedback

- A patrol starts in a separate hub. The scheduler records which project and opportunity prompted the check. Each card carries the key of the work it actually addresses, so feedback follows the right topic even if the patrol changes focus.
- Concurrent publications for one opportunity return the same active card. Without a key, only an identical publication from the same task counts as a replay. Replaying a card keeps its read state and sends no new notification.
- A global patrol can read the full text of an open todo on its current shortlist. Only the root can do this, and only while the task remains a background patrol. Ignoring the project or closing the todo stops access. A project task handles edits within its own workspace.
- Automatic checks skip ignored projects, busy non-Git workspaces, active cards and work already in progress. Independent tasks in a busy Git repository can run in isolated worktrees. A critical battery level or an exhausted daily budget blocks new cycles.
- Scheduled and manual checks share a concurrency limit. A manual check can bypass the usual pacing. Recent activity and feedback influence how soon a topic comes up again.
- For work that spans sessions or depends on a delayed result, `autonomous_set_long_term_task` keeps the task under review. Polaris ranks eligible tasks before limiting how many appear in each patrol. A patrol checks the remaining step, respects pauses and ends tracking when it verifies the outcome.
- When no requested step is ready, a patrol can investigate repeated mistakes, conflicting project memories or a reproducible interaction problem. A check with no useful result or decision can finish without a card.

## Notifications & Webhooks

Arrival alerts support in-app banners, unread badges, optional sound cues, browser notifications, native macOS notifications, and an optional HTTP(S) `notification_webhook_url` (compatible with Slack, Discord, Feishu, Bark, DingTalk, WeCom, ntfy, or generic JSON webhooks). Enabling `task_completion_webhook` also forwards terminal non-autonomous task outcomes (`succeeded`, `failed`, `aborted`, `halted`) to the same webhook.
