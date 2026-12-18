# Role Conversations & Message Routing

A task's team consists of concrete runtime nodes: the **assistant** is the root of the command tree; **technical directors** and **executors** are spawned on demand; **independent QA** is created when an action carries semantic review obligations. Every member has its own UUID, so multiple members with the same role can be messaged and instructed individually.

By default, a task opens on the assistant's main conversation, showing the original request, main thread, collapsed tool steps, delegation shortcuts, and final deliveries. During multi-member work, use the top bar or the **Members** panel to switch to the team group chat or any member's direct messages (DMs). Members sharing a role are numbered in creation order. The group chat shows only public coordination, instructions, and deliveries—never raw tool output or private DMs. Completed member transcripts and branches remain inspectable.

## Message Routing

| Entry point | Recipients |
|---|---|
| Assistant main conversation | Root assistant (public main thread) |
| Member DM | That specific member only |
| Group chat with `@` selection | Selected member UUID(s) |
| Group chat without `@` selection | Root assistant |
| `@all` (broadcast) | All current team members (requires typing `YES` to confirm) |

Press `Enter` to send and `Shift+Enter` for a newline (IME composition is respected; `⌘↵` / `Ctrl+↵` also sends).

The server verifies that all recipients belong to the task and enforces broadcast confirmation (including manually selecting every member). Retried sends reuse the message ID so identical content and recipients are never duplicated.

## Isolation

Users can read every message across the task. Model requests, however, receive only user guidance addressed to that member and explicit work handoffs. Command handoffs travel along parent–child edges; QA can report directly to the assistant. Private DM bodies are never forwarded automatically to other members and are excluded from shared memory extraction.

## Execution & Persistence

A send acknowledgement confirms durable storage, and delivery status is tracked per recipient:

- Messages to the assistant are handled in the active turn. While waiting on child tasks, the assistant can reply directly using member status and QA records, execute tools, or relay corrections to active children.
- Messages arriving while a command is running take effect on the next step.
- New user messages arriving during verification trigger re-execution and re-verification before final delivery.
- After a task finishes, messaging the assistant starts a new turn in the same conversation and workspace, preserving prior verified deliveries and resetting per-turn step, usage, and duration counters. Messaging a finished child member lets you query its work record.

Messages, replies, handoffs, delivery states, and the member tree are stored in SQLite. Reconnecting clients restore state from persisted snapshots, and member events carry their UUID so parallel executors' tool outputs and model states remain distinct.
