import { loadLiveChineseLocalePlugin } from './live-locale';
import { readFile } from 'node:fs/promises';
import { expect, test, type Page } from '@playwright/test';
import type { AgentNode, ChatMessage, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, respond, runningTask } from './app-fixture';

const mainTaskId = 'layout-task-0';
const secondaryTaskId = 'layout-task-1';

const assistantNode: AgentNode = {
  id: 'agent-root',
  parent_id: null,
  role: 'assistant',
  title: 'Assistant',
  status: 'succeeded',
  instruction: '',
  result: '',
  wait_reason: null,
  wait_target: null,
  verification: null,
};

const executorNode: AgentNode = {
  id: 'agent-exec',
  parent_id: 'agent-root',
  role: 'executor',
  title: 'Executor',
  status: 'succeeded',
  instruction: 'Verify stack limits',
  result: 'Verified RUST_MIN_STACK in executor.',
  wait_reason: null,
  wait_target: null,
  verification: null,
};

const longFiller = 'Detailed investigation context paragraph.\n\n'.repeat(14);

const richMessages: ChatMessage[] = [
  {
    id: 'msg-tool-1',
    seq: 1,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:01:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'tool',
    content: 'Inspect desktop menu',
    tool: {
      kind: 'inspect',
      intent: 'Inspect desktop menu',
      phase: 'Discovery',
      target: 'crates/polaris-ui/src/main.rs',
      output: 'Found install_edit_menu without Find item',
      duration_ms: 42,
    },
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-tool-2',
    seq: 2,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:02:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'tool',
    content: 'Run server tests',
    tool: {
      kind: 'run',
      intent: 'Verify server tests with stack size',
      phase: 'Verification',
      command: 'RUST_MIN_STACK=8388608 cargo test -p polaris-server',
      exit_code: 0,
      required: true,
      stdout: 'running 42 tests\ntest result: ok. SHARED_KEYWORD verified in stdout',
      duration_ms: 1240,
    },
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-assistant-1',
    seq: 3,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:04:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'reply',
    content:
      `Confirmed two root causes for SHARED_KEYWORD.\n\n${longFiller}` +
      '<details><summary>Verification log</summary>\n\nDetails body contains `RUST_MIN_STACK` confirmation.\n\n</details>',
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-exec-dm-1',
    seq: 4,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:05:00Z',
    sender: { type: 'role', role: 'agent-exec' },
    recipients: ['agent-exec'],
    kind: 'message',
    content: 'Sub-agent private report with SUBAGENT_ONLY_TOKEN and SHARED_KEYWORD.',
    reply_to: null,
    quote: null,
    private: true,
    deliveries: [],
  },
  {
    id: 'msg-exec-tool-1',
    seq: 5,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:06:00Z',
    sender: { type: 'role', role: 'agent-exec' },
    recipients: [],
    kind: 'tool',
    content: 'RAW_TOOL_SENTINEL',
    tool: {
      kind: 'run',
      intent: 'Run executor check',
      command: 'echo EXEC_TOOL_TOKEN',
      exit_code: 0,
      stdout: 'EXEC_TOOL_TOKEN ok',
      duration_ms: 18,
    },
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-group-1',
    seq: 6,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:07:00Z',
    sender: { type: 'user' },
    recipients: ['agent-root', 'agent-exec'],
    kind: 'message',
    content: 'Group broadcast checking GROUP_ONLY_TOKEN and SHARED_KEYWORD.',
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-user-2',
    seq: 7,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:09:00Z',
    sender: { type: 'user' },
    recipients: ['agent-root'],
    kind: 'message',
    content: 'Please also support exporting conversations to Markdown and JSON.',
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-delivery-1',
    seq: 8,
    task_id: mainTaskId,
    timestamp: '2026-12-20T06:12:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'delivery',
    content: 'Final delivery summary: desktop ⌘F, outline rail, and Markdown/JSON export are ready.',
    reply_to: null,
    quote: null,
    private: false,
    artifacts: [
      {
        id: 'art-1',
        name: 'review-notes.md',
        mime: 'text/markdown',
        size_bytes: 512,
        sha256: 'a'.repeat(64),
      },
    ],
    deliveries: [],
  },
];

const secondaryMessages: ChatMessage[] = [
  {
    id: 'sec-msg-1',
    seq: 1,
    task_id: secondaryTaskId,
    timestamp: '2026-12-19T10:00:00Z',
    sender: { type: 'role', role: 'sec-root' },
    recipients: [],
    kind: 'delivery',
    content: 'Secondary task exported content marker: SECONDARY_EXPORT_BODY.',
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
];

test.afterEach(async ({ page }) => {
  expect(await page.pageErrors()).toEqual([]);
});

async function openRichConversation(page: Page, chinese = false) {
  const locale = chinese ? loadLiveChineseLocalePlugin() : null;
  let snapshotRequests: string[] = [];
  await openFixtureApp(page, {
    command(command, _, __, seq) {
      if (locale && command.type === 'list_plugins') {
        return { type: 'plugin_list', plugins: [{ manifest: locale.manifest, enabled: true, incompatible: false, config: {}, error: null }] };
      }
      if (locale && command.type === 'get_plugin_web' && command.id === locale.manifest.id) {
        return { type: 'plugin_web', source: locale.source };
      }
      if (command.type === 'subscribe_task' && command.task_id === mainTaskId) {
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') {
          return {
            ...base,
            title: 'WKWebView Find & Export Investigation',
            status: 'succeeded',
            goal_text: 'Investigate macOS WKWebView Cmd+F and long-thread navigation.',
            agents: [assistantNode, executorNode],
            messages: [...richMessages, {
              ...richMessages[3], id: 'orphan', seq: 9,
              sender: { type: 'role', role: 'missing-agent' }, recipients: [],
              content: 'UNREACHABLE_PRIVATE_SENTINEL',
            }],
          };
        }
      }
      if (command.type === 'get_task_snapshot' && command.task_id === secondaryTaskId) {
        snapshotRequests.push(command.task_id);
        const event: ServerEvent = {
          type: 'task_snapshot',
          task_id: secondaryTaskId,
          title: 'Secondary Archived Note',
          can_resume: false,
          recent_events: [],
          models: [],
          agents: [{ ...assistantNode, id: 'sec-root' }],
          messages: secondaryMessages,
          use_memory: true,
          decisions: [],
          status: 'succeeded',
          goal_text: 'Secondary goal prompt',
          initial_images: [],
          initial_artifacts: [],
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
        return event;
      }
    },
  });

  const menu = page.getByRole('button', { name: 'Open sidebar' });
  if (await menu.isVisible()) await menu.click();
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator('#chat-message-msg-delivery-1')).toBeVisible();
  return { snapshotRequests };
}

test('desktop polaris-find event and Ctrl+F open find bar, penetrate collapsed tool steps and details', async ({ page }) => {
  await openRichConversation(page);

  // Tool group starts collapsed so the inner run command is not mounted yet.
  await expect(page.locator('#chat-message-msg-tool-2')).toHaveCount(0);

  // Trigger via macOS desktop menu bridge custom event.
  await page.evaluate(() => {
    window.dispatchEvent(new CustomEvent('polaris-find'));
  });
  const searchInput = page.getByRole('searchbox', { name: 'Search conversation' });
  await expect(searchInput).toBeVisible();
  await expect(searchInput).toBeFocused();

  // Search a keyword present in both a collapsed phased tool step and a collapsed <details>.
  await searchInput.fill('RUST_MIN_STACK');
  const findBar = page.getByRole('search', { name: 'Find in conversation' });
  await expect(findBar.locator('.find-counter')).toHaveText('1 / 2');

  // Match 1 should auto-expand the collapsed tool group, Verification chapter, and step body.
  await expect(page.locator('#chat-message-msg-tool-2 .cmd-text')).toContainText('RUST_MIN_STACK=8388608');
  await expect(page.locator('#chat-message-msg-tool-2')).toHaveAttribute('data-search-current', 'true');

  // CSS Custom Highlight API should register highlight ranges when supported.
  const highlightSizes = await page.evaluate(() => ({
    supported: typeof CSS !== 'undefined' && 'highlights' in CSS,
    all: CSS.highlights?.get('polaris-find')?.size ?? 0,
    current: CSS.highlights?.get('polaris-find-current')?.size ?? 0,
  }));
  if (highlightSizes.supported) {
    expect(highlightSizes.all).toBeGreaterThanOrEqual(1);
    expect(highlightSizes.current).toBe(1);
  }

  // Pressing Enter advances to match 2 inside the collapsed <details> and opens it.
  await searchInput.press('Enter');
  await expect(findBar.locator('.find-counter')).toHaveText('2 / 2');
  const detailsEl = page.locator('#chat-message-msg-assistant-1 details');
  await expect(detailsEl).toHaveAttribute('open', '');
  await expect(page.locator('#chat-message-msg-assistant-1')).toHaveAttribute('data-search-current', 'true');

  // Toggling tool steps off excludes the tool match while keeping the details match.
  await findBar.getByRole('button', { name: 'Tool steps' }).click();
  await expect(findBar.locator('.find-counter')).toHaveText('1 / 1');
  // Existing expanded tool step must remain open (stable tool expansion).
  await expect(page.locator('#chat-message-msg-tool-2 .cmd-text')).toBeVisible();

  // Escape closes find bar and clears highlights; Ctrl+F re-opens it.
  await searchInput.press('Escape');
  await expect(searchInput).toHaveCount(0);
  await page.keyboard.press('Control+f');
  await expect(searchInput).toBeVisible();
  await expect(searchInput).toBeFocused();
});

test('multi-channel search switches channels automatically and expands sub-agent tool steps', async ({ page }) => {
  await openRichConversation(page);

  await page.keyboard.press('Control+f');
  const findBar = page.getByRole('search', { name: 'Find in conversation' });
  const searchInput = page.getByRole('searchbox', { name: 'Search conversation' });

  // Current channel ('assistant') does not contain sub-agent private message.
  await searchInput.fill('SUBAGENT_ONLY_TOKEN');
  await expect(findBar.locator('.find-counter')).toHaveText('0 / 0');

  // Switching to All channels finds it and automatically switches to Executor DM.
  await findBar.getByRole('button', { name: 'All channels' }).click();
  await searchInput.fill('UNREACHABLE_PRIVATE_SENTINEL');
  await expect(findBar.locator('.find-counter')).toHaveText('0 / 0');
  await searchInput.fill('SUBAGENT_ONLY_TOKEN');
  await expect(findBar.locator('.find-counter')).toHaveText('1 / 1');
  await expect(findBar.locator('.find-channel-pill')).toHaveText('Executor');
  await expect(page.locator('#chat-message-msg-exec-dm-1')).toBeVisible();
  await expect(page.locator('#chat-message-msg-exec-dm-1')).toHaveAttribute('data-search-current', 'true');

  // Searching a sub-agent tool token expands the sub-agent's collapsed tool step.
  await searchInput.fill('EXEC_TOOL_TOKEN');
  await expect(findBar.locator('.find-counter')).toHaveText('1 / 2');
  await expect(page.locator('#chat-message-msg-exec-tool-1 .cmd-text')).toContainText('EXEC_TOOL_TOKEN');

  // Searching a keyword present across Assistant tool stdout, Assistant reply, Executor DM, and Group.
  await searchInput.fill('SHARED_KEYWORD');
  await expect(findBar.locator('.find-counter')).toHaveText('1 / 4');
  // Stepping forward walks across Assistant -> Assistant -> Executor DM -> Group, then Shift+Enter back.
  await searchInput.press('Enter');
  await expect(findBar.locator('.find-counter')).toHaveText('2 / 4');
  await expect(page.locator('#chat-message-msg-assistant-1')).toBeVisible();

  await searchInput.press('Enter');
  await expect(findBar.locator('.find-counter')).toHaveText('3 / 4');
  await expect(findBar.locator('.find-channel-pill')).toHaveText('Executor');
  await expect(page.locator('#chat-message-msg-exec-dm-1')).toBeVisible();

  await searchInput.press('Enter');
  await expect(findBar.locator('.find-counter')).toHaveText('4 / 4');
  await expect(page.locator('#chat-message-msg-group-1')).toBeVisible();

  await searchInput.press('Shift+Enter');
  await expect(findBar.locator('.find-counter')).toHaveText('3 / 4');
  await expect(page.locator('#chat-message-msg-exec-dm-1')).toBeVisible();
});

test('collapsible turn outline jumps to turns, tool groups, and deliveries without mobile overflow', async ({ page }) => {
  await openRichConversation(page);

  await page.getByRole('button', { name: 'Conversation outline' }).click();
  const outline = page.getByRole('complementary', { name: 'Outline' });
  await expect(outline).toBeVisible();
  await expect(outline.getByRole('button', { name: /Investigate macOS WKWebView/ })).toBeVisible();
  await expect(outline.getByRole('button', { name: /Verification/ })).toBeVisible();
  await expect(outline.getByRole('button', { name: /exporting conversations/ })).toBeVisible();
  await expect(outline.getByRole('button', { name: /Final delivery summary/ })).toBeVisible();

  // Click Turn 1 (goal) and confirm stream scrolls up and flashes the goal article.
  const stream = page.locator('.chat-stream');
  await outline.getByRole('button', { name: /Investigate macOS WKWebView/ }).click();
  await expect(page.locator('#chat-message-goal')).toHaveClass(/msg-flash/);
  await expect.poll(() => stream.evaluate((el) => el.scrollTop)).toBeLessThan(80);

  // Click Delivery node and confirm it flashes the delivery row.
  await outline.getByRole('button', { name: /Final delivery summary/ }).click();
  await expect(page.locator('#chat-message-msg-delivery-1')).toHaveClass(/msg-flash/);

  // Toggle tool nodes off in outline.
  await outline.getByRole('button', { name: 'Show or hide tool steps in outline' }).click();
  await expect(outline.getByRole('button', { name: /Verification/ })).toHaveCount(0);

  // Mobile viewport: outline opens cleanly as overlay without horizontal overflow.
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(outline).toBeVisible();
  const noOverflow = await page.evaluate(
    () => document.documentElement.scrollWidth <= document.documentElement.clientWidth,
  );
  expect(noOverflow).toBe(true);

  // Clicking a node on mobile jumps and auto-closes the overlay.
  await outline.getByRole('button', { name: /Investigate macOS WKWebView/ }).click();
  await expect(outline).toHaveCount(0);
});

test('export downloads Markdown and JSON from header popover and sidebar context menu', async ({ page }) => {
  const { snapshotRequests } = await openRichConversation(page);

  // Open header export popover and download Markdown including collapsed tool steps.
  await page.getByRole('button', { name: 'Export conversation' }).click();
  const dialog = page.getByRole('dialog', { name: 'Export conversation' });
  await expect(dialog).toBeVisible();

  const tools = dialog.getByLabel('Include collapsed tool steps');
  await expect(tools).not.toBeChecked();
  await tools.check();
  const [mdWithTools] = await Promise.all([
    page.waitForEvent('download'),
    dialog.getByRole('button', { name: 'Download .md' }).click(),
  ]);
  expect(mdWithTools.suggestedFilename()).toMatch(/^polaris-WKWebView-Find-&-Export-Investigation-\d{4}-\d{2}-\d{2}\.md$/);
  const mdPath1 = await mdWithTools.path();
  const mdText1 = await readFile(mdPath1!, 'utf-8');
  expect(mdText1).toContain('# WKWebView Find & Export Investigation');
  expect(mdText1).toContain('<details><summary>');
  expect(mdText1).toContain('RUST_MIN_STACK=8388608 cargo test -p polaris-server');
  expect(mdText1).toContain('Final delivery summary');

  // Re-open, uncheck tool steps, and download Markdown without tool blocks.
  await page.getByRole('button', { name: 'Export conversation' }).click();
  await expect(tools).not.toBeChecked();
  const [mdNoTools] = await Promise.all([
    page.waitForEvent('download'),
    dialog.getByRole('button', { name: 'Download .md' }).click(),
  ]);
  const mdText2 = await readFile((await mdNoTools.path())!, 'utf-8');
  expect(mdText2).not.toContain('Tool steps');
  expect(mdText2).not.toContain('RUST_MIN_STACK=8388608');
  expect(mdText2).toContain('Final delivery summary');

  // Re-open, select JSON + All channels, and download JSON containing sub-agent messages.
  await page.getByRole('button', { name: 'Export conversation' }).click();
  await dialog.getByRole('button', { name: 'JSON (.json)' }).click();
  await dialog.getByRole('button', { name: 'All channels' }).click();
  const [jsonDownload] = await Promise.all([
    page.waitForEvent('download'),
    dialog.getByRole('button', { name: 'Download .json' }).click(),
  ]);
  expect(jsonDownload.suggestedFilename()).toMatch(/\.json$/);
  const parsed = JSON.parse(await readFile((await jsonDownload.path())!, 'utf-8'));
  expect(parsed.include_tool_steps).toBe(false);
  expect(JSON.stringify(parsed)).not.toMatch(/UNREACHABLE_PRIVATE_SENTINEL|EXEC_TOOL_TOKEN|RUST_MIN_STACK=8388608|"private"|"recipients"|"deliveries"|"agents"|"workspace"/);
  expect(parsed.schema_version).toBe(1);
  expect(parsed.scope).toBe('all');
  expect(parsed.messages.some((m: { content: string }) => m.content.includes('SUBAGENT_ONLY_TOKEN'))).toBe(true);

  await page.getByRole('button', { name: 'Export conversation' }).click();
  await dialog.getByRole('button', { name: 'JSON (.json)' }).click();
  await dialog.getByRole('button', { name: 'All channels' }).click();
  await tools.check();
  const [withTools] = await Promise.all([
    page.waitForEvent('download'), dialog.getByRole('button', { name: 'Download .json' }).click(),
  ]);
  const data = await readFile((await withTools.path())!, 'utf-8');
  expect(JSON.parse(data).include_tool_steps).toBe(true);
  expect(data).toContain('EXEC_TOOL_TOKEN');
  expect(data).not.toMatch(/UNREACHABLE_PRIVATE_SENTINEL|"private"|"recipients"|"deliveries"|"agents"|"workspace"|RAW_TOOL_SENTINEL/);

  // Sidebar context menu: right-click non-active task and export Markdown via get_task_snapshot.
  const secondaryRow = page
    .locator('[data-section="recent"] .task-item')
    .filter({ hasText: 'Previous layout task 1' });
  await secondaryRow.click({ button: 'right' });
  const contextMenu = page.getByRole('menu', { name: 'Conversation actions' });
  await expect(contextMenu).toBeVisible();

  const [sidebarExport] = await Promise.all([
    page.waitForEvent('download'),
    contextMenu.getByRole('menuitem', { name: 'Export Markdown (.md)' }).click(),
  ]);
  expect(snapshotRequests).toContain(secondaryTaskId);
  const sidebarMd = await readFile((await sidebarExport.path())!, 'utf-8');
  expect(sidebarMd).toContain('# Secondary Archived Note');
  expect(sidebarMd).toContain('SECONDARY_EXPORT_BODY');
  // Active task stays untouched.
  await expect(page.locator('#chat-message-msg-delivery-1')).toBeVisible();
});

test('Chinese plugin labels, Meta+F and native save bridge', async ({ page }) => {
  await page.addInitScript(() => {
    window.__POLARIS_FIND_TITLE__ = title => { document.documentElement.dataset.findTitle = title; };
    window.__POLARIS_SAVE_CONVERSATION__ = async (_, text) => {
      document.documentElement.dataset.saved = text;
      return null;
    };
  });
  await openRichConversation(page, true);
  await expect(page.locator('html')).toHaveAttribute('data-find-title', '在对话中查找');
  await page.keyboard.press('Meta+f');
  const input = page.getByRole('searchbox', { name: '搜索对话内容' });
  await expect(input).toBeFocused();
  await input.press('Escape');
  await expect(page.getByRole('button', { name: '轮次大纲' })).toBeVisible();
  await page.getByRole('button', { name: '导出对话' }).click();
  await expect(page.getByLabel('包含折叠工具步')).not.toBeChecked();
  await page.getByRole('button', { name: '全部频道' }).click();
  await page.getByRole('button', { name: '导出 .md' }).click();
  const saved = await page.locator('html').getAttribute('data-saved');
  expect(saved).toContain('全部频道');
  expect(saved).not.toMatch(/EXEC_TOOL_TOKEN|UNREACHABLE_PRIVATE_SENTINEL/);
});
