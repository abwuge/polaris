import { readFile } from "node:fs/promises";
import { expect, test, type Page } from "@playwright/test";
import type { AgentNode, ChatMessage } from "../src/lib/protocol/generated";
import { openFixtureApp, runningTask } from "./app-fixture";
import { loadLiveChineseLocalePlugin } from "./live-locale";

const taskId = "layout-task-0";
const assistantId = "assistant";

const agents: AgentNode[] = [
  {
    id: assistantId,
    task_id: taskId,
    parent_id: null,
    role: "assistant",
    model_binding: null,
    title: "Reading Assistant",
    instruction: "",
    verification: null,
    status: "succeeded",
    result: "",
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
    timestamp: "2026-12-21T13:00:00Z",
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
  return page.evaluate(
    () => (window as unknown as { __copiedTexts: string[] }).__copiedTexts ?? [],
  );
}

async function openThread(
  page: Page,
  messages: ChatMessage[],
  opts?: { enableZhLocale?: boolean },
) {
  const zhPlugin = opts?.enableZhLocale ? loadLiveChineseLocalePlugin() : null;

  await openFixtureApp(page, {
    command(command) {
      if (command.type === "list_plugins" && zhPlugin) {
        return {
          type: "plugin_list",
          plugins: [
            {
              manifest: zhPlugin.manifest,
              enabled: true,
              incompatible: false,
              config: {},
              error: null,
            },
          ],
        };
      }
      if (command.type === "get_plugin_web" && zhPlugin && command.id === zhPlugin.manifest.id) {
        return {
          type: "plugin_web",
          id: zhPlugin.manifest.id,
          source: zhPlugin.source,
        };
      }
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
            tokens_used: 120,
            wall_clock_secs: 4,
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

  if (zhPlugin) {
    await page.evaluate(() => {
      localStorage.setItem("polaris.locale", "zh-CN");
    });
    await page.reload();
  }

  await page
    .locator('[data-section="recent"] .task-item')
    .filter({ hasText: runningTask })
    .click();
}

test("highlights multi-language & diff code offline, preserves exact text, skips oversized blocks, and stays compatible with Find & Selection Quote", async ({
  page,
}) => {
  await installClipboardSpy(page);

  const externalRequests: string[] = [];
  page.on("request", (req) => {
    const url = req.url();
    if (
      !url.startsWith("http://127.0.0.1") &&
      !url.startsWith("http://localhost") &&
      !url.startsWith("data:") &&
      !url.startsWith("blob:")
    ) {
      externalRequests.push(url);
    }
  });

  const rustSnippet = [
    "#[derive(Debug)]",
    "// Fetch items offline",
    "pub async fn fetch_items<'a>(limit: usize) -> Result<Vec<&'a str>, Error> {",
    '    let label = "polaris";',
    "    println!(\"{} {}\", label, limit);",
    "    Ok(vec![label])",
    "}",
  ].join("\n");

  const diffSnippet = [
    "diff --git a/src/lib.rs b/src/lib.rs",
    "--- a/src/lib.rs",
    "+++ b/src/lib.rs",
    "@@ -10,3 +10,4 @@ fn main()",
    " let keep = true;",
    "-let old_val = 1;",
    "+let new_val = 2;",
  ].join("\n");

  const svelteSnippet = [
    '<script lang="ts">',
    "  const count: number = 42;",
    "</script>",
    "{#if count > 0}",
    '  <div class="badge">{count}</div>',
    "{/if}",
    "<style>",
    "  .badge { color: #60a5fa; }",
    "</style>",
  ].join("\n");

  const sqlSnippet = "SELECT id, name FROM tasks WHERE status = 'running' LIMIT 10;";
  const jsonSnippet = '{"name": "polaris", "count": 3, "enabled": true}';
  const yamlSnippet = "service:\n  port: 8080\n  enabled: true # comment";
  const tomlSnippet = '[package]\nname = "polaris"\nedition = "2024"';

  // > 50 KB oversized block must safely skip lexing
  const oversizedSnippet = Array.from(
    { length: 600 },
    (_, i) => `const entry_${i} = "${"x".repeat(80)}";`,
  ).join("\n");
  expect(oversizedSnippet.length).toBeGreaterThan(50_000);

  const payload = [
    "```rust",
    rustSnippet,
    "```",
    "",
    "```diff",
    diffSnippet,
    "```",
    "",
    "```svelte",
    svelteSnippet,
    "```",
    "",
    "```sql",
    sqlSnippet,
    "```",
    "",
    "```json",
    jsonSnippet,
    "```",
    "",
    "```yaml",
    yamlSnippet,
    "```",
    "",
    "```toml",
    tomlSnippet,
    "```",
    "",
    "```ts",
    oversizedSnippet,
    "```",
  ].join("\n");

  await openThread(page, [
    makeMsg({
      id: "hl-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator("#chat-message-hl-msg");
  await expect(msgRow).toBeVisible();

  // 1. Rust syntax highlighting tokens & exact textContent preservation
  const rustBlock = msgRow.locator('.code-block[data-code-lang="rust"]');
  const rustCode = rustBlock.locator("pre > code");
  await expect(rustCode).toHaveClass("language-rust");
  await expect(rustCode).toHaveAttribute("data-highlighted", "true");
  await expect(rustCode.locator(".tok-attr").first()).toContainText("#[derive(Debug)]");
  await expect(rustCode.locator(".tok-comment").first()).toContainText("// Fetch items offline");
  await expect(rustCode.locator(".tok-keyword").first()).toHaveText("pub");
  await expect(rustCode.locator(".tok-string").first()).toContainText('"polaris"');
  await expect(rustCode.locator(".tok-function").filter({ hasText: "println!" })).toHaveCount(1);
  await expect(rustBlock.locator(".code-block-lines")).toHaveText("7 lines");

  const rustTextContent = await rustCode.evaluate((el) =>
    (el.textContent ?? "").replace(/\r?\n$/, ""),
  );
  expect(rustTextContent).toBe(rustSnippet);

  // Copy button copies exact original Rust snippet
  await rustBlock.locator('[data-code-action="copy"]').click();
  expect((await readCopiedTexts(page)).at(-1)).toBe(rustSnippet);

  // 2. Diff highlighting (+ green, - red, @@ blue, meta) & theme contrast
  const diffBlock = msgRow.locator('.code-block[data-code-lang="diff"]');
  const diffCode = diffBlock.locator("pre > code");
  await expect(diffCode).toHaveAttribute("data-highlighted", "true");
  await expect(diffCode.locator(".tok-diff-meta")).toHaveCount(3);
  await expect(diffCode.locator(".tok-diff-hunk")).toHaveCount(1);
  await expect(diffCode.locator(".tok-diff-del")).toHaveCount(1);
  await expect(diffCode.locator(".tok-diff-add")).toHaveCount(1);

  const diffTextContent = await diffCode.evaluate((el) =>
    (el.textContent ?? "").replace(/\r?\n$/, ""),
  );
  expect(diffTextContent).toBe(diffSnippet);
  await diffBlock.locator('[data-code-action="copy"]').click();
  expect((await readCopiedTexts(page)).at(-1)).toBe(diffSnippet);

  await page.evaluate(() => {
    document.documentElement.dataset.theme = "dark";
  });
  const darkColors = await diffCode.evaluate((el) => ({
    add: getComputedStyle(el.querySelector(".tok-diff-add")!).color,
    del: getComputedStyle(el.querySelector(".tok-diff-del")!).color,
    hunk: getComputedStyle(el.querySelector(".tok-diff-hunk")!).color,
  }));
  expect(darkColors.add).not.toBe(darkColors.del);
  expect(darkColors.add).not.toBe(darkColors.hunk);
  expect(darkColors.del).not.toBe(darkColors.hunk);

  // Switch to light theme -> semantic colors adapt cleanly
  await page.evaluate(() => {
    document.documentElement.dataset.theme = "light";
  });
  const lightColors = await diffCode.evaluate((el) => ({
    add: getComputedStyle(el.querySelector(".tok-diff-add")!).color,
    del: getComputedStyle(el.querySelector(".tok-diff-del")!).color,
    hunk: getComputedStyle(el.querySelector(".tok-diff-hunk")!).color,
  }));
  expect(lightColors.add).not.toBe(darkColors.add);
  expect(lightColors.add).not.toBe(lightColors.del);
  expect(lightColors.add).not.toBe(lightColors.hunk);

  // 3. Svelte, SQL, JSON, YAML, TOML all highlighted cleanly
  for (const lang of ["svelte", "sql", "json", "yaml", "toml"]) {
    const code = msgRow.locator(`.code-block[data-code-lang="${lang}"] pre > code`);
    await expect(code).toHaveAttribute("data-highlighted", "true");
    expect(await code.locator("span[class^='tok-']").count()).toBeGreaterThan(0);
  }

  // 4. Oversized > 50 KB block skips highlighting safely yet still copies in full
  const oversizedBlock = msgRow.locator('.code-block[data-code-lang="ts"]');
  const oversizedCode = oversizedBlock.locator("pre > code");
  await expect(oversizedCode).not.toHaveAttribute("data-highlighted", "true");
  await expect(oversizedCode.locator("span")).toHaveCount(0);
  await oversizedBlock.locator('[data-code-action="copy"]').click();
  expect((await readCopiedTexts(page)).at(-1)).toBe(oversizedSnippet);

  // 5. In-conversation Find highlights across highlighted token spans
  await page.keyboard.press("ControlOrMeta+f");
  const findInput = page.getByRole("searchbox", { name: "Search conversation" });
  await expect(findInput).toBeVisible();
  await findInput.fill("pub async fn fetch_items");
  await expect(page.locator(".find-counter")).toContainText("1 / 1");
  const highlightSizes = await page.evaluate(() => ({
    all: CSS.highlights.get("polaris-find")?.size ?? 0,
    current: CSS.highlights.get("polaris-find-current")?.size ?? 0,
  }));
  expect(highlightSizes.all).toBeGreaterThanOrEqual(1);
  expect(highlightSizes.current).toBe(1);
  await page.keyboard.press("Escape");

  // 6. Selection quote toolbar works across syntax-highlighted spans
  await rustCode.evaluate((codeEl) => {
    const kw = codeEl.querySelector(".tok-keyword")!;
    const fnEl = codeEl.querySelector(".tok-function")!;
    const range = document.createRange();
    range.setStart(kw.firstChild!, 0);
    range.setEnd(fnEl.firstChild!, fnEl.textContent!.length);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event("selectionchange"));
  });
  const selToolbar = page.getByRole("toolbar", { name: "Selection actions" });
  await expect(selToolbar).toBeVisible();
  await selToolbar.getByRole("button", { name: "Copy" }).click();
  expect((await readCopiedTexts(page)).at(-1)).toContain("pub async fn fetch_items");

  expect(externalRequests).toEqual([]);
});

test("long code block supports collapse/expand with bottom summary bar, preserves wrap/copy, and auto-expands on Find jump", async ({
  page,
}) => {
  await installClipboardSpy(page);

  const shortLines = Array.from({ length: 5 }, (_, i) => `const s${i + 1} = ${i + 1};`).join("\n");
  const longLines = Array.from({ length: 36 }, (_, i) =>
    i === 33
      ? "const UNIQUE_DEEP_LINE_MARKER = 3400;"
      : `const line_${i + 1} = "value_${i + 1}_with_some_extra_length";`,
  ).join("\n");

  const payload = [
    "```ts",
    shortLines,
    "```",
    "",
    "```ts",
    longLines,
    "```",
  ].join("\n");

  await openThread(page, [
    makeMsg({
      id: "collapse-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator("#chat-message-collapse-msg");
  const blocks = msgRow.locator(".code-block");
  await expect(blocks).toHaveCount(2);

  // Short block (5 lines): line count shown, no collapse controls
  const shortBlock = blocks.nth(0);
  await expect(shortBlock.locator(".code-block-lines")).toHaveText("5 lines");
  await expect(shortBlock.locator('[data-code-action="collapse"]')).toHaveCount(0);
  await expect(shortBlock.locator(".code-block-expand-bar")).toHaveCount(0);

  // Long block (36 lines): expanded by default, collapse button & expand bar present
  const longBlock = blocks.nth(1);
  await expect(longBlock.locator(".code-block-lines")).toHaveText("36 lines");
  await expect(longBlock).toHaveClass(/is-collapsible/);
  await expect(longBlock).not.toHaveClass(/is-collapsed/);

  const collapseBtn = longBlock.locator('[data-code-action="collapse"]');
  const expandBar = longBlock.locator('[data-code-action="expand"]');
  await expect(collapseBtn).toHaveAttribute("aria-expanded", "true");
  await expect(collapseBtn).toContainText("Collapse");
  await expect(expandBar).toBeHidden();

  const expandedHeight = await longBlock
    .locator("pre")
    .evaluate((el) => el.getBoundingClientRect().height);
  expect(expandedHeight).toBeGreaterThan(320);

  // Collapse via header button
  await collapseBtn.click();
  await expect(longBlock).toHaveClass(/is-collapsed/);
  await expect(collapseBtn).toHaveAttribute("aria-expanded", "false");
  await expect(collapseBtn).toContainText("Expand");
  await expect(expandBar).toBeVisible();
  await expect(expandBar).toContainText("Show all 36 lines");

  await expect
    .poll(() => longBlock.locator("pre").evaluate((el) => el.getBoundingClientRect().height))
    .toBeLessThanOrEqual(220);

  // Copy & Wrap still work while collapsed
  await longBlock.locator('[data-code-action="copy"]').click();
  expect((await readCopiedTexts(page)).at(-1)).toBe(longLines);

  const wrapBtn = longBlock.locator('[data-code-action="wrap"]');
  await wrapBtn.click();
  await expect(longBlock).toHaveClass(/is-wrapped/);
  await wrapBtn.click();
  await expect(longBlock).not.toHaveClass(/is-wrapped/);

  // Expand back via bottom summary bar
  await expandBar.click();
  await expect(longBlock).not.toHaveClass(/is-collapsed/);
  await expect(collapseBtn).toHaveAttribute("aria-expanded", "true");
  await expect(expandBar).toBeHidden();

  // Collapse again, then find a deep token -> auto-expands the code block
  await collapseBtn.click();
  await expect(longBlock).toHaveClass(/is-collapsed/);
  await page.keyboard.press("ControlOrMeta+f");
  await page.getByRole("searchbox", { name: "Search conversation" }).fill("UNIQUE_DEEP_LINE_MARKER");
  await expect(longBlock).not.toHaveClass(/is-collapsed/);
  await expect(collapseBtn).toHaveAttribute("aria-expanded", "true");
});

test("Markdown table renders inside scrollable .md-table-block with Markdown & TSV copy and selection compatibility", async ({
  page,
}) => {
  await installClipboardSpy(page);

  const payload = [
    "| Feature | Status | Score |",
    "| :--- | :---: | ---: |",
    "| Syntax Highlight | Ready | 98 |",
    "| Pipe \\| Escape | Verified | 100 |",
  ].join("\n");

  await openThread(page, [
    makeMsg({
      id: "table-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const msgRow = page.locator("#chat-message-table-msg");
  const tableBlock = msgRow.locator(".md-table-block");
  await expect(tableBlock).toHaveCount(1);
  await expect(tableBlock.locator(".md-table-meta")).toHaveText("2 × 3");

  // Underlying table uses display: table inside .md-table-scroll (fixes display: block border glitch)
  const tableDisplay = await tableBlock
    .locator(".md-table-scroll > table")
    .evaluate((el) => getComputedStyle(el).display);
  expect(tableDisplay).toBe("table");

  // Copy as Markdown preserves GFM alignment & escapes pipe characters
  const mdBtn = tableBlock.locator('[data-table-action="copy-markdown"]');
  await expect(mdBtn).toHaveAccessibleName("Copy table as Markdown");
  await mdBtn.click();
  await expect(mdBtn).toHaveAttribute("data-copied", "1");
  await expect(mdBtn).toContainText("Copied");
  expect((await readCopiedTexts(page)).at(-1)).toBe(
    [
      "| Feature | Status | Score |",
      "| :--- | :---: | ---: |",
      "| Syntax Highlight | Ready | 98 |",
      "| Pipe \\| Escape | Verified | 100 |",
    ].join("\n"),
  );

  // Copy as TSV produces Excel / Feishu / Notion-ready tab-separated rows
  const tsvBtn = tableBlock.locator('[data-table-action="copy-tsv"]');
  await expect(tsvBtn).toHaveAccessibleName("Copy table as TSV");
  await tsvBtn.click();
  await expect(tsvBtn).toHaveAttribute("data-copied", "1");
  await expect(tsvBtn).toContainText("Copied");
  expect((await readCopiedTexts(page)).at(-1)).toBe(
    [
      "Feature\tStatus\tScore",
      "Syntax Highlight\tReady\t98",
      "Pipe | Escape\tVerified\t100",
    ].join("\n"),
  );

  // Selection toolbar works on table cell text
  await tableBlock.locator("tbody tr:first-child td:first-child").evaluate((cell) => {
    const range = document.createRange();
    range.selectNodeContents(cell);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    document.dispatchEvent(new Event("selectionchange"));
  });
  await expect(page.getByRole("toolbar", { name: "Selection actions" })).toBeVisible();
});

test("Mermaid fullscreen dialog supports toolbar/wheel/keyboard zoom, drag pan, reset, copy source, and themed SVG export", async ({
  page,
}) => {
  await installClipboardSpy(page);

  const diagramSource = "flowchart LR\n  A[Client] --> B[Polaris]\n  B --> C[Result]";
  const payload = ["```mermaid", diagramSource, "```"].join("\n");

  await openThread(page, [
    makeMsg({
      id: "mermaid-modal-msg",
      seq: 1,
      sender: { type: "role", role: assistantId },
      recipients: [],
      kind: "delivery",
      content: payload,
      reply_to: null,
      private: false,
    }),
  ]);

  const diagram = page.locator('#chat-message-mermaid-modal-msg [data-rich-block="mermaid"]');
  await expect(diagram.locator(".mermaid-canvas svg")).toBeVisible();

  // Open fullscreen preview modal
  await diagram.getByRole("button", { name: "Expand diagram" }).click({ force: true });
  const dialog = page.locator("dialog.mermaid-modal[open]");
  await expect(dialog).toBeVisible();

  const canvas = dialog.locator(".modal-canvas");
  const zoomReset = dialog.locator('[data-mermaid-action="zoom-reset"]');
  const zoomIn = dialog.locator('[data-mermaid-action="zoom-in"]');
  const zoomOut = dialog.locator('[data-mermaid-action="zoom-out"]');

  await expect(zoomReset).toHaveText("100%");
  await expect(canvas).toHaveAttribute("data-mermaid-zoom", "100");
  await expect(canvas).toHaveAttribute("data-mermaid-pan", "0,0");

  // Toolbar zoom in / out / reset
  await zoomIn.click();
  await expect(zoomReset).toHaveText("125%");
  await zoomOut.click();
  await zoomOut.click();
  await expect(zoomReset).toHaveText("75%");
  await zoomReset.click();
  await expect(zoomReset).toHaveText("100%");

  // Keyboard shortcuts +, -, 0
  await dialog.press("+");
  await expect(zoomReset).toHaveText("125%");
  await dialog.press("-");
  await expect(zoomReset).toHaveText("100%");
  await dialog.press("=");
  await expect(zoomReset).toHaveText("125%");
  await dialog.press("0");
  await expect(zoomReset).toHaveText("100%");

  // Wheel & trackpad pinch zoom
  await canvas.dispatchEvent("wheel", { deltaY: -100, ctrlKey: true, clientX: 300, clientY: 300 });
  await expect
    .poll(async () => Number(await canvas.getAttribute("data-mermaid-zoom")))
    .toBeGreaterThan(100);
  await zoomReset.click();
  await expect(zoomReset).toHaveText("100%");

  // Drag pan updates transform and cursor, reset clears pan
  const box = (await canvas.boundingBox())!;
  const startX = box.x + box.width / 2;
  const startY = box.y + box.height / 2;
  await page.mouse.move(startX, startY);
  await page.mouse.down();
  await expect(canvas).toHaveClass(/is-dragging/);
  await page.mouse.move(startX + 60, startY + 40);
  await page.mouse.up();
  await expect(canvas).not.toHaveClass(/is-dragging/);
  await expect(canvas).toHaveAttribute("data-mermaid-pan", "60,40");

  await zoomReset.click();
  await expect(canvas).toHaveAttribute("data-mermaid-pan", "0,0");

  // Copy source inside modal
  const modalCopyBtn = dialog.locator('[data-mermaid-action="copy-source"]');
  await modalCopyBtn.click();
  await expect(modalCopyBtn).toHaveClass(/is-copied/);
  expect((await readCopiedTexts(page)).at(-1)).toBe(diagramSource);

  // Download SVG in dark theme
  await page.evaluate(() => {
    document.documentElement.dataset.theme = "dark";
  });
  await expect(dialog.locator(".modal-stage svg")).toHaveAttribute("style", /#1b1b1e/);
  const [darkDownload] = await Promise.all([
    page.waitForEvent("download"),
    dialog.locator('[data-mermaid-action="download-svg"]').click(),
  ]);
  expect(darkDownload.suggestedFilename()).toBe("polaris-diagram.svg");
  const darkSvgPath = await darkDownload.path();
  expect(darkSvgPath).not.toBeNull();
  const darkSvg = await readFile(darkSvgPath!, "utf8");
  expect(darkSvg).toContain('<?xml version="1.0" encoding="UTF-8"?>');
  expect(darkSvg).toContain('xmlns="http://www.w3.org/2000/svg"');
  expect(darkSvg).toContain('data-polaris-bg="true"');
  expect(darkSvg).toContain('fill="#1b1b1e"');
  expect(darkSvg.indexOf("</defs>")).toBeLessThan(darkSvg.indexOf('data-polaris-bg="true"'));

  // Switch to light theme and download SVG -> uses light background
  await page.evaluate(() => {
    document.documentElement.dataset.theme = "light";
  });
  await expect(dialog.locator(".modal-stage svg")).toHaveAttribute("style", /#ffffff/);
  const [lightDownload] = await Promise.all([
    page.waitForEvent("download"),
    dialog.locator('[data-mermaid-action="download-svg"]').click(),
  ]);
  const lightSvgPath = await lightDownload.path();
  const lightSvg = await readFile(lightSvgPath!, "utf8");
  expect(lightSvg).toContain('fill="#ffffff"');

  // Escape closes modal
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
});

test("Chinese locale plugin translates new code collapse, table copy, and Mermaid zoom/export labels", async ({
  page,
}) => {
  const longCode = Array.from({ length: 28 }, (_, i) => `let n${i} = ${i};`).join("\n");
  const payload = [
    "```rust",
    longCode,
    "```",
    "",
    "| 项目 | 状态 |",
    "| --- | --- |",
    "| 高亮 | 完成 |",
    "",
    "```mermaid",
    "flowchart LR\n  A[输入] --> B[输出]",
    "```",
  ].join("\n");

  await openThread(
    page,
    [
      makeMsg({
        id: "zh-msg",
        seq: 1,
        sender: { type: "role", role: assistantId },
        recipients: [],
        kind: "delivery",
        content: payload,
        reply_to: null,
        private: false,
      }),
    ],
    { enableZhLocale: true },
  );

  const msgRow = page.locator("#chat-message-zh-msg");
  const codeBlock = msgRow.locator(".code-block");
  await expect(codeBlock.locator(".code-block-lines")).toHaveText("28 行");
  const collapseBtn = codeBlock.locator('[data-code-action="collapse"]');
  await expect(collapseBtn).toContainText("折叠");
  await collapseBtn.click();
  await expect(collapseBtn).toContainText("展开");
  await expect(codeBlock.locator('[data-code-action="expand"]')).toContainText("展开全部 28 行");

  const tableBlock = msgRow.locator(".md-table-block");
  await expect(tableBlock.locator('[data-table-action="copy-markdown"]')).toHaveAccessibleName(
    "复制为 Markdown 表格",
  );
  await expect(tableBlock.locator('[data-table-action="copy-tsv"]')).toHaveAccessibleName(
    "复制为表格数据（TSV）",
  );

  const diagram = msgRow.locator('[data-rich-block="mermaid"]');
  await expect(diagram.locator(".mermaid-canvas svg")).toBeVisible();
  await diagram.getByRole("button", { name: "放大图表" }).click({ force: true });
  const dialog = page.locator("dialog.mermaid-modal[open]");
  await expect(dialog).toBeVisible();
  await expect(dialog.locator('[data-mermaid-action="zoom-out"]')).toHaveAccessibleName("缩小");
  await expect(dialog.locator('[data-mermaid-action="zoom-in"]')).toHaveAccessibleName("放大");
  await expect(dialog.locator('[data-mermaid-action="zoom-reset"]')).toHaveAccessibleName("重置缩放");
  await expect(dialog.locator('[data-mermaid-action="download-svg"]')).toHaveAccessibleName("下载 SVG");
});
