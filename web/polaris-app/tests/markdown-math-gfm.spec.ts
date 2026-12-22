import { expect, test } from "@playwright/test";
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
    title: "Math Assistant",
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
    instruction: "Plain markdown worker",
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
    timestamp: "2026-12-20T13:30:00Z",
    deliveries: [],
    ...partial,
  };
}

async function openTaskWithMessages(
  page: Parameters<typeof openFixtureApp>[0],
  messages: ChatMessage[],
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
          goal_text: runningTask,
          progress: {
            steps: 2,
            tokens_used: 300,
            wall_clock_secs: 10,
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

test("renders KaTeX MathML inline/display math, protects underscores/backslashes, skips currency & code, and stays 100% offline", async ({ page }) => {
  const externalRequests: string[] = [];
  page.on("request", (req) => {
    const url = req.url();
    if (!url.startsWith("http://127.0.0.1") && !url.startsWith("http://localhost") && !url.startsWith("data:") && !url.startsWith("blob:")) {
      externalRequests.push(url);
    }
  });

  const payload = [
    "行内：误差和为 $x_i + x_j$，预算 $100。",
    "",
    "反转顺序：预算 $100，误差和为 $x_i + x_j$，区间 $100 - $200，路径 $HOME/$PATH。",
    "",
    "括号语法：\\(a_1 + a_2\\)。",
    "",
    "$$",
    "\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}",
    "$$",
    "",
    "\\[",
    "\\begin{aligned}",
    "a &= b + c \\\\",
    "d &= e + f",
    "\\end{aligned}",
    "\\]",
    "",
    "代码保护：`$x_i + x_j$` 保持原样。",
    "",
    "```tex",
    "$$\\frac{1}{2}$$",
    "```",
    "",
    "容错测试：$\\frac{1$",
  ].join("\n");

  await openTaskWithMessages(page, [
    makeMsg({
      id: "math-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator('[aria-label="Math Assistant"] #chat-message-math-msg');
  await expect(msgRow).toBeVisible();

  // Zero <em> caused by marked eating _i + x_
  await expect(msgRow.locator("em")).toHaveCount(0);

  // Inline MathML formulas rendered (3 valid inline: $x_i + x_j$ twice + \(a_1 + a_2\))
  const inlineMaths = msgRow.locator(".math-inline math");
  await expect(inlineMaths).toHaveCount(3);
  await expect(inlineMaths.nth(0).locator("msub")).toHaveCount(2);
  await expect(inlineMaths.nth(2).locator("msub")).toHaveCount(2);

  // Block display MathML formulas rendered (integral + aligned)
  const blockMaths = msgRow.locator(".math-block math[display='block']");
  await expect(blockMaths).toHaveCount(2);
  await expect(blockMaths.nth(0).locator("mfrac")).toHaveCount(1);
  await expect(blockMaths.nth(0).locator("msqrt")).toHaveCount(1);
  // Aligned environment preserved \\ and produced 2 table rows
  await expect(blockMaths.nth(1).locator("mtable mtr")).toHaveCount(2);

  // No <annotation> or <semantics> leaked into DOM
  await expect(msgRow.locator("annotation, semantics")).toHaveCount(0);
  // Visible text of first math should NOT duplicate raw TeX x_i + x_j
  await expect(inlineMaths.nth(0)).not.toContainText("x_i");

  // Currency and shell vars stayed untouched literal text
  await expect(msgRow).toContainText("预算 $100。");
  await expect(msgRow).toContainText("区间 $100 - $200");
  await expect(msgRow).toContainText("路径 $HOME/$PATH。");

  // Inline and fenced code blocks stayed literal code
  await expect(msgRow.locator("p code").filter({ hasText: "$x_i + x_j$" })).toHaveCount(1);
  await expect(msgRow.locator("pre code")).toContainText("$$\\frac{1}{2}$$");

  // Syntax error formula falls back gracefully without crashing
  await expect(msgRow.locator("code.math-fallback")).toContainText("$\\frac{1$");

  // 100% offline: no external CDN/font requests
  expect(externalRequests).toEqual([]);
});

test("renders GFM task list checkboxes safely and blocks raw HTML inputs & math XSS", async ({ page }) => {
  const payload = [
    "- [x] 已完成：校准能量刻度",
    "- [ ] 待处理：补跑系统误差回归",
    "",
    "1. [x] 宽松清单已完成",
    "",
    "2. [ ] 宽松清单待处理",
    "",
    "Raw inputs must be stripped: <input type=\"text\" value=\"phish\"> <input type=\"password\"> <input type=\"checkbox\"> <input type=\"checkbox\" disabled>",
    "",
    "Math XSS must be neutralized: $\\href{javascript:alert(1)}{click}$ and $\\text{ok } <script>alert(1)</script>$.",
  ].join("\n");

  await openTaskWithMessages(page, [
    makeMsg({
      id: "task-list-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator('[aria-label="Math Assistant"] #chat-message-task-list-msg');
  await expect(msgRow).toBeVisible();

  // Only the 4 genuine GFM task checkboxes remain
  const inputs = msgRow.locator("input");
  await expect(inputs).toHaveCount(4);

  for (let i = 0; i < 4; i += 1) {
    const cb = inputs.nth(i);
    await expect(cb).toHaveAttribute("type", "checkbox");
    await expect(cb).toBeDisabled();
    await expect(cb).toHaveClass(/task-list-checkbox/);
  }
  await expect(inputs.nth(0)).toBeChecked();
  await expect(inputs.nth(1)).not.toBeChecked();
  await expect(inputs.nth(2)).toBeChecked();
  await expect(inputs.nth(3)).not.toBeChecked();

  // Task list items hide default bullet
  const firstTaskLi = msgRow.locator("li.task-list-item").first();
  await expect(firstTaskLi).toHaveClass(/task-list-item-done/);
  const listStyle = await firstTaskLi.evaluate((el) => getComputedStyle(el).listStyleType);
  expect(listStyle).toBe("none");

  // No javascript: links or script tags anywhere
  await expect(msgRow.locator("script")).toHaveCount(0);
  await expect(msgRow.locator("[href^='javascript:']")).toHaveCount(0);
});

test("preserves GFM table column alignment and H1-H4 visual heading hierarchy", async ({ page }) => {
  const payload = [
    "# 一级标题：实验报告",
    "## 二级标题：指标汇总",
    "### 三级标题：分通道误差",
    "#### 四级标题：备注说明",
    "",
    "| 通道 | 状态 | 耗时 (ms) |",
    "|:---|:---:|---:|",
    "| Channel A | PASS | 12.4 |",
    "| Channel B | WARN | 148.0 |",
    "",
    "<p align=\"right\">Non-table align stripped</p>",
  ].join("\n");

  await openTaskWithMessages(page, [
    makeMsg({
      id: "table-heading-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator('[aria-label="Math Assistant"] #chat-message-table-heading-msg');
  await expect(msgRow).toBeVisible();

  // Heading hierarchy: H1 > H2 > H3 > H4
  const sizes = await msgRow.evaluate((root) => {
    const getSize = (sel: string) => {
      const el = root.querySelector(sel);
      return el ? parseFloat(getComputedStyle(el).fontSize) : 0;
    };
    return {
      h1: getSize("h1"),
      h2: getSize("h2"),
      h3: getSize("h3"),
      h4: getSize("h4"),
    };
  });
  expect(sizes.h1).toBeGreaterThan(sizes.h2);
  expect(sizes.h2).toBeGreaterThan(sizes.h3);
  expect(sizes.h3).toBeGreaterThan(sizes.h4);

  // Table alignment attributes and computed text-align
  const ths = msgRow.locator("thead th");
  await expect(ths.nth(0)).toHaveAttribute("align", "left");
  await expect(ths.nth(1)).toHaveAttribute("align", "center");
  await expect(ths.nth(2)).toHaveAttribute("align", "right");

  const tds = msgRow.locator("tbody tr").first().locator("td");
  await expect(tds.nth(0)).toHaveAttribute("align", "left");
  await expect(tds.nth(1)).toHaveAttribute("align", "center");
  await expect(tds.nth(2)).toHaveAttribute("align", "right");

  const cellStyles = await msgRow.evaluate((root) => {
    const cells = Array.from(root.querySelectorAll("tbody tr:first-child td"));
    return cells.map((el) => ({
      align: getComputedStyle(el).textAlign,
      num: getComputedStyle(el).fontVariantNumeric,
    }));
  });
  expect(cellStyles[0].align).toBe("left");
  expect(cellStyles[1].align).toBe("center");
  expect(cellStyles[2].align).toBe("right");
  expect(cellStyles[2].num).toContain("tabular-nums");

  // Non-table align attribute stripped
  const rawP = msgRow.locator("p").filter({ hasText: "Non-table align stripped" });
  await expect(rawP).toHaveCount(1);
  await expect(rawP).not.toHaveAttribute("align", "right");
});

test("renders math cleanly inside callouts, details, tables, and plain non-rich messages without entity-chip corruption", async ({ page }) => {
  const richContent = [
    "> [!NOTE] 误差分析",
    "> 通道噪声为 $\\sigma_i = \\sqrt{x_i}$。",
    "",
    "<details>",
    "<summary>推导细节</summary>",
    "$$",
    "E = mc^2",
    "$$",
    "</details>",
    "",
    "| 指标 | 公式 |",
    "|:---|:---:|",
    "| 哈希常量 | $\\text{deadbeef} + x_1$ |",
  ].join("\n");

  const plainContent = [
    "- [x] Plain mode checkbox",
    "",
    "Plain mode math: $a_1 + b_2$",
  ].join("\n");

  await openTaskWithMessages(page, [
    makeMsg({
      id: "rich-combo",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: richContent,
      reply_to: null,
      private: false,
    }),
    makeMsg({
      id: "plain-combo",
      seq: 2,
      sender: { type: "role", role: assistantId },
      recipients: [workerId],
      kind: "message",
      content: plainContent,
      reply_to: null,
      private: false,
    }),
  ]);

  const richRow = page.locator('[aria-label="Math Assistant"] #chat-message-rich-combo');
  await expect(richRow).toBeVisible();
  await expect(richRow.locator("blockquote.callout-note .math-inline math")).toHaveCount(1);

  await richRow.locator("details summary").click();
  await expect(richRow.locator("details .math-block math[display='block']")).toHaveCount(1);

  // Hex token inside math must NOT become a commit entity chip
  await expect(richRow.locator("td .math-inline math")).toHaveCount(1);
  await expect(richRow.locator(".entity-chip")).toHaveCount(0);

  // Switch to Group Chat tab (plain non-rich mode) and verify checkbox + math also work
  await page.getByRole("tablist", { name: "Switch channel" }).getByRole("tab", { name: /Group/ }).click();
  const workerRow = page.locator("#chat-message-plain-combo");
  await expect(workerRow).toBeVisible();
  await expect(workerRow.locator("input.task-list-checkbox[disabled]")).toBeChecked();
  await expect(workerRow.locator(".math-inline math")).toHaveCount(1);
});
