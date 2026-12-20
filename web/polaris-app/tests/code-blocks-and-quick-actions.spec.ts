import { expect, test, type Page } from "@playwright/test";
import type { AgentNode, ChatMessage } from "../src/lib/protocol/generated";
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
    title: "Code Assistant",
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
    instruction: "Run checks",
    verification: null,
    status: "succeeded",
    result: "Done",
  },
];

function makeMsg(
  partial: Omit<ChatMessage, "seq" | "task_id" | "timestamp" | "deliveries" | "quote"> & {
    seq: number;
  },
): ChatMessage {
  return {
    quote: null,
    task_id: taskId,
    timestamp: "2026-12-20T14:00:00Z",
    deliveries: [],
    ...partial,
  };
}

async function installClipboardSpy(page: Page): Promise<void> {
  await page.addInitScript(() => {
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
}

async function readCopiedTexts(page: Page): Promise<string[]> {
  return page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts ?? []);
}

async function openThreadWithMessages(
  page: Page,
  messages: ChatMessage[],
  opts?: { goalText?: string; result?: string },
) {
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
          goal_text: opts?.goalText ?? runningTask,
          result: opts?.result,
          progress: {
            steps: 2,
            tokens_used: 200,
            wall_clock_secs: 8,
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
}

test("renders code block header with whitelisted language, copy without trailing newline, wrap toggle, and strips untrusted classes", async ({ page }) => {
  await installClipboardSpy(page);

  const longCommand =
    "CARGO_BUILD_JOBS=2 cargo test -p polaris-runtime --lib llm::models::selection -- --nocapture && echo done";

  const payload = [
    "Here is the test command:",
    "",
    "```bash",
    longCommand,
    "```",
    "",
    "```",
    "plain untagged snippet",
    "```",
    "",
    "<details>",
    "<summary>More code</summary>",
    "",
    "```c++",
    "int main() { return 0; }",
    "```",
    "</details>",
    "",
    '<p class="injected-danger">Safe paragraph</p><pre><code class="language-rust injected-extra">fn main() {}</code></pre>',
  ].join("\n");

  await openThreadWithMessages(page, [
    makeMsg({
      id: "code-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator('[aria-label="Code Assistant"] #chat-message-code-msg');
  await expect(msgRow).toBeVisible();

  // 1. Bash fenced code block header, language badge, copy and wrap toggle
  const bashBlock = msgRow.locator('.code-block[data-code-lang="bash"]');
  await expect(bashBlock).toHaveCount(1);
  await expect(bashBlock.locator(".code-block-lang")).toHaveText("bash");
  await expect(bashBlock.locator("pre > code")).toHaveClass("language-bash");

  const copyBtn = bashBlock.locator('[data-code-action="copy"]');
  await expect(copyBtn).toHaveAccessibleName("Copy code");
  await copyBtn.click();
  await expect(copyBtn).toHaveAttribute("data-copied", "1");
  await expect(copyBtn).toHaveAccessibleName("Copied");
  await expect(copyBtn).toContainText("Copied");
  expect(await readCopiedTexts(page)).toEqual([longCommand]);

  const wrapBtn = bashBlock.locator('[data-code-action="wrap"]');
  await expect(wrapBtn).toHaveAccessibleName("Wrap long lines");
  await expect(wrapBtn).toHaveAttribute("aria-pressed", "false");
  await wrapBtn.click();
  await expect(bashBlock).toHaveClass(/is-wrapped/);
  await expect(wrapBtn).toHaveAttribute("aria-pressed", "true");
  await expect(wrapBtn).toHaveAccessibleName("Disable line wrap");
  await expect(wrapBtn).toContainText("Scroll");
  const wrappedWhiteSpace = await bashBlock
    .locator("pre")
    .evaluate((el) => getComputedStyle(el).whiteSpace);
  expect(wrappedWhiteSpace).toBe("pre-wrap");

  await wrapBtn.click();
  await expect(bashBlock).not.toHaveClass(/is-wrapped/);
  await expect(wrapBtn).toHaveAttribute("aria-pressed", "false");
  await expect(wrapBtn).toHaveAccessibleName("Wrap long lines");

  // 2. Untagged fenced code block gets fallback "text" label and still copies cleanly
  const allBlocks = msgRow.locator(".code-block");
  const untaggedBlock = allBlocks.nth(1);
  await expect(untaggedBlock.locator(".code-block-lang")).toHaveText("text");
  await untaggedBlock.getByRole("button", { name: "Copy code" }).click();
  expect((await readCopiedTexts(page)).at(-1)).toBe("plain untagged snippet");

  // 3. Code block inside <details> also has language header and copy action
  const details = msgRow.locator("details");
  await details.locator("summary").click();
  const cppBlock = details.locator('.code-block[data-code-lang="c++"]');
  await expect(cppBlock).toBeVisible();
  await expect(cppBlock.locator(".code-block-lang")).toHaveText("c++");
  await cppBlock.getByRole("button", { name: "Copy code" }).click();
  expect((await readCopiedTexts(page)).at(-1)).toBe("int main() { return 0; }");

  // 4. Class sanitization: untrusted classes stripped on non-code and extra classes stripped on <pre><code>
  await expect(msgRow.locator(".injected-danger")).toHaveCount(0);
  await expect(msgRow.locator(".injected-extra")).toHaveCount(0);
  const rustBlock = msgRow.locator('.code-block[data-code-lang="rust"]');
  await expect(rustBlock).toHaveCount(1);
  await expect(rustBlock.locator("pre > code")).toHaveClass("language-rust");
});

test("Mermaid source view and fallback error state both support one-click source copy", async ({ page }) => {
  await installClipboardSpy(page);

  const validSource = "flowchart LR\n  A[Start] --> B[End]";
  const invalidSource = "not a valid mermaid %%%";
  const payload = [
    "```mermaid",
    validSource,
    "```",
    "",
    "```mermaid",
    invalidSource,
    "```",
  ].join("\n");

  await openThreadWithMessages(page, [
    makeMsg({
      id: "mermaid-copy-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator('[aria-label="Code Assistant"] #chat-message-mermaid-copy-msg');
  const diagrams = msgRow.locator('[data-rich-block="mermaid"]');
  await expect(diagrams).toHaveCount(2);

  // Switch rendered diagram to source view and copy source
  const validDiagram = diagrams.nth(0);
  await expect(validDiagram.locator(".mermaid-canvas svg")).toBeVisible();
  await validDiagram.getByRole("button", { name: "View source" }).click({ force: true });
  await expect(validDiagram.locator(".mermaid-source-lang")).toHaveText("mermaid");
  const copyValidBtn = validDiagram.locator(".mermaid-source-btn").first();
  await expect(copyValidBtn).toHaveAccessibleName("Copy Mermaid source");
  await copyValidBtn.click();
  await expect(copyValidBtn).toHaveClass(/is-copied/);
  await expect(copyValidBtn).toHaveAccessibleName("Copied");
  expect(await readCopiedTexts(page)).toEqual([validSource]);
  await validDiagram.getByRole("button", { name: "Show diagram" }).click();
  await expect(validDiagram.locator(".mermaid-canvas svg")).toBeVisible();

  // Fallback failed diagram renders source with copy button available (without Show diagram)
  const fallbackDiagram = diagrams.nth(1);
  await expect(fallbackDiagram.locator("pre code")).toContainText(invalidSource);
  await expect(fallbackDiagram.getByRole("button", { name: "Show diagram" })).toHaveCount(0);
  await fallbackDiagram.getByRole("button", { name: "Copy Mermaid source" }).click();
  expect((await readCopiedTexts(page)).at(-1)).toBe(invalidSource);
});

test("message bottom quick action bar supports hover, keyboard focus, copy verbatim, quote reply, and preserves context menu", async ({ page }) => {
  await installClipboardSpy(page);

  const rawUserText = "Please keep `raw_backticks` intact and check line 2\nnext line";
  const assistantText = "All regression checks passed cleanly.";

  await openThreadWithMessages(page, [
    makeMsg({
      id: "user-msg",
      seq: 1,
      sender: { type: "user" },
      recipients: [assistantId],
      kind: "message",
      content: rawUserText,
      reply_to: null,
      private: false,
    }),
    makeMsg({
      id: "assistant-msg",
      seq: 2,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: assistantText,
      reply_to: "user-msg",
      private: false,
    }),
    makeMsg({
      id: "compact-handoff",
      seq: 3,
      sender: { type: "role", role: assistantId },
      recipients: [workerId],
      kind: "handoff",
      content: "Run verification suite",
      reply_to: null,
      private: false,
    }),
  ]);

  const thread = page.locator('[aria-label="Code Assistant"]');

  // Compact delegation pill does NOT render a bottom quick action bar
  await expect(thread.locator("#chat-message-compact-handoff .msg-quick-actions")).toHaveCount(0);

  // Hover assistant message -> quick action bar becomes visible (opacity 1)
  const assistantRow = thread.locator("#chat-message-assistant-msg");
  const assistantBar = assistantRow.locator(".msg-quick-actions");
  await expect(assistantBar).toBeAttached();
  await assistantRow.hover();
  await expect
    .poll(() => assistantBar.evaluate((el) => Number(getComputedStyle(el).opacity)))
    .toBeGreaterThan(0.9);

  // Copy assistant message via quick bar
  const copyMsgBtn = assistantBar.locator(".msg-quick-btn").first();
  await expect(copyMsgBtn).toHaveAccessibleName("Copy message");
  await copyMsgBtn.click();
  await expect(copyMsgBtn).toHaveClass(/is-copied/);
  await expect(copyMsgBtn).toHaveAccessibleName("Copied");
  expect(await readCopiedTexts(page)).toEqual([assistantText]);

  // Quote assistant message via quick bar -> populates composer quote & focuses composer
  await assistantBar.getByRole("button", { name: "Quote reply" }).click();
  const quotePreview = thread.locator(".draft-quote");
  await expect(quotePreview).toBeVisible();
  await expect(quotePreview).toContainText(assistantText);
  await expect(thread.getByRole("textbox", { name: "Chat message" })).toBeFocused();

  // Keyboard focus reveals user message quick bar & copies raw user markdown verbatim
  const userRow = thread.locator("#chat-message-user-msg");
  const userBar = userRow.locator(".msg-quick-actions");
  const userCopyBtn = userBar.locator(".msg-quick-btn").first();
  await userCopyBtn.focus();
  await expect
    .poll(() => userBar.evaluate((el) => Number(getComputedStyle(el).opacity)))
    .toBeGreaterThan(0.9);
  await userCopyBtn.click();
  await expect(userCopyBtn).toHaveClass(/is-copied/);
  expect((await readCopiedTexts(page)).at(-1)).toBe(rawUserText);

  // Right-click context menu still works as before
  await assistantRow.click({ button: "right" });
  const contextMenu = page.getByRole("menu", { name: "Message actions" });
  await expect(contextMenu).toBeVisible();
  await expect(contextMenu.getByRole("menuitem", { name: "Copy message" })).toBeVisible();
  await expect(contextMenu.getByRole("menuitem", { name: "Quote reply" })).toBeVisible();
});

test("quick action bar is visible without hover on narrow viewports", async ({ page }) => {
  await openThreadWithMessages(page, [
    makeMsg({
      id: "mobile-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: "Compact viewport check",
      reply_to: null,
      private: false,
    }),
  ]);

  await page.setViewportSize({ width: 640, height: 800 });

  const bar = page.locator("#chat-message-mobile-msg .msg-quick-actions");
  await expect(bar).toBeVisible();
  await expect
    .poll(() => bar.evaluate((el) => Number(getComputedStyle(el).opacity)))
    .toBeGreaterThan(0.9);
});
