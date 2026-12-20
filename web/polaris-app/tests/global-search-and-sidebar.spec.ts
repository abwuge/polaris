import { expect, test, type Page } from '@playwright/test';
import type {
  AgentNode,
  ChatMessage,
  Command,
  ConversationSearchHit,
  ServerEvent,
  TaskRow,
} from '../src/lib/protocol/generated';
import { openFixtureApp, respond } from './app-fixture';
import { loadLiveChineseLocalePlugin } from './live-locale';

const taskActive = 'task-search-active';
const taskArchived = 'task-search-archived';
const taskOtherWs = 'task-search-other';

const sampleTasks: TaskRow[] = [
  {
    id: taskActive,
    owner: null,
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: null,
    unread: null,
    status: 'succeeded',
    title: 'Fix ws.rs QA regression',
    goal_text: 'Inspect open_evidence references in ws.rs',
    workspace: '/projects/polaris',
    updated_at: '2026-12-20T09:00:00Z',
  },
  {
    id: taskArchived,
    owner: null,
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: '2026-12-19T12:00:00Z',
    unread: null,
    status: 'failed',
    title: 'Optimize smooth restart pipeline',
    goal_text: 'Audit polaris-server update cutover',
    workspace: '/projects/polaris',
    updated_at: '2026-12-19T10:00:00Z',
  },
  {
    id: taskOtherWs,
    owner: null,
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: null,
    unread: null,
    status: 'running',
    title: 'Audit MCP CORS preflight',
    goal_text: 'Check OPTIONS preflight header handling',
    workspace: '/projects/mcp-target-ops',
    updated_at: '2026-12-20T08:00:00Z',
  },
  {
    id: 'task-extra-1',
    owner: null,
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: null,
    unread: null,
    status: 'succeeded',
    title: 'Extra task alpha',
    goal_text: 'Extra task alpha',
    workspace: '/projects/polaris',
    updated_at: '2026-12-18T08:00:00Z',
  },
  {
    id: 'task-extra-2',
    owner: null,
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: null,
    unread: null,
    status: 'succeeded',
    title: 'Extra task beta',
    goal_text: 'Extra task beta',
    workspace: '/projects/polaris',
    updated_at: '2026-12-17T08:00:00Z',
  },
  {
    id: 'task-extra-3',
    owner: null,
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: null,
    unread: null,
    status: 'succeeded',
    title: 'Extra task gamma',
    goal_text: 'Extra task gamma',
    workspace: '/projects/polaris',
    updated_at: '2026-12-16T08:00:00Z',
  },
];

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

const activeMessages: ChatMessage[] = [
  {
    id: 'msg-tool-hidden',
    seq: 1,
    task_id: taskActive,
    timestamp: '2026-12-20T08:50:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'tool',
    content: 'Ran open_evidence trace lookup inside tool step',
    tool: {
      kind: 'run',
      intent: 'Check evidence trace',
      phase: 'Discovery',
      command: 'cargo test open_evidence',
      exit_code: 0,
      required: false,
      stdout: 'open_evidence tool output match',
      duration_ms: 85,
    },
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-reply-first',
    seq: 2,
    task_id: taskActive,
    timestamp: '2026-12-20T08:55:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'reply',
    content: 'First discussion of open_evidence reference mode in QA.',
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
  {
    id: 'msg-reply-target',
    seq: 3,
    task_id: taskActive,
    timestamp: '2026-12-20T08:58:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'delivery',
    content: 'Verified complete QA receipt via open_evidence endpoint.',
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
];

const archivedMessages: ChatMessage[] = [
  {
    id: 'msg-archived-1',
    seq: 1,
    task_id: taskArchived,
    timestamp: '2026-12-19T09:50:00Z',
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'delivery',
    content: 'Replaced legacy pgrep logic with polaris-server update.',
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  },
];

const messagesByTask: Record<string, ChatMessage[]> = {
  [taskActive]: activeMessages,
  [taskArchived]: archivedMessages,
  [taskOtherWs]: [],
};

interface RecordedSearch {
  query: string;
  workspace?: string;
  status?: string;
  archived?: boolean;
}

async function mountSearchApp(page: Page, options?: { chinese?: boolean; forceToolHit?: boolean }) {
  const searchRequests: RecordedSearch[] = [];
  const chinesePlugin = options?.chinese ? loadLiveChineseLocalePlugin() : null;

  await page.setViewportSize({ width: 1280, height: 820 });
  if (chinesePlugin) {
    await page.addInitScript(() => {
      localStorage.setItem('polaris.locale', 'zh-CN');
    });
  }

  await openFixtureApp(page, {
    command(command: Command, _attempt: number, _socket, seq: number): ServerEvent | void {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: sampleTasks };
      }
      if (command.type === 'list_plugins' && chinesePlugin) {
        return {
          type: 'plugin_list',
          plugins: [{ manifest: chinesePlugin.manifest, enabled: true, incompatible: false, config: {}, error: null }],
        };
      }
      if (command.type === 'get_plugin_web' && chinesePlugin && command.id === chinesePlugin.manifest.id) {
        return { type: 'plugin_web', source: chinesePlugin.source };
      }
      if (command.type === 'subscribe_task') {
        const task = sampleTasks.find((t) => t.id === command.task_id) ?? sampleTasks[0];
        return {
          type: 'task_snapshot',
          task_id: task.id,
          title: task.title,
          goal_text: task.goal_text,
          status: task.status,
          can_resume: false,
          recent_events: [],
          models: [],
          agents: [assistantNode],
          messages: messagesByTask[task.id] ?? [],
          use_memory: true,
          initial_images: [],
          decisions: [],
          progress: {
            steps: 2,
            tokens_used: 1200,
            wall_clock_secs: 4,
            pct_used: 2,
            recorded_usage: {
              metered_events: 1,
              input_tokens: 1000,
              output_tokens: 200,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
            subtree_usage: {
              metered_events: 1,
              input_tokens: 1000,
              output_tokens: 200,
              cached_input_tokens: 0,
              input_tokens_without_cache_breakdown: 0,
            },
          },
        };
      }
      if (command.type === 'search_conversations') {
        searchRequests.push({
          query: command.query,
          workspace: command.workspace,
          status: command.status,
          archived: command.archived,
        });
        const terms = command.query
          .trim()
          .toLowerCase()
          .split(/\s+/)
          .filter(Boolean);
        const hits: ConversationSearchHit[] = [];
        for (const task of sampleTasks) {
          if (command.workspace && task.workspace !== command.workspace) continue;
          if (command.status) {
            if (command.status === 'running') {
              if (task.status !== 'running' && task.status !== 'pending') continue;
            } else if (task.status !== command.status) {
              continue;
            }
          }
          if (command.archived === true && !task.archived_at) continue;
          if (command.archived === false && task.archived_at) continue;

          const msgs = messagesByTask[task.id] ?? [];
          const matchedMsgs = terms.length
            ? msgs.filter((m) =>
                terms.every((term) => m.content.toLowerCase().includes(term)),
              )
            : [];
          const title = task.title ?? task.goal_text;
          const titleHit = terms.length > 0 && terms.every((t) => title.toLowerCase().includes(t));
          const goalHit = terms.length > 0 && terms.every((t) => task.goal_text.toLowerCase().includes(t));
          if (terms.length > 0 && !titleHit && !goalHit && matchedMsgs.length === 0) continue;

          const rep =
            [...matchedMsgs].reverse().find((m) => m.kind !== 'tool') ??
            matchedMsgs.at(-1);
          hits.push({
            task_id: task.id,
            title,
            workspace: task.workspace,
            status: task.status,
            archived: Boolean(task.archived_at),
            updated_at: task.updated_at,
            match_kind: titleHit ? 'title' : goalHit ? 'goal' : 'message',
            ...(rep
              ? {
                  message_id: rep.id,
                  message_kind: rep.kind,
                  excerpt: rep.content,
                }
              : {}),
            message_match_count: matchedMsgs.length,
          });
        }
        return {
          type: 'conversation_search_results',
          query: command.query,
          hits,
          total_matches: hits.length,
          elapsed_ms: 2,
        };
      }
      return respond(command, seq);
    },
  });

  await expect(page.locator('.sidebar-tasks')).toBeVisible();
  return { searchRequests };
}

test('⌘K full-text search filters across archive/workspace/status and jumps to message with flash', async ({ page }) => {
  const { searchRequests } = await mountSearchApp(page);

  // Focus inside textarea first to verify ⌘K works even when typing in an input.
  const goalBox = page.locator('textarea').first();
  await goalBox.click();
  await page.keyboard.press('ControlOrMeta+k');

  const palette = page.locator('[data-command-palette]');
  await expect(palette).toBeVisible();

  const searchInput = palette.locator('.palette-input');
  await expect(searchInput).toBeFocused();

  // Search message body inside archived conversation.
  await searchInput.fill('pgrep');
  await expect(palette.locator(`[data-palette-hit="${taskArchived}"]`)).toBeVisible();
  await expect(palette.locator('.palette-hit-excerpt mark')).toHaveText(/pgrep/i);
  await expect(palette.locator('.palette-meta')).toContainText('1 matches');

  // Filter by Active only -> archived hit disappears.
  await palette.getByRole('button', { name: 'Active', exact: true }).click();
  await expect(palette.locator(`[data-palette-hit="${taskArchived}"]`)).toHaveCount(0);
  expect(searchRequests.at(-1)).toMatchObject({ query: 'pgrep', archived: false });

  // Switch back to All and filter by workspace + status.
  await palette.getByRole('button', { name: 'All', exact: true }).click();
  await searchInput.fill('');
  await palette.getByLabel('Filter by workspace').selectOption('/projects/mcp-target-ops');
  await palette.getByLabel('Filter by status').selectOption('running');
  await expect(palette.locator(`[data-palette-hit="${taskOtherWs}"]`)).toBeVisible();
  await expect(palette.locator('[data-palette-hit]')).toHaveCount(1);

  // Reset filters and search for open_evidence across messages.
  await palette.getByLabel('Filter by workspace').selectOption('');
  await palette.getByLabel('Filter by status').selectOption('');
  await searchInput.fill('open_evidence');
  const activeHit = palette.locator(`[data-palette-hit="${taskActive}"]`);
  await expect(activeHit).toBeVisible();
  await expect(activeHit).toContainText('3 hits');

  // Press Enter to jump directly to the matched message and flash it.
  await searchInput.press('Enter');
  await expect(palette).toBeHidden();
  await expect(page.locator('#chat-message-msg-reply-target')).toBeVisible();
});

test('Shift+Enter from ⌘K opens conversation and launches in-session ⌘F for step-through', async ({ page }) => {
  await mountSearchApp(page);

  await page.keyboard.press('ControlOrMeta+k');
  const palette = page.locator('[data-command-palette]');
  const searchInput = palette.locator('.palette-input');
  await searchInput.fill('open_evidence');
  await expect(palette.locator(`[data-palette-hit="${taskActive}"]`)).toBeVisible();

  await searchInput.press('Shift+Enter');
  await expect(palette).toBeHidden();

  const findBar = page.locator('.find-bar');
  await expect(findBar).toBeVisible();
  await expect(findBar.locator('.find-input')).toHaveValue('open_evidence');
  await expect(findBar.locator('.find-counter')).toContainText('/');

  // Step to next match via Enter and exit via Escape.
  const beforeCounter = await findBar.locator('.find-counter').textContent();
  await findBar.locator('.find-input').press('Enter');
  await expect(findBar.locator('.find-counter')).not.toHaveText(beforeCounter ?? '');
  await findBar.locator('.find-input').press('Escape');
  await expect(findBar).toBeHidden();
});

test('⌘B collapses desktop sidebar persistently and restores via expand button or desktop event', async ({ page }) => {
  await mountSearchApp(page);

  const shell = page.locator('.app-shell');
  await expect(shell).not.toHaveClass(/sidebar-collapsed/);

  // Collapse via ⌘B.
  await page.keyboard.press('ControlOrMeta+b');
  await expect(shell).toHaveClass(/sidebar-collapsed/);
  await expect(page.locator('.desktop-sidebar-expand-btn').first()).toBeVisible();

  // Persists across reload.
  await page.reload();
  await expect(page.locator('.app-shell')).toHaveClass(/sidebar-collapsed/);

  // Expand via visible expand button.
  await page.locator('.desktop-sidebar-expand-btn').first().click();
  await expect(page.locator('.app-shell')).not.toHaveClass(/sidebar-collapsed/);

  // Desktop menu bridge events toggle sidebar and open command palette.
  await page.evaluate(() => window.dispatchEvent(new CustomEvent('polaris-toggle-sidebar')));
  await expect(page.locator('.app-shell')).toHaveClass(/sidebar-collapsed/);
  await page.evaluate(() => window.dispatchEvent(new CustomEvent('polaris-command-palette')));
  await expect(page.locator('[data-command-palette]')).toBeVisible();
});

test('sidebar search supports clear button, Esc, arrow+Enter nav, archive preservation, and ⌘N inside inputs', async ({ page }) => {
  await mountSearchApp(page);

  const filterInput = page.getByLabel('Filter tasks');
  await expect(filterInput).toBeVisible();
  await filterInput.fill('MCP');

  // Clear button appears when query is non-empty.
  const clearBtn = page.getByLabel('Clear filter');
  await expect(clearBtn).toBeVisible();

  // Switching to Archive and back preserves taskQuery.
  await page.getByRole('button', { name: 'Archive', exact: true }).click();
  await expect(filterInput).toHaveValue('MCP');
  await page.getByRole('button', { name: 'Tasks', exact: true }).click();
  await expect(filterInput).toHaveValue('MCP');

  // Keyboard ArrowDown + Enter selects the filtered task.
  await filterInput.focus();
  await filterInput.press('ArrowDown');
  await expect(page.locator(`[data-sidebar-task-id="${taskOtherWs}"]`).first()).toHaveClass(/keyboard-active/);
  await filterInput.press('Enter');
  await expect(page.locator('.ws-goal')).toContainText('Audit MCP CORS preflight');

  // ⌘N works even while focused inside an input.
  await filterInput.focus();
  await page.keyboard.press('ControlOrMeta+n');
  await expect(page.locator('.ws-goal')).toHaveCount(0);

  // Escape clears the sidebar filter.
  await filterInput.fill('alpha');
  await filterInput.press('Escape');
  await expect(filterInput).toHaveValue('');
});

test('Chinese locale localizes command palette and desktop menu title bridges', async ({ page }) => {
  await page.addInitScript(() => {
    const w = window as unknown as Record<string, unknown>;
    w.__TEST_MENU_TITLES__ = {};
    w.__POLARIS_SEARCH_TITLE__ = (title: string) => {
      (w.__TEST_MENU_TITLES__ as Record<string, string>).search = title;
    };
    w.__POLARIS_SIDEBAR_TITLE__ = (title: string) => {
      (w.__TEST_MENU_TITLES__ as Record<string, string>).sidebar = title;
    };
  });

  await mountSearchApp(page, { chinese: true });

  await expect.poll(async () =>
    page.evaluate(() => (window as unknown as { __TEST_MENU_TITLES__: Record<string, string> }).__TEST_MENU_TITLES__),
  ).toEqual({
    search: '全局搜索对话…',
    sidebar: '折叠 / 展开侧栏',
  });

  await page.keyboard.press('ControlOrMeta+k');
  const palette = page.locator('[data-command-palette]');
  await expect(palette).toBeVisible();
  await expect(palette.getByRole('button', { name: '全部', exact: true })).toBeVisible();
  await expect(palette.getByRole('button', { name: '归档', exact: true })).toBeVisible();
  await expect(palette).toContainText('快捷操作');
});

test('jumping from ⌘K to a collapsed tool-step message expands the tool group and reveals it', async ({ page }) => {
  await mountSearchApp(page);

  await page.keyboard.press('ControlOrMeta+k');
  const palette = page.locator('[data-command-palette]');
  const searchInput = palette.locator('.palette-input');
  await searchInput.fill('trace lookup');
  await expect(palette.locator(`[data-palette-hit="${taskActive}"]`)).toBeVisible();

  await searchInput.press('Enter');
  await expect(palette).toBeHidden();
  await expect(page.locator('#chat-message-msg-tool-hidden')).toBeVisible();
});
