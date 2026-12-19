# Autonomous Assistance & Launchpad

Polaris includes an opt-in **Autonomous Assistance** loop that patrols known workspaces during idle periods, surfaces proposals and questions on Launchpad, and learns from user feedback. Core types live in [`crates/polaris-core/src/autonomous.rs`](../crates/polaris-core/src/autonomous.rs), scheduling and persistence in `crates/polaris-runtime/src/autonomous/`, and orchestration in [`crates/polaris-server/src/autonomous.rs`](../crates/polaris-server/src/autonomous.rs).

## Privacy & Safe Defaults

Configure autonomous assistance under **Settings → Autonomous**. Both autonomous execution and host telemetry default to **off**:

- `enabled`: `false` — no background cycles run until enabled.
- `host_telemetry_enabled`: `false` — host usage/battery telemetry is never collected unless explicitly opted in.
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

- **Interactive choice capture**: Preview and topic cards can expose `quick_replies` chips and mark selectable HTML elements with `data-polaris-choice="..."` (or call `window.polarisPreview?.select(choice, detail)`). Selections and inline replies forward straight back into the linked task.
- **Auto-resolution & history**: Active items resolve automatically when accepted, replied to, dismissed, reverted, or when their linked task is deleted. Past items remain inspectable in the Launchpad history drawer.
- **Safe Git revert**: For completed autonomous work that recorded a `commit_sha`, Launchpad offers a safe revert that refuses to run on a dirty working tree so uncommitted user edits are never overwritten.

## Scheduling, Deduplication & Feedback

- Background patrol cycles run in isolated tasks (`autonomous_background`) so routine patrols do not clutter the foreground task list.
- Active workspaces with foreground tasks, critical unplugged battery levels (`< 5%`), or exhausted daily budgets are guarded mechanically.
- Opportunities are deduplicated against active Launchpad items and recent runs per workspace so the scheduler rotates across open todos and dormant projects instead of repeating the same candidate.
- **Long-term tasks**: Task models automatically call `autonomous_set_long_term_task` whenever work spans multiple sittings or has delayed outcomes that cannot be verified immediately. Active long-term tasks receive elevated patrol priority, shorter repeat-check cooldowns, dedicated dossier visibility, and workspace-probe surfacing until the task model, patrol brain, or user concludes tracking.
- Positive and negative user feedback (accept, dismiss, revert) adjusts category/workspace scoring with bounded gain and cooldowns rather than permanently banning topics.

## Notifications & Webhooks

Arrival alerts support in-app banners, unread badges, optional sound cues, browser notifications, native macOS notifications, and an optional HTTP(S) `notification_webhook_url` (compatible with Slack, Discord, Feishu, Bark, DingTalk, WeCom, ntfy, or generic JSON webhooks). Enabling `task_completion_webhook` also forwards terminal non-autonomous task outcomes (`succeeded`, `failed`, `aborted`, `halted`) to the same webhook.
