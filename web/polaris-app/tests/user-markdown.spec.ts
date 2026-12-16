import { expect, test, type Locator } from "@playwright/test";
import type { ChatMessage, Command } from "../src/lib/protocol/generated";
import { openFixtureApp, respond, runningTask } from "./app-fixture";

const taskId = "layout-task-0";
const tick = String.fromCharCode(96);
const code = (value: string, width = 1) => tick.repeat(width) + value + tick.repeat(width);
const codeBody = [
  "请复查本次演练。",
  "先读取 " + code("config.toml") + "，再核对参数。",
  "开始检查🔬" + code("reader") + "和" + code("writer") + "，缓冲区是" + code("8192") + "。",
  "最后复查" + code("parse") + "、" + code("emit") + "和" + code(" fmt " + tick + "id" + tick + " ", 2) + "。",
].join("\n");

const image = {
  mime: "png" as const,
  data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC",
};

function user(content: string, id = "seed", seq = 1): ChatMessage {
  return {
    id, seq, task_id: taskId, timestamp: "2026-12-14T11:00:00Z",
    sender: { type: "user" }, kind: "message", content, recipients: [], reply_to: null,
    quote: null, private: false, deliveries: [],
  };
}

function snapshot(id: string, messages: ChatMessage[], goal: string) {
  const base = respond({ type: "subscribe_task", task_id: id }, 0);
  if (base.type !== "task_snapshot") throw new Error("expected task snapshot");
  return { ...base, goal_text: goal, messages };
}

async function selectText(body: Locator, from: number, through: number, start?: number, end?: number) {
  return body.evaluate((element, { from, through, start, end }) => {
    const display = element.querySelectorAll("code");
    const a = display[from].firstChild!;
    const b = display[through].firstChild!;
    const range = document.createRange();
    range.setStart(a, start ?? 0);
    range.setEnd(b, end ?? b.textContent!.length);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    return selection.toString();
  }, { from, through, start, end });
}

test("renders sent inline code but sends and quotes the exact original text", async ({ page, context, browserName }) => {
  await context.grantPermissions(browserName === "webkit" ? ["clipboard-read"] : ["clipboard-read", "clipboard-write"]);
  const captured: Extract<Command, { type: "send_message" }>[] = [];
  const messages: ChatMessage[] = [];
  const firstGoal = "启动 " + code("runner") + "\r\n观察下一行 " + code("reviewer");
  await openFixtureApp(page, { command(command) {
    if (command.type === "subscribe_task") return snapshot(command.task_id, messages, firstGoal);
    if (command.type === "get_task_chat") return { type: "task_chat", task_id: command.task_id, messages };
    if (command.type === "send_message") {
      captured.push(command);
      const row = user(command.content, command.message_id, messages.length + 1);
      messages.push({ ...row, quote: command.quote ?? null });
      return { type: "ok", correlation: 0 };
    }
  } });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const goal = page.locator("#chat-message-goal .user-markdown");
  await expect(goal.locator("code")).toHaveText(["runner", "reviewer"]);
  await expect(goal).toHaveCSS("font-size", "14px");
  await expect(goal).toHaveCSS("line-height", "22.68px");
  expect(await goal.textContent()).toBe("启动 runner\r\n观察下一行 reviewer");

  const textbox = page.getByRole("textbox", { name: "Chat message" });
  await textbox.fill(codeBody);
  await expect(textbox).toHaveValue(codeBody);
  await textbox.press("Enter");
  await expect.poll(() => captured.length).toBe(1);
  expect(captured[0].content).toBe(codeBody);
  const row = page.locator("#chat-message-" + captured[0].message_id);
  const body = row.locator(".user-markdown");
  await expect(body.locator("code")).toHaveText(["config.toml", "reader", "writer", "8192", "parse", "emit", "fmt " + tick + "id" + tick]);
  expect(await body.textContent()).toBe([
    "请复查本次演练。",
    "先读取 config.toml，再核对参数。",
    "开始检查🔬reader和writer，缓冲区是8192。",
    "最后复查parse、emit和fmt " + tick + "id" + tick + "。",
  ].join("\n"));

  const menu = page.getByRole("menu", { name: "Message actions" });
  const quote = page.locator('[aria-label="Pending quote"]');
  const contextmenu = async () => row.dispatchEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 200, clientY: 200 });
  await contextmenu();
  await menu.getByRole("menuitem", { name: "Copy message" }).click();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(codeBody);

  expect(await selectText(body, 1, 1, 1, 5)).toBe("eade");
  await contextmenu();
  await menu.getByRole("menuitem", { name: "Quote selection" }).click();
  await expect(quote.locator("blockquote")).toHaveText("eade");
  await quote.getByRole("button", { name: "Remove quote" }).click();

  expect(await selectText(body, 1, 2)).toBe("reader和writer");
  await contextmenu();
  await menu.getByRole("menuitem", { name: "Copy selection" }).click();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("reader和writer");
  expect(await selectText(body, 1, 2)).toBe("reader和writer");
  await contextmenu();
  await menu.getByRole("menuitem", { name: "Quote selection" }).click();
  const originalExcerpt = code("reader") + "和" + code("writer");
  await expect(quote.locator("blockquote")).toHaveText(originalExcerpt);
  await textbox.fill("核对该段。");
  await textbox.press("Enter");
  await expect.poll(() => captured.length).toBe(2);
  expect(captured[1].quote).toEqual({
    source: { type: "message", message_id: captured[0].message_id },
    text: originalExcerpt,
  });

  // Exact source slices work for the initial task text as well.
  const selected = await goal.evaluate((element) => {
    const range = document.createRange();
    range.selectNodeContents(element);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    return selection.toString();
  });
  expect(selected).toBe("启动 runner\r\n观察下一行 reviewer");
  await page.locator("#chat-message-goal").dispatchEvent("contextmenu", { bubbles: true, cancelable: true });
  await menu.getByRole("menuitem", { name: "Quote selection" }).click();
  expect(await quote.locator("blockquote").textContent()).toBe(firstGoal);
});

test("keeps unsupported markup inert, existing conversation links actionable and pasted images intact", async ({ page }) => {
  const target = "550e8400-e29b-41d4-a716-446655440000";
  const link = "polaris://conversation/" + target;
  const remote = "https://untrusted-image.invalid/pixel";
  const host = new URL(remote).host;
  const seenRequests: string[] = [];
  await page.route("**://" + host + "/**", async route => {
    seenRequests.push(route.request().url());
    await route.abort();
  });
  const fence = tick.repeat(3);
  const note = [
    "文字 " + code("safe") + "、" + code(" fmt " + tick + "id" + tick + " ", 2) + "，链接 " + link,
    "上面的链接在代码中不跳转：" + code(link),
    "",
    "# Literal heading",
    "- Literal list: **not bold**",
    "![tracking](" + remote + ") [script](javascript:alert(1))",
    "",
    "<img src='" + remote + "' onerror='alert(1)'>",
    "",
    fence + "js",
    "const literal = " + code("not rendered"),
    fence,
    "",
    "Escaped: \\" + tick + " literal",
    "",
    "Unmatched " + tick + " remains literal.",
    "Next line contains " + code("valid") + ".",
  ].join("\n");
  const initial = { ...user(note), images: [image] };
  const opened: string[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === "subscribe_task") {
      opened.push(command.task_id);
      return snapshot(command.task_id, command.task_id === taskId ? [initial] : [], command.task_id === taskId ? runningTask : "Target task");
    }
    if (command.type === "get_task_chat") {
      return { type: "task_chat", task_id: command.task_id, messages: command.task_id === taskId ? [initial] : [] };
    }
  } });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const row = page.locator("#chat-message-seed");
  const body = row.locator(".user-markdown");
  await expect(body.locator("code")).toHaveText(["safe", "fmt " + tick + "id" + tick, link, "valid"]);
  await expect(body.locator("img,script,h1,ul,strong,pre")).toHaveCount(0);
  await expect(body.locator("a")).toHaveCount(1);
  const expected = note
    .replace(code("safe"), "safe")
    .replace(code(" fmt " + tick + "id" + tick + " ", 2), "fmt " + tick + "id" + tick)
    .replace(code(link), link)
    .replace(code("valid"), "valid")
    .replace("\\" + tick, tick);
  expect(await body.textContent()).toBe(expected);
  expect(await body.evaluate(node => getComputedStyle(node).whiteSpace)).toBe("pre-wrap");
  await expect(row.getByLabel("Attached images").getByRole("img")).toHaveAttribute("src", "data:image/png;base64," + image.data);
  expect(seenRequests).toEqual([]);

  const anchor = body.getByRole("link", { name: link, exact: true });
  await expect(anchor).toHaveAttribute("href", link);
  await anchor.click();
  await expect.poll(() => opened).toEqual([taskId, target]);
});
