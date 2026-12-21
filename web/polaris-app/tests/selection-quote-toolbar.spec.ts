import { expect, test, type Locator, type Page } from "@playwright/test";
import type { ChatMessage, Command } from "../src/lib/protocol/generated";
import { openFixtureApp, respond, runningTask } from "./app-fixture";

const taskId = "layout-task-0";
const tick = String.fromCharCode(96);
const code = (value: string) => tick + value + tick;

function makeMessage(
  partial: Omit<ChatMessage, "task_id" | "timestamp" | "deliveries" | "quote"> & {
    quote?: ChatMessage["quote"];
  },
): ChatMessage {
  return {
    task_id: taskId,
    timestamp: "2026-12-19T12:00:00Z",
    quote: null,
    deliveries: [],
    ...partial,
  };
}

test("a card reply keeps its question separate from the user's words", async ({ page }) => {
  const messages = [
    makeMessage({
      id: "answer",
      seq: 1,
      sender: { type: "user" },
      recipients: ["root-assistant"],
      kind: "message",
      content: "Yes",
      reply_to: null,
      private: false,
      quote: {
        source: { type: "autonomous_item", item_id: "card-alpha" },
        text: "Review failed checks? · alpha\nOnly check <main> and the release branch.",
      },
    }),
  ];
  await openFixtureApp(page, {
    command(command) {
      if (command.type === "subscribe_task") {
        const base = respond(command, 0);
        if (base.type !== "task_snapshot") throw new Error("expected task snapshot");
        return { ...base, messages };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages };
      }
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const reply = page.locator("#chat-message-answer");
  await expect(reply.locator(".msg-content")).toHaveText("Yes");
  const heading = reply.locator("summary");
  await expect(heading).toHaveText("Review failed checks? · alpha");
  await expect(reply.getByTitle("Jump to original message")).toHaveCount(0);
  const excerpt = reply.locator("blockquote");
  await expect(excerpt).toBeHidden();
  await heading.focus();
  await page.keyboard.press("Enter");
  await expect(excerpt).toBeVisible();
  await expect(excerpt).toHaveText("Only check <main> and the release branch.");
  await expect(excerpt.locator("main")).toHaveCount(0);
  await heading.click();
  await expect(excerpt).toBeHidden();
});

async function selectSubstring(locator: Locator, substring: string): Promise<void> {
  const matched = await locator.evaluate((el, target) => {
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    let node: Text | null;
    while ((node = walker.nextNode() as Text | null)) {
      const idx = node.textContent?.indexOf(target) ?? -1;
      if (idx !== -1) {
        const range = document.createRange();
        range.setStart(node, idx);
        range.setEnd(node, idx + target.length);
        const selection = window.getSelection()!;
        selection.removeAllRanges();
        selection.addRange(range);
        return true;
      }
    }
    return false;
  }, substring);
  expect(matched).toBe(true);
}

async function dragSelectText(page: Page, locator: Locator, substring: string): Promise<void> {
  const box = await locator.evaluate((el, target) => {
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    let node: Text | null;
    while ((node = walker.nextNode() as Text | null)) {
      const idx = node.textContent?.indexOf(target) ?? -1;
      if (idx !== -1) {
        const range = document.createRange();
        range.setStart(node, idx);
        range.setEnd(node, idx + target.length);
        const rect = range.getBoundingClientRect();
        return {
          startX: rect.left + 2,
          endX: rect.right - 2,
          y: rect.top + rect.height / 2,
        };
      }
    }
    return null;
  }, substring);
  expect(box).not.toBeNull();
  await page.mouse.move(box!.startX, box!.y);
  await page.mouse.down();
  await page.mouse.move(box!.endX, box!.y, { steps: 6 });
  await page.mouse.up();
}

test("floating Quote + Copy toolbar works across messages, user markdown, goal, delivery result, and tool output", async ({
  page,
  context,
  browserName,
}) => {
  await context.grantPermissions(
    browserName === "webkit" ? ["clipboard-read"] : ["clipboard-read", "clipboard-write"],
  );

  const assistantId = "root-assistant";
  const userCodeContent = `请核对 ${code("reader")}和${code("writer")} 两个模块。`;
  const assistantContent = "已完成本地回归测试，支持选区自动弹出双键浮条。";
  const deliveryResult = "最终交付结果包含完整的选区引用与复制链路。";
  const goalText = "优化 Polaris 选中文本后的引用交互体验";

  const messages: ChatMessage[] = [
    makeMessage({
      id: "msg-user-1",
      seq: 1,
      sender: { type: "user" },
      recipients: [assistantId],
      kind: "message",
      content: userCodeContent,
      reply_to: null,
      private: false,
    }),
    makeMessage({
      id: "msg-tool-1",
      seq: 2,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "tool",
      content: "tool output line alpha beta",
      tool: {
        kind: "run",
        intent: "Run frontend checks",
        command: "npm run check",
        exit_code: 0,
        stdout: "tool output line alpha beta",
      },
      reply_to: null,
      private: false,
    }),
    makeMessage({
      id: "msg-assistant-1",
      seq: 3,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "reply",
      content: assistantContent,
      reply_to: "msg-user-1",
      private: false,
    }),
  ];

  const captured: Extract<Command, { type: "send_message" }>[] = [];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === "subscribe_task") {
        const base = respond(command, 0);
        if (base.type !== "task_snapshot") throw new Error("expected task snapshot");
        return {
          ...base,
          goal_text: goalText,
          result: deliveryResult,
          agents: [
            {
              id: assistantId,
              role: "assistant",
              title: "Assistant",
              parent_id: null,
              status: "succeeded",
              instruction: "",
              result: deliveryResult,
            },
          ],
          messages,
        };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages };
      }
      if (command.type === "send_message") {
        captured.push(command);
        messages.push(
          makeMessage({
            id: command.message_id,
            seq: messages.length + 1,
            sender: { type: "user" },
            recipients: command.recipients,
            kind: "message",
            content: command.content,
            reply_to: null,
            quote: command.quote ?? null,
            private: Boolean(command.private),
          }),
        );
        return { type: "ok", correlation: 0 };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();

  const toolbar = page.getByRole("toolbar", { name: "Selection actions" });
  const quoteBtn = toolbar.getByRole("button", { name: "Quote" });
  const copyBtn = toolbar.getByRole("button", { name: "Copy" });
  const draftQuote = page.locator('[aria-label="Pending quote"]');
  const textbox = page.getByRole("textbox", { name: "Chat message" });

  // 1. Mouse drag-select on assistant reply shows Quote + Copy toolbar, Copy copies plain text + toast
  const assistantBody = page.locator("#chat-message-msg-assistant-1 [data-quote-content]");
  await dragSelectText(page, assistantBody, "本地回归测试");
  await expect(toolbar).toBeVisible();
  await expect(quoteBtn).toBeVisible();
  await expect(copyBtn).toBeVisible();

  await copyBtn.click();
  await expect(toolbar).toHaveCount(0);
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("本地回归测试");
  await expect(page.locator(".toast.notice")).toContainText("Copied to clipboard");

  // 2. User markdown selection preserves raw Markdown source on Quote, while Copy stays visual
  const userMarkdown = page.locator("#chat-message-msg-user-1 .user-markdown");
  const selectedVisual = await userMarkdown.evaluate((el) => {
    const codes = el.querySelectorAll("code");
    const range = document.createRange();
    range.setStart(codes[0].firstChild!, 0);
    range.setEnd(codes[1].firstChild!, codes[1].firstChild!.textContent!.length);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    return sel.toString();
  });
  expect(selectedVisual).toBe("reader和writer");
  await expect(toolbar).toBeVisible();
  await copyBtn.click();
  await expect(toolbar).toHaveCount(0);
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("reader和writer");

  // Re-select and Quote -> preserves backticks from userMarkdownQuote and focuses composer
  await userMarkdown.evaluate((el) => {
    const codes = el.querySelectorAll("code");
    const range = document.createRange();
    range.setStart(codes[0].firstChild!, 0);
    range.setEnd(codes[1].firstChild!, codes[1].firstChild!.textContent!.length);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
  });
  await expect(toolbar).toBeVisible();
  await quoteBtn.click();
  await expect(toolbar).toHaveCount(0);
  await expect(draftQuote.locator("blockquote")).toHaveText(`${code("reader")}和${code("writer")}`);
  await expect(textbox).toBeFocused();
  await draftQuote.getByRole("button", { name: "Remove quote" }).click();

  // 3. Initial goal selection quotes with { type: "goal" }
  await selectSubstring(page.locator("#chat-message-goal .user-markdown"), "引用交互体验");
  await expect(toolbar).toBeVisible();
  await quoteBtn.click();
  await expect(draftQuote.locator("blockquote")).toHaveText("引用交互体验");
  await textbox.fill("确认目标引用");
  await textbox.press("Enter");
  await expect.poll(() => captured.length).toBe(1);
  expect(captured[0].quote).toEqual({
    source: { type: "goal" },
    text: "引用交互体验",
  });

  // 4. Delivery result selection quotes with { type: "result" }
  await selectSubstring(page.locator("#chat-message-result [data-quote-content]"), "选区引用与复制链路");
  await expect(toolbar).toBeVisible();
  await quoteBtn.click();
  await expect(draftQuote.locator("blockquote")).toHaveText("选区引用与复制链路");
  await textbox.fill("确认交付引用");
  await textbox.press("Enter");
  await expect.poll(() => captured.length).toBe(2);
  expect(captured[1].quote).toEqual({
    source: { type: "result" },
    text: "选区引用与复制链路",
  });

  // 5. Expanded tool output selection quotes with { type: "message", message_id: "msg-tool-1" }
  const toolRow = page.locator("#chat-message-msg-tool-1");
  await toolRow.locator(".rail-step-head").click();
  await selectSubstring(toolRow.locator("pre.stream-out"), "alpha beta");
  await expect(toolbar).toBeVisible();
  await quoteBtn.click();
  await expect(draftQuote.locator("blockquote")).toHaveText("alpha beta");
  await textbox.fill("确认工具输出引用");
  await textbox.press("Enter");
  await expect.poll(() => captured.length).toBe(3);
  expect(captured[2].quote).toEqual({
    source: { type: "message", message_id: "msg-tool-1" },
    text: "alpha beta",
  });
});

test("floating toolbar ignores cross-message selections, hides on context menu/scroll/Escape, flips at top, and avoids Latest button", async ({
  page,
}) => {
  const assistantId = "root-assistant";
  const messages: ChatMessage[] = Array.from({ length: 18 }, (_, i) =>
    makeMessage({
      id: `msg-${i + 1}`,
      seq: i + 1,
      sender: i % 2 === 0 ? { type: "user" } : { type: "role", role: assistantId },
      recipients: i % 2 === 0 ? [assistantId] : [],
      kind: i % 2 === 0 ? "message" : "reply",
      content: `Message block #${i + 1}: selectable phrase token-${i + 1} with extra spacing line.\nSecond line of message #${i + 1} for scroll height testing.`,
      reply_to: null,
      private: false,
    }),
  );

  await openFixtureApp(page, {
    command(command) {
      if (command.type === "subscribe_task") {
        const base = respond(command, 0);
        if (base.type !== "task_snapshot") throw new Error("expected task snapshot");
        return {
          ...base,
          goal_text: "测试长对话滚动、跨消息选择与边界避让",
          agents: [
            {
              id: assistantId,
              role: "assistant",
              title: "Assistant",
              parent_id: null,
              status: "running",
              instruction: "",
              result: "",
            },
          ],
          messages,
        };
      }
      if (command.type === "get_task_chat") {
        return { type: "task_chat", task_id: command.task_id, messages };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const toolbar = page.getByRole("toolbar", { name: "Selection actions" });
  const msgMenu = page.getByRole("menu", { name: "Message actions" });
  const stream = page.locator(".chat-stream");

  // 1. Cross-message selection does NOT open floating toolbar
  await page.evaluate(() => {
    const a = document.querySelector("#chat-message-msg-17 [data-quote-content]")!;
    const b = document.querySelector("#chat-message-msg-18 [data-quote-content]")!;
    const range = document.createRange();
    range.setStart(a.firstChild!, 0);
    range.setEnd(b.lastChild!, b.lastChild!.textContent!.length);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
  });
  await page.waitForTimeout(100);
  await expect(toolbar).toHaveCount(0);

  // 2. Right-click menu closes floating toolbar without overlap
  await selectSubstring(page.locator("#chat-message-msg-18 [data-quote-content]"), "token-18");
  await expect(toolbar).toBeVisible();
  await page.locator("#chat-message-msg-18").dispatchEvent("contextmenu", {
    bubbles: true,
    cancelable: true,
    clientX: 240,
    clientY: 260,
  });
  await expect(msgMenu).toBeVisible();
  await expect(toolbar).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(msgMenu).toHaveCount(0);

  // 3. Escape hides floating toolbar
  await selectSubstring(page.locator("#chat-message-msg-17 [data-quote-content]"), "token-17");
  await expect(toolbar).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(toolbar).toHaveCount(0);

  // 4. Scroll hides floating toolbar
  await selectSubstring(page.locator("#chat-message-msg-16 [data-quote-content]"), "token-16");
  await expect(toolbar).toBeVisible();
  await stream.evaluate((el) => {
    el.scrollTop = 0;
  });
  await expect(toolbar).toHaveCount(0);

  // 5. Top boundary: selecting text at the very top flips placement to "below" and stays inside viewport
  await expect(page.locator(".jump-bottom")).toBeVisible();
  await selectSubstring(page.locator("#chat-message-goal .user-markdown"), "测试长对话滚动");
  await expect(toolbar).toBeVisible();
  const topPlacement = await toolbar.getAttribute("data-placement");
  const [barBoxTop, streamBox] = await Promise.all([toolbar.boundingBox(), stream.boundingBox()]);
  expect(barBoxTop).not.toBeNull();
  expect(streamBox).not.toBeNull();
  expect(topPlacement).toBe("below");
  expect(barBoxTop!.y).toBeGreaterThanOrEqual(streamBox!.y);

  // 6. Avoid overlap with `.jump-bottom` ("Latest") button
  const jumpBtn = page.locator(".jump-bottom");
  await expect(jumpBtn).toBeVisible();
  let jumpBox = (await jumpBtn.boundingBox())!;

  // Find a message whose text sits right near/behind the Latest button vertically;
  // if scrollTop = 0 happens to align the Latest button over inter-message spacing,
  // nudge scrollTop slightly so msg-5 sits directly behind it.
  const findTargetNearJump = () =>
    page.evaluate((jumpCenterY) => {
      for (let i = 1; i <= 18; i++) {
        const el = document.querySelector(`#chat-message-msg-${i} [data-quote-content]`);
        if (!el) continue;
        const rect = el.getBoundingClientRect();
        if (rect.top <= jumpCenterY && rect.bottom >= jumpCenterY - 30) {
          return i;
        }
      }
      return -1;
    }, jumpBox.y + jumpBox.height / 2);

  let targetMsgIndex = await findTargetNearJump();
  if (targetMsgIndex < 0) {
    await page.evaluate((jumpCenterY) => {
      const scroller = document.querySelector(".chat-stream");
      const msg5 = document.querySelector("#chat-message-msg-5 [data-quote-content]");
      if (!scroller || !msg5) return;
      const rect = msg5.getBoundingClientRect();
      scroller.scrollTop += rect.top + rect.height / 2 - jumpCenterY;
      scroller.dispatchEvent(new Event("scroll"));
    }, jumpBox.y + jumpBox.height / 2);
    await expect(jumpBtn).toBeVisible();
    jumpBox = (await jumpBtn.boundingBox())!;
    targetMsgIndex = await findTargetNearJump();
  }

  expect(targetMsgIndex).toBeGreaterThan(0);
  await selectSubstring(
    page.locator(`#chat-message-msg-${targetMsgIndex} [data-quote-content]`),
    `token-${targetMsgIndex}`,
  );
  await expect(toolbar).toBeVisible();
  const barBoxNearJump = (await toolbar.boundingBox())!;
  const overlapsJump =
    barBoxNearJump.x < jumpBox.x + jumpBox.width &&
    barBoxNearJump.x + barBoxNearJump.width > jumpBox.x &&
    barBoxNearJump.y < jumpBox.y + jumpBox.height &&
    barBoxNearJump.y + barBoxNearJump.height > jumpBox.y;
  expect(overlapsJump).toBe(false);

  // 7. Selection collapse hides floating toolbar
  await page.evaluate(() => window.getSelection()?.removeAllRanges());
  await expect(toolbar).toHaveCount(0);
});
