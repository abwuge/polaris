import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import type {
  AgentNode,
  ChatMessage,
  ServerEvent,
  TaskRow,
  TaskStatus,
} from '../src/lib/protocol/generated';
import { openFixtureApp, respond } from './app-fixture';
import { loadLiveChineseLocalePlugin } from './live-locale';

const MOD_KEY = process.platform === 'darwin' ? 'Meta' : 'Control';

test.afterEach(async ({ page }) => {
  expect(await page.pageErrors()).toEqual([]);
});

function makeTask(
  id: string,
  title: string,
  status: TaskStatus,
  overrides: Partial<TaskRow> = {},
): TaskRow {
  return {
    id,
    owner: null,
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: null,
    pinned_at: null,
    unread: null,
    status,
    title,
    goal_text: title,
    workspace: '/projects/polaris',
    updated_at: '2026-12-20T10:00:00Z',
    ...overrides,
  };
}

function makeAssistant(id = 'agent-root', result = '', status: AgentNode['status'] = 'succeeded'): AgentNode {
  return {
    id,
    parent_id: null,
    role: 'assistant',
    title: 'Assistant',
    status,
    result,
    started_at: '2026-12-20T09:00:00Z',
    finished_at: status === 'running' ? null : '2026-12-20T09:05:00Z',
  };
}

function makeMessage(
  taskId: string,
  seq: number,
  content: string,
  overrides: Partial<ChatMessage> = {},
): ChatMessage {
  return {
    id: `${taskId}-msg-${seq}`,
    seq,
    task_id: taskId,
    timestamp: `2026-12-20T09:${String(Math.floor(seq / 60)).padStart(2, '0')}:${String(seq % 60).padStart(2, '0')}Z`,
    sender: { type: 'role', role: 'agent-root' },
    recipients: [],
    kind: 'reply',
    content,
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
    ...overrides,
  };
}

async function stubClipboard(page: Page) {
  await page.addInitScript(() => {
    const writes: string[] = [];
    (window as unknown as { __copiedTexts: string[] }).__copiedTexts = writes;
    const clipboard = {
      writeText: async (text: string) => {
        writes.push(text);
      },
      write: async () => undefined,
      readText: async () => writes.at(-1) ?? '',
    };
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: clipboard,
    });
  });
}

async function readCopiedTexts(page: Page): Promise<string[]> {
  return page.evaluate(
    () => (window as unknown as { __copiedTexts?: string[] }).__copiedTexts ?? [],
  );
}

test('sidebar quick status filters: zero visual noise when all counts are 0, dynamic counts, stacked search, empty clear, Esc and archive reset', async ({ page }) => {
  // 1. All succeeded, no running/unread/attention/pinned => filter bar not rendered
  const plainTasks: TaskRow[] = [
    makeTask('plain-1', 'Plain finished task 1', 'succeeded', { updated_at: '2026-12-20T10:00:00Z' }),
    makeTask('plain-2', 'Plain finished task 2', 'succeeded', { updated_at: '2026-12-20T09:00:00Z' }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks: plainTasks };
    },
  });

  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(2);
  await expect(page.locator('[data-sidebar-status-filters]')).toHaveCount(0);

  // 2. Mixed statuses: running(1), unread(2), attention(2: failed + halted), pinned(1)
  const mixedTasks: TaskRow[] = [
    makeTask('t-run', 'Live migration runner', 'running', {
      updated_at: '2026-12-20T10:10:00Z',
    }),
    makeTask('t-unread-1', 'Unread architecture summary', 'succeeded', {
      updated_at: '2026-12-20T10:09:00Z',
      unread: { revision: 'rev-1', updated_at: '2026-12-20T10:09:00Z' },
    }),
    makeTask('t-fail', 'Failed release pipeline', 'failed', {
      updated_at: '2026-12-20T10:08:00Z',
      unread: { revision: 'rev-2', updated_at: '2026-12-20T10:08:00Z' },
    }),
    makeTask('t-halt', 'Halted security audit', 'halted', {
      updated_at: '2026-12-20T10:07:00Z',
    }),
    makeTask('t-pin', 'Pinned roadmap workspace', 'succeeded', {
      updated_at: '2026-12-20T10:06:00Z',
      pinned_at: '2026-12-20T10:06:00Z',
    }),
    makeTask('t-done', 'Ordinary completed chore', 'succeeded', {
      updated_at: '2026-12-20T10:05:00Z',
    }),
    makeTask('t-arch', 'Archived incident', 'failed', {
      archived_at: '2026-12-19T10:00:00Z',
      updated_at: '2026-12-19T10:00:00Z',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks: mixedTasks };
    },
  });

  const filterBar = page.locator('[data-sidebar-status-filters]');
  await expect(filterBar).toBeVisible();
  await expect(filterBar.locator('[data-status-filter="all"]')).toHaveAttribute('aria-pressed', 'true');
  await expect(filterBar.locator('[data-status-filter="running"]')).toContainText('Running');
  await expect(filterBar.locator('[data-status-filter="running"]')).toContainText('1');
  await expect(filterBar.locator('[data-status-filter="unread"]')).toContainText('Unread');
  await expect(filterBar.locator('[data-status-filter="unread"]')).toContainText('2');
  await expect(filterBar.locator('[data-status-filter="attention"]')).toContainText('Attention');
  await expect(filterBar.locator('[data-status-filter="attention"]')).toContainText('2');
  await expect(filterBar.locator('[data-status-filter="pinned"]')).toContainText('Pinned');
  await expect(filterBar.locator('[data-status-filter="pinned"]')).toContainText('1');

  // Click Running -> only running task shown
  await filterBar.locator('[data-status-filter="running"]').click();
  await expect(filterBar.locator('[data-status-filter="running"]')).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(1);
  await expect(page.locator('[data-section="recent"] .task-item').first()).toContainText('Live migration runner');

  // Click again to toggle off -> back to all 6 non-archived tasks
  await filterBar.locator('[data-status-filter="running"]').click();
  await expect(filterBar.locator('[data-status-filter="all"]')).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(6);

  // Click Attention -> 2 tasks (failed + halted)
  await filterBar.locator('[data-status-filter="attention"]').click();
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(2);

  // Stack with sidebar text search -> narrows to 1
  const searchInput = page.getByRole('textbox', { name: 'Filter tasks' });
  await searchInput.fill('security');
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(1);
  await expect(page.locator('[data-section="recent"] .task-item').first()).toContainText('Halted security audit');

  // Non-matching search stacked with active status filter -> empty state + Clear filter button
  await searchInput.fill('nonexistent-xyz');
  const emptyState = page.locator('[data-sidebar-empty]');
  await expect(emptyState).toBeVisible();
  await expect(emptyState).toContainText('No tasks match the active filter');
  await emptyState.getByRole('button', { name: 'Clear filter' }).click();
  await expect(searchInput).toHaveValue('');
  await expect(filterBar.locator('[data-status-filter="all"]')).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(6);

  // Click Pinned, then press Esc outside input -> clears filter
  await filterBar.locator('[data-status-filter="pinned"]').click();
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(1);
  await page.locator('[data-section="recent"] .task-item').first().blur();
  await page.keyboard.press('Escape');
  await expect(filterBar.locator('[data-status-filter="all"]')).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(6);

  // Activate Unread, switch to Archive -> filter bar hidden and filter cleared on return
  await filterBar.locator('[data-status-filter="unread"]').click();
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(2);
  await page.getByRole('button', { name: 'Archive', exact: true }).click();
  await expect(filterBar).toHaveCount(0);
  await page.getByRole('button', { name: 'Tasks', exact: true }).click();
  await expect(filterBar).toBeVisible();
  await expect(filterBar.locator('[data-status-filter="all"]')).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-section="recent"] .task-item')).toHaveCount(6);
});

test('multi-task back/forward history with Mod+[ / Mod+], topbar buttons, tooltips, and deleted-task skipping', async ({ page }) => {
  let tasks: TaskRow[] = [
    makeTask('task-a', 'Alpha Design Spec', 'succeeded', { updated_at: '2026-12-20T10:03:00Z' }),
    makeTask('task-b', 'Beta Migration Run', 'succeeded', { updated_at: '2026-12-20T10:02:00Z' }),
    makeTask('task-c', 'Gamma Perf Trace', 'succeeded', { updated_at: '2026-12-20T10:01:00Z' }),
  ];

  let socketRef: WebSocketRoute | null = null;
  let pushSeq = 900;

  await openFixtureApp(page, {
    command(command, seq, ws) {
      socketRef = ws;
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks };
      }
      if (command.type === 'subscribe_task') {
        const row = tasks.find((t) => t.id === command.task_id);
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') {
          return {
            ...base,
            title: row?.title ?? command.task_id,
            goal_text: row?.goal_text ?? command.task_id,
            status: row?.status ?? 'succeeded',
            agents: [makeAssistant('agent-root', `Result for ${row?.title}`)],
            messages: [makeMessage(command.task_id, 1, `Reply from ${row?.title}`)],
          };
        }
      }
    },
  });

  const recent = page.locator('[data-section="recent"]');

  // 1. Open first task A -> no history buttons rendered yet
  await recent.locator('.task-item').filter({ hasText: 'Alpha Design Spec' }).click();
  await expect(page.locator('.ws-goal')).toHaveText('Alpha Design Spec');
  await expect(page.locator('[data-nav-history]')).toHaveCount(0);

  // 2. Switch to B -> Back enabled (tooltip includes Alpha Design Spec + shortcut), Forward disabled
  await recent.locator('.task-item').filter({ hasText: 'Beta Migration Run' }).click();
  await expect(page.locator('.ws-goal')).toHaveText('Beta Migration Run');
  const navGroup = page.locator('[data-nav-history]');
  const backBtn = navGroup.locator('[data-nav-back]');
  const forwardBtn = navGroup.locator('[data-nav-forward]');
  await expect(navGroup).toBeVisible();
  await expect(backBtn).toBeEnabled();
  await expect(forwardBtn).toBeDisabled();
  await expect(backBtn).toHaveAttribute('title', /Alpha Design Spec/);
  await expect(backBtn).toHaveAttribute('title', /\[/);

  // 3. Switch to C -> Back points to Beta Migration Run
  await recent.locator('.task-item').filter({ hasText: 'Gamma Perf Trace' }).click();
  await expect(page.locator('.ws-goal')).toHaveText('Gamma Perf Trace');
  await expect(backBtn).toHaveAttribute('title', /Beta Migration Run/);

  // 4. Use Mod+[ to go back C -> B -> A
  await page.keyboard.press(`${MOD_KEY}+[`);
  await expect(page.locator('.ws-goal')).toHaveText('Beta Migration Run');
  await expect(backBtn).toHaveAttribute('title', /Alpha Design Spec/);
  await expect(forwardBtn).toBeEnabled();
  await expect(forwardBtn).toHaveAttribute('title', /Gamma Perf Trace/);

  await page.keyboard.press(`${MOD_KEY}+[`);
  await expect(page.locator('.ws-goal')).toHaveText('Alpha Design Spec');
  await expect(backBtn).toBeDisabled();
  await expect(forwardBtn).toBeEnabled();
  await expect(forwardBtn).toHaveAttribute('title', /Beta Migration Run/);

  // 5. Use Mod+] and topbar Forward button to go A -> B -> C
  await page.keyboard.press(`${MOD_KEY}+]`);
  await expect(page.locator('.ws-goal')).toHaveText('Beta Migration Run');
  await forwardBtn.click();
  await expect(page.locator('.ws-goal')).toHaveText('Gamma Perf Trace');
  await expect(forwardBtn).toBeDisabled();

  // 6. When Command Palette is open, Mod+[ must be ignored
  await page.keyboard.press(`${MOD_KEY}+k`);
  await expect(page.locator('.palette-dialog')).toBeVisible();
  await page.keyboard.press(`${MOD_KEY}+[`);
  await expect(page.locator('.ws-goal')).toHaveText('Gamma Perf Trace');
  await page.keyboard.press('Escape');
  await expect(page.locator('.palette-dialog')).toHaveCount(0);

  // 7. Delete middle task B -> Back from C automatically skips B and lands on A; Forward skips B and lands on C
  tasks = tasks.filter((t) => t.id !== 'task-b');
  expect(socketRef).not.toBeNull();
  const deleteEvent: ServerEvent = { type: 'task_list', tasks };
  socketRef!.send(JSON.stringify({ seq: ++pushSeq, payload: deleteEvent }));
  await expect(backBtn).toHaveAttribute('title', /Alpha Design Spec/);

  await backBtn.click();
  await expect(page.locator('.ws-goal')).toHaveText('Alpha Design Spec');
  await expect(backBtn).toBeDisabled();
  await expect(forwardBtn).toBeEnabled();
  await expect(forwardBtn).toHaveAttribute('title', /Gamma Perf Trace/);

  await page.keyboard.press(`${MOD_KEY}+]`);
  await expect(page.locator('.ws-goal')).toHaveText('Gamma Perf Trace');
});

test('per-task and per-channel scroll position memory restores scrolled-up position while keeping bottom-following tasks pinned', async ({ page }) => {
  const longParagraph = 'Detailed technical reasoning line for scroll persistence verification.\n\n'.repeat(5);
  const taskAMessages = Array.from({ length: 24 }, (_, idx) =>
    makeMessage('task-scroll-a', idx + 1, `Task A message #${idx + 1}\n\n${longParagraph}`),
  );
  const taskBMessages = Array.from({ length: 24 }, (_, idx) =>
    makeMessage('task-scroll-b', idx + 1, `Task B message #${idx + 1}\n\n${longParagraph}`),
  );
  const groupMessages: ChatMessage[] = [
    ...taskAMessages,
    {
      ...makeMessage('task-scroll-a', 25, 'Public group update for coordination'),
      kind: 'message',
      recipients: ['agent-root', 'agent-worker'],
    },
  ];

  const tasks: TaskRow[] = [
    makeTask('task-scroll-a', 'Long Scroll Thread A', 'succeeded', { updated_at: '2026-12-20T10:02:00Z' }),
    makeTask('task-scroll-b', 'Long Scroll Thread B', 'succeeded', { updated_at: '2026-12-20T10:01:00Z' }),
  ];

  const agentsA: AgentNode[] = [
    makeAssistant('agent-root', ''),
    {
      id: 'agent-worker',
      parent_id: 'agent-root',
      role: 'executor',
      title: 'Worker',
      status: 'succeeded',
      result: 'Done',
      started_at: '2026-12-20T09:00:00Z',
      finished_at: '2026-12-20T09:05:00Z',
    },
  ];

  await openFixtureApp(page, {
    command(command, seq) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
      if (command.type === 'subscribe_task') {
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') {
          if (command.task_id === 'task-scroll-a') {
            return {
              ...base,
              title: 'Long Scroll Thread A',
              goal_text: 'Long Scroll Thread A',
              status: 'succeeded',
              agents: agentsA,
              messages: groupMessages,
            };
          }
          if (command.task_id === 'task-scroll-b') {
            return {
              ...base,
              title: 'Long Scroll Thread B',
              goal_text: 'Long Scroll Thread B',
              status: 'succeeded',
              agents: [makeAssistant('agent-root', '')],
              messages: taskBMessages,
            };
          }
        }
      }
    },
  });

  const recent = page.locator('[data-section="recent"]');
  const stream = page.locator('.chat-stream');
  const jumpBtn = page.getByRole('button', { name: 'Scroll to latest message' });

  // 1. Open Task A -> initially pinned at bottom
  await recent.locator('.task-item').filter({ hasText: 'Long Scroll Thread A' }).click();
  await expect(stream.locator('#chat-message-task-scroll-a-msg-24')).toBeVisible();
  await expect.poll(() =>
    stream.evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight),
  ).toBeLessThan(30);
  await expect(jumpBtn).toHaveCount(0);

  // Scroll up to a specific mid-thread reading position
  const targetTop = 420;
  await stream.evaluate((el, top) => {
    el.scrollTop = top;
    el.dispatchEvent(new Event('scroll'));
  }, targetTop);
  await expect(jumpBtn).toBeVisible();

  // 2. Switch to Group channel in Task A and back to Assistant -> restores Task A Assistant scroll position
  const channelTabs = page.getByRole('tablist', { name: 'Switch channel' });
  await channelTabs.getByRole('tab', { name: /Group/ }).click();
  await expect(stream).toContainText('Public group update for coordination');
  await channelTabs.getByRole('tab', { name: 'Assistant', exact: true }).click();
  await expect(stream.locator('#chat-message-task-scroll-a-msg-24')).toBeVisible();
  await expect.poll(() => stream.evaluate((el) => el.scrollTop)).toBeGreaterThanOrEqual(targetTop - 20);
  await expect.poll(() => stream.evaluate((el) => el.scrollTop)).toBeLessThanOrEqual(targetTop + 20);
  await expect(jumpBtn).toBeVisible();

  // 3. Switch to Task B -> Task B stays pinned at bottom (follow === true)
  await recent.locator('.task-item').filter({ hasText: 'Long Scroll Thread B' }).click();
  await expect(stream.locator('#chat-message-task-scroll-b-msg-24')).toBeVisible();
  await expect.poll(() =>
    stream.evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight),
  ).toBeLessThan(30);
  await expect(jumpBtn).toHaveCount(0);

  // 4. Switch back to Task A -> restores scrollTop near 420 and keeps moreBelow/jump button visible
  await recent.locator('.task-item').filter({ hasText: 'Long Scroll Thread A' }).click();
  await expect(stream.locator('#chat-message-task-scroll-a-msg-24')).toBeVisible();
  await expect.poll(() => stream.evaluate((el) => el.scrollTop)).toBeGreaterThanOrEqual(targetTop - 20);
  await expect.poll(() => stream.evaluate((el) => el.scrollTop)).toBeLessThanOrEqual(targetTop + 20);
  await expect(jumpBtn).toBeVisible();

  // 5. Switch back to Task B -> still pinned at bottom!
  await recent.locator('.task-item').filter({ hasText: 'Long Scroll Thread B' }).click();
  await expect(stream.locator('#chat-message-task-scroll-b-msg-24')).toBeVisible();
  await expect.poll(() =>
    stream.evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight),
  ).toBeLessThan(30);
  await expect(jumpBtn).toHaveCount(0);
});

test('keyboard shortcuts modal (?, Mod+/, command palette) and copy latest assistant reply (Mod+Shift+C and command palette)', async ({ page }) => {
  await stubClipboard(page);

  const tasks: TaskRow[] = [
    makeTask('task-copy-1', 'Reply Copy Conversation', 'succeeded', { updated_at: '2026-12-20T10:05:00Z' }),
    makeTask('task-copy-fallback', 'Fallback Result Conversation', 'succeeded', { updated_at: '2026-12-20T10:04:00Z' }),
  ];

  const messagesCopy1: ChatMessage[] = [
    makeMessage('task-copy-1', 1, 'Earlier assistant answer', { kind: 'reply' }),
    {
      ...makeMessage('task-copy-1', 2, 'User follow-up question'),
      sender: { type: 'user' },
      kind: 'message',
    },
    makeMessage('task-copy-1', 3, 'Final verified **assistant** conclusion.', { kind: 'delivery' }),
    makeMessage('task-copy-1', 4, 'internal tool output', { kind: 'tool' }),
  ];

  await openFixtureApp(page, {
    command(command, seq) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
      if (command.type === 'subscribe_task') {
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') {
          if (command.task_id === 'task-copy-1') {
            return {
              ...base,
              title: 'Reply Copy Conversation',
              goal_text: 'Reply Copy Conversation',
              status: 'succeeded',
              agents: [makeAssistant('agent-root', 'Fallback ignored because delivery exists')],
              messages: messagesCopy1,
            };
          }
          if (command.task_id === 'task-copy-fallback') {
            return {
              ...base,
              title: 'Fallback Result Conversation',
              goal_text: 'Fallback Result Conversation',
              status: 'succeeded',
              agents: [makeAssistant('agent-root', 'Task result fallback summary')],
              messages: [],
            };
          }
        }
      }
    },
  });

  const modal = page.locator('[data-shortcuts-modal]');

  // 1. Typing ? inside textarea must NOT open shortcuts modal
  const goalInput = page.getByRole('textbox', { name: 'Task goal' });
  await goalInput.click();
  await page.keyboard.type('?');
  await expect(goalInput).toHaveValue('?');
  await expect(modal).toHaveCount(0);

  // 2. Blur input and press ? -> opens modal with role="dialog" and 3 groups
  await goalInput.blur();
  await page.keyboard.press('?');
  await expect(modal).toBeVisible();
  await expect(modal).toHaveAttribute('role', 'dialog');
  await expect(modal).toHaveAttribute('aria-modal', 'true');
  await expect(modal.locator('[data-shortcuts-group="global"]')).toBeVisible();
  await expect(modal.locator('[data-shortcuts-group="conversation"]')).toBeVisible();
  await expect(modal.locator('[data-shortcuts-group="reading"]')).toBeVisible();

  // Esc closes modal
  await page.keyboard.press('Escape');
  await expect(modal).toHaveCount(0);

  // 3. Mod+/ toggles modal open and closed
  await page.keyboard.press(`${MOD_KEY}+/`);
  await expect(modal).toBeVisible();
  await page.keyboard.press(`${MOD_KEY}+/`);
  await expect(modal).toHaveCount(0);

  // 4. Open via Command Palette "View keyboard shortcuts"
  await page.keyboard.press(`${MOD_KEY}+k`);
  const palette = page.locator('.palette-dialog');
  await expect(palette).toBeVisible();
  const shortcutsAction = palette.getByRole('option', { name: /View keyboard shortcuts/ });
  await expect(shortcutsAction).toBeVisible();
  await shortcutsAction.click();
  await expect(modal).toBeVisible();
  await modal.getByRole('button', { name: 'Close keyboard shortcuts' }).click();
  await expect(modal).toHaveCount(0);

  // 5. Open conversation with delivery reply and press Mod+Shift+C
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Reply Copy Conversation' }).click();
  await expect(page.locator('.ws-goal')).toHaveText('Reply Copy Conversation');
  await expect(page.locator('.chat-stream')).toContainText('Final verified');

  await page.keyboard.press(`${MOD_KEY}+Shift+C`);
  await expect.poll(() => readCopiedTexts(page)).toEqual(['Final verified **assistant** conclusion.']);
  await expect(page.getByRole('status')).toContainText('Latest reply copied');

  // 6. Trigger "Copy latest reply" from Command Palette
  await page.keyboard.press(`${MOD_KEY}+k`);
  await expect(palette).toBeVisible();
  const copyAction = palette.getByRole('option', { name: /Copy latest reply/ });
  await expect(copyAction).toBeVisible();
  await copyAction.click();
  await expect.poll(() => readCopiedTexts(page)).toHaveLength(2);
  expect((await readCopiedTexts(page))[1]).toBe('Final verified **assistant** conclusion.');

  // 7. Fallback task result copy when there are no chat messages
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Fallback Result Conversation' }).click();
  await expect(page.locator('.ws-goal')).toHaveText('Fallback Result Conversation');
  await expect(page.locator('.chat-stream')).toContainText('Task result fallback summary');
  await page.keyboard.press(`${MOD_KEY}+Shift+C`);
  await expect.poll(() => readCopiedTexts(page)).toHaveLength(3);
  expect((await readCopiedTexts(page))[2]).toBe('Task result fallback summary');
});

test('Chinese locale translates status filter chips, navigation history tooltips, and keyboard shortcuts modal', async ({ page }) => {
  const zhPlugin = loadLiveChineseLocalePlugin();
  const tasks: TaskRow[] = [
    makeTask('zh-run', '中文运行任务', 'running', { updated_at: '2026-12-20T10:03:00Z' }),
    makeTask('zh-pin', '中文置顶任务', 'succeeded', {
      updated_at: '2026-12-20T10:02:00Z',
      pinned_at: '2026-12-20T10:02:00Z',
    }),
  ];

  await page.addInitScript(() => {
    localStorage.setItem('polaris.locale', 'zh-CN');
  });

  await openFixtureApp(page, {
    command(command, seq) {
      if (command.type === 'list_plugins') {
        return {
          type: 'plugin_list',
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
      if (command.type === 'get_plugin_web' && command.id === zhPlugin.manifest.id) {
        return {
          type: 'plugin_web',
          source: zhPlugin.source,
        };
      }
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks };
      }
      if (command.type === 'subscribe_task') {
        const row = tasks.find((t) => t.id === command.task_id);
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') {
          return {
            ...base,
            title: row?.title ?? command.task_id,
            goal_text: row?.goal_text ?? command.task_id,
            status: row?.status ?? 'succeeded',
            agents: [makeAssistant('agent-root', '中文回复')],
            messages: [makeMessage(command.task_id, 1, '中文回复')],
          };
        }
      }
    },
  });

  const filterBar = page.locator('[data-sidebar-status-filters]');
  await expect(filterBar).toBeVisible();
  await expect(filterBar.locator('[data-status-filter="all"]')).toHaveText('全部');
  await expect(filterBar.locator('[data-status-filter="running"]')).toContainText('运行中');
  await expect(filterBar.locator('[data-status-filter="pinned"]')).toContainText('已置顶');

  // Switch tasks to verify Chinese nav history tooltips
  const recent = page.locator('[data-section="recent"]');
  await recent.locator('.task-item').filter({ hasText: '中文运行任务' }).click();
  await recent.locator('.task-item').filter({ hasText: '中文置顶任务' }).click();
  await expect(page.locator('[data-nav-back]')).toHaveAttribute('title', /后退至 中文运行任务/);

  // Open shortcuts modal with Mod+/ and verify Chinese headings
  await page.keyboard.press(`${MOD_KEY}+/`);
  const modal = page.locator('[data-shortcuts-modal]');
  await expect(modal).toBeVisible();
  await expect(modal).toContainText('快捷键速查');
  await expect(modal).toContainText('全局与导航');
  await expect(modal).toContainText('当前对话');
  await expect(modal).toContainText('阅读与图表');
  await expect(modal).toContainText('复制最新助手回复');
});
