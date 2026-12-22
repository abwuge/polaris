import { expect, test, type WebSocketRoute } from "@playwright/test";
import type { AgentNode, ChatMessage, ServerEvent } from "../src/lib/protocol/generated";
import { openFixtureApp, runningTask } from "./app-fixture";

const taskId = "layout-task-0";
const assistantId = "assistant";
const workerId = "worker";

const agents: AgentNode[] = [
  {
    id: assistantId,
    task_id: taskId,
    parent_id: null,
    role: "assistant",
    model_binding: null,
    title: "Test Assistant",
    instruction: "",
    verification: null,
    status: "running",
    result: "",
  },
  {
    id: workerId,
    task_id: taskId,
    parent_id: assistantId,
    role: "executor",
    model_binding: null,
    title: "Worker Executor",
    instruction: "Handle internal work",
    verification: null,
    status: "succeeded",
    result: "Internal worker result",
  },
];

const richPayload = [
  "```polaris-summary",
  "title: Outage Recovery Shipped",
  "status: ok",
  "badge: Verified",
  "summary: Wake-from-sleep probes detect dead sockets in 3.5s and preserve views.",
  "metrics:",
  "  - Probe: 3.5s",
  "  - Wait budget: 15m",
  "  - Tests: 60 passed",
  "```",
  "",
  "> [!TIP] Key Takeaway",
  "> Keep user-facing replies scannable and tuck bulky logs below.",
  "",
  "```mermaid",
  "flowchart LR",
  "  A[Sleep] --> B[3.5s Ping]",
  "  B --> C[Auto Resume]",
  "```",
  "",
  "```mermaid",
  "not a valid mermaid diagram %%%%",
  "```",
  "",
  "<details>",
  "<summary>Verification details (60 passed)</summary>",
  "- `cargo test -p polaris-runtime`: 40 passed",
  "- `npx playwright test`: 20 passed",
  "</details>",
  "",
  "```polaris-card",
  "<!-- title: Next Step Picker -->",
  "<div style='display:flex;gap:8px;padding:6px'>",
  "  <button type='button' id='opt-a' data-polaris-choice='Plan A: Keep current'>Plan A</button>",
  "  <button type='button' id='opt-b' data-polaris-choice='Plan B: Tune thresholds' data-polaris-detail='adjust 3.5s probe'>Plan B</button>",
  "</div>",
  "```",
].join("\n");

function makeMsg(
  partial: Omit<ChatMessage, "seq" | "task_id" | "timestamp" | "deliveries" | "quote"> & {
    seq: number;
  },
): ChatMessage {
  return {
    quote: null,
    task_id: taskId,
    timestamp: "2026-12-18T10:00:00Z",
    deliveries: [],
    ...partial,
  };
}

test("renders summary card, callout, details fold, mermaid diagram, and interactive sandbox card in human assistant view", async ({ page }) => {
  const messages: ChatMessage[] = [
    makeMsg({
      id: "assistant-rich",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: richPayload,
      reply_to: null,
      private: false,
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === "subscribe_task") {
        return {
          type: "task_snapshot",
          title: null,
          task_id: command.task_id,
          recent_events: [],
          models: [],
          agents,
          messages,
          use_memory: true,
          decisions: [],
          status: "succeeded",
          goal_text: runningTask,
          progress: {
            steps: 2,
            tokens_used: 300,
            wall_clock_secs: 12,
            pct_used: 0,
            recorded_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
            subtree_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
          },
        };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const assistantView = page.locator('[aria-label="Test Assistant"]');
  const msgRow = assistantView.locator("#chat-message-assistant-rich");
  await expect(msgRow).toBeVisible();

  // 1. Summary header card
  const summaryCard = msgRow.locator('[data-rich-block="summary"]');
  await expect(summaryCard).toBeVisible();
  await expect(summaryCard).toContainText("Outage Recovery Shipped");
  await expect(summaryCard).toContainText("Verified");
  await expect(summaryCard).toContainText("3.5s");
  await expect(summaryCard).toContainText("60 passed");

  // 2. Callout block
  const callout = msgRow.locator("blockquote.callout-tip");
  await expect(callout).toBeVisible();
  await expect(callout).toContainText("Key Takeaway");

  // 3. Collapsible <details> fold
  const details = msgRow.locator("details");
  await expect(details).toHaveCount(1);
  await expect(details).not.toHaveAttribute("open", "");
  await details.locator("summary").click();
  await expect(details).toHaveAttribute("open", "");
  await expect(details).toContainText("cargo test -p polaris-runtime");

  // 4. Mermaid SVG diagram renders cleanly and malformed diagram falls back to code
  const diagrams = msgRow.locator('[data-rich-block="mermaid"]');
  await expect(diagrams).toHaveCount(2);
  const firstDiagram = diagrams.nth(0);
  await expect(firstDiagram.locator(".mermaid-canvas svg")).toBeVisible();
  // Source toggle works
  await firstDiagram.getByRole("button", { name: "View source" }).click({ force: true });
  await expect(firstDiagram.locator("pre code")).toContainText("flowchart LR");
  await firstDiagram.getByRole("button", { name: "Show diagram" }).click();
  await expect(firstDiagram.locator(".mermaid-canvas svg")).toBeVisible();
  // Invalid mermaid falls back cleanly to raw source without crashing
  const fallbackDiagram = diagrams.nth(1);
  await expect(fallbackDiagram.locator("pre code")).toContainText("not a valid mermaid diagram");

  // 5. Sandboxed interactive HTML card with choice bridge -> fills chat draft without auto-sending
  const card = msgRow.locator('[data-rich-block="card"]');
  await expect(card).toBeVisible();
  await expect(card).toContainText("Next Step Picker");
  const iframe = card.locator("iframe.card-frame");
  await expect(iframe).toHaveAttribute("sandbox", "allow-scripts");
  const frame = card.frameLocator("iframe.card-frame");
  await frame.locator("#opt-b").click();

  const selectionBar = card.locator("[data-card-selection]");
  await expect(selectionBar).toBeVisible();
  await expect(selectionBar).toContainText("Plan B: Tune thresholds");
  await selectionBar.getByRole("button", { name: "Use in reply" }).click();

  const composer = page.getByRole("textbox", { name: "Chat message" });
  await expect(composer).toHaveValue("Plan B: Tune thresholds — adjust 3.5s probe");
});

test("keeps model-to-model messages (group chat, member DM, and handoffs) strictly plain without rich cards", async ({ page }) => {
  const messages: ChatMessage[] = [
    makeMsg({
      id: "handoff-plain",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [workerId],
      kind: "message",
      content: richPayload,
      reply_to: null,
      private: false,
    }),
    makeMsg({
      id: "worker-dm-plain",
      seq: 2,
      sender: { type: "role", role: workerId },
      recipients: [],
      kind: "reply",
      content: richPayload,
      reply_to: null,
      private: true,
    }),
    makeMsg({
      id: "group-user",
      seq: 3,
      sender: { type: "user" },
      recipients: [workerId],
      kind: "message",
      content: "Check status",
      reply_to: null,
      private: false,
    }),
    makeMsg({
      id: "group-reply-plain",
      seq: 4,
      sender: { type: "role", role: workerId },
      recipients: [],
      kind: "reply",
      content: richPayload,
      reply_to: "group-user",
      private: false,
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === "subscribe_task") {
        return {
          type: "task_snapshot",
          title: null,
          task_id: command.task_id,
          recent_events: [],
          models: [],
          agents,
          messages,
          use_memory: true,
          decisions: [],
          status: "running",
          goal_text: runningTask,
          progress: {
            steps: 1,
            tokens_used: 100,
            wall_clock_secs: 5,
            pct_used: 0,
            recorded_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
            subtree_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
          },
        };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();

  // Switch to Group Chat tab -> inter-agent messages must never render rich cards or iframes
  await page.getByRole("tablist", { name: "Switch channel" }).getByRole("tab", { name: /Group/ }).click();
  const groupHandoff = page.locator("#chat-message-handoff-plain");
  await expect(groupHandoff).toBeVisible();
  await expect(groupHandoff.locator("[data-rich-block]")).toHaveCount(0);
  await expect(groupHandoff.locator("iframe")).toHaveCount(0);
  await expect(groupHandoff.locator("details")).toHaveCount(0);

  const groupReply = page.locator("#chat-message-group-reply-plain");
  await expect(groupReply).toBeVisible();
  await expect(groupReply.locator("[data-rich-block]")).toHaveCount(0);
  await expect(groupReply.locator("iframe")).toHaveCount(0);

  // Switch to Worker DM -> must also remain plain Markdown
  await page.getByRole("button", { name: "Members", exact: true }).click();
  await page.getByRole("button", { name: /^Worker Executor/ }).click();
  const dmView = page.locator('[aria-label="Worker Executor"]');
  const dmRow = dmView.locator("#chat-message-worker-dm-plain");
  await expect(dmRow).toBeVisible();
  await expect(dmRow.locator("[data-rich-block]")).toHaveCount(0);
  await expect(dmRow.locator("iframe")).toHaveCount(0);
  await expect(dmRow.locator("details")).toHaveCount(0);
});

test("shows safe placeholder while streaming an unclosed polaris-card fence", async ({ page }) => {
  let socket!: WebSocketRoute;
  let seq = 100;
  const push = (payload: ServerEvent) =>
    socket.send(JSON.stringify({ seq: seq++, correlation: null, payload }));

  await openFixtureApp(page, {
    command(command, _, route) {
      if (command.type === "subscribe_task") {
        socket = route;
        return {
          type: "task_snapshot",
          title: null,
          task_id: command.task_id,
          recent_events: [],
          models: [],
          agents,
          messages: [],
          use_memory: true,
          decisions: [],
          status: "running",
          goal_text: runningTask,
          progress: {
            steps: 1,
            tokens_used: 50,
            wall_clock_secs: 2,
            pct_used: 0,
            recorded_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
            subtree_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
          },
        };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages: [] };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator("#chat-message-goal")).toBeVisible();
  push({
    type: "task_generation",
    task_id: taskId,
    agent_id: assistantId,
    status: "Generating response",
    text: "Preparing comparison:\n\n```polaris-card\n<!-- title: Live Comparison -->\n<div>partial",
    detail: "",
  });

  const pending = page.locator('[data-rich-block="card-pending"]');
  await expect(pending).toBeVisible();
  await expect(pending).toContainText("Live Comparison");
  await expect(page.locator("iframe.card-frame")).toHaveCount(0);
});

test("copies Mermaid source directly from diagram hover toolbar with copied feedback", async ({ page }) => {
  await page.addInitScript(() => {
    if (window !== window.top) return;
    const writes: string[] = [];
    (window as unknown as { __copiedTexts: string[] }).__copiedTexts = writes;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          writes.push(text);
        },
      },
    });
  });

  const mermaidCode = "flowchart LR\n  A[Start] --> B[Finish]";
  const messages: ChatMessage[] = [
    makeMsg({
      id: "assistant-mermaid-copy",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: `\`\`\`mermaid\n${mermaidCode}\n\`\`\``,
      reply_to: null,
      private: false,
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === "subscribe_task") {
        return {
          type: "task_snapshot",
          title: null,
          task_id: command.task_id,
          recent_events: [],
          models: [],
          agents,
          messages,
          use_memory: true,
          decisions: [],
          status: "succeeded",
          goal_text: runningTask,
          progress: {
            steps: 1,
            tokens_used: 80,
            wall_clock_secs: 3,
            pct_used: 0,
            recorded_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
            subtree_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
          },
        };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const diagram = page.locator('#chat-message-assistant-mermaid-copy [data-rich-block="mermaid"]');
  await expect(diagram.locator(".mermaid-canvas svg")).toBeVisible();

  await diagram.hover();
  const copyBtn = diagram.locator(".mermaid-actions").getByRole("button", { name: "Copy Mermaid source" });
  await expect(copyBtn).toBeVisible();
  await copyBtn.click();

  const copied = await page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts ?? []);
  expect(copied).toEqual([mermaidCode]);
  await expect(diagram.locator(".mermaid-actions").getByRole("button", { name: "Copied" })).toBeVisible();
});

test("inline streaming and artifact loading placeholders avoid role=status conflicts with global toast", async ({ page }) => {
  await page.addInitScript(() => {
    if (window !== window.top) return;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        write: async () => {},
        writeText: async () => {},
      },
    });
  });

  let socket!: WebSocketRoute;
  let seq = 100;
  const push = (payload: ServerEvent) =>
    socket.send(JSON.stringify({ seq: seq++, correlation: null, payload }));

  const messages: ChatMessage[] = [
    makeMsg({
      id: "assistant-artifact",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "message",
      content: "Attached report for review.",
      reply_to: null,
      private: false,
      artifacts: [
        {
          id: "art-loading",
          name: "report.txt",
          mime: "text/plain",
          size_bytes: 128,
          sha256: "a".repeat(64),
        },
      ],
    }),
  ];

  await openFixtureApp(page, {
    command(command, _, route) {
      if (command.type === "subscribe_task") {
        socket = route;
        return {
          type: "task_snapshot",
          title: null,
          task_id: command.task_id,
          recent_events: [],
          models: [],
          agents,
          messages,
          use_memory: true,
          decisions: [],
          status: "running",
          goal_text: runningTask,
          progress: {
            steps: 1,
            tokens_used: 50,
            wall_clock_secs: 2,
            pct_used: 0,
            recorded_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
            subtree_usage: {
              metered_events: 0,
              input_tokens: 0,
              output_tokens: 0,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
          },
        };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages };
      }
      if (command.type === "get_artifact_chunk") {
        // Intentionally hold loading state open to test ArtifactWorkbench .wb-state.
        return false;
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator("#chat-message-assistant-artifact")).toBeVisible();

  // Open artifact workbench in loading state via the task Artifacts button
  await page.getByRole("button", { name: "Artifacts" }).click();
  await page.locator('[data-artifact-list] .wb-item-main', { hasText: "report.txt" }).click();
  const wbLoading = page.locator("[data-artifact-workbench] .wb-state");
  await expect(wbLoading).toBeVisible();
  await expect(wbLoading).toHaveAttribute("aria-live", "polite");
  await expect(wbLoading).toHaveAttribute("aria-busy", "true");
  await expect(wbLoading).not.toHaveAttribute("role", "status");

  // Stream both an unclosed mermaid diagram and an unclosed card in sequence
  push({
    type: "task_generation",
    task_id: taskId,
    agent_id: assistantId,
    status: "Streaming response",
    text: "```mermaid\nflowchart TD\n  A --> B\n```\n\n```mermaid\ngraph LR\n  X -->",
    detail: "",
  });

  const genStatus = page.locator(".generation-status");
  await expect(genStatus).toBeVisible();
  await expect(genStatus).toHaveAttribute("aria-live", "polite");
  await expect(genStatus).toHaveAttribute("aria-busy", "true");
  await expect(genStatus).not.toHaveAttribute("role", "status");

  const mermaidPending = page.locator('[data-rich-block="mermaid-pending"]');
  await expect(mermaidPending).toBeVisible();
  await expect(mermaidPending).toHaveAttribute("aria-live", "polite");
  await expect(mermaidPending).toHaveAttribute("aria-busy", "true");
  await expect(mermaidPending).not.toHaveAttribute("role", "status");

  push({
    type: "task_generation",
    task_id: taskId,
    agent_id: assistantId,
    status: "Streaming response",
    text: "```polaris-card\n<!-- title: Pending Card -->\n<div>partial",
    detail: "",
  });

  const cardPending = page.locator('[data-rich-block="card-pending"]');
  await expect(cardPending).toBeVisible();
  await expect(cardPending).toHaveAttribute("aria-live", "polite");
  await expect(cardPending).toHaveAttribute("aria-busy", "true");
  await expect(cardPending).not.toHaveAttribute("role", "status");

  // Trigger a global toast ("Workspace path copied") while streaming + loading artifact:
  // strict-mode page.getByRole("status") must uniquely resolve to the single global toast.
  const recentRow = page.locator('[data-section="recent"] .task-row').filter({ hasText: runningTask });
  await recentRow.hover();
  await recentRow.getByRole("button", { name: `Conversation actions: ${runningTask}` }).click();
  await page.getByRole("menuitem", { name: "Copy Workspace Path" }).click();
  await expect(page.getByRole("status")).toContainText("Workspace path copied");
});

