import { expect, test } from '@playwright/test';
import { fixtureSettings, openFixtureApp, respond } from './app-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';
import type { AgentNode, ChatMessage, Command, ServerEvent, TaskRow } from '../src/lib/protocol/generated';

test('temporary lifetime is independent of memory and resets after a successful submission', async ({ page }) => {
  const starts: Extract<Command, { type: 'start_task' }>[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_settings') {
      const settings = fixtureSettings();
      settings.tuning.temporary_archive_secs = 73;
      return { type: 'settings', settings };
    }
    if (command.type === 'start_task') {
      starts.push(command);
      return { type: 'task_started', task_id: 'layout-task-0' };
    }
  }});
  const toggle = page.getByRole('button', { name: 'Temporary task', exact: true });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  await expect(toggle).toHaveAttribute('aria-pressed', 'false');
  await expect(toggle).toHaveAttribute('title', /73s/);
  await expect(toggle).toHaveAccessibleDescription(/73s after you read the latest result/);
  await toggle.click();
  await expect(toggle).toHaveAttribute('aria-pressed', 'true');
  for (const text of ['one temporary check', 'ordinary follow-up project']) {
    await goal.fill(text);
    await page.getByRole('button', { name: 'Start Task', exact: true }).click();
    await expect(goal).toHaveCount(0);
    await page.getByRole('button', { name: 'New Task', exact: true }).click();
    await expect(toggle).toHaveAttribute('aria-pressed', 'false');
  }
  expect(starts.map(({ temporary, use_memory }) => [temporary, use_memory])).toEqual([[true, true], [false, true]]);
});

const id = '550e8400-e29b-41d4-a716-446655440051';
function conversation(): TaskRow {
  return {
    id, owner: null, title: 'Clean up a test workspace', goal_text: 'Inspect a test workspace',
    workspace: '/private/tmp/example', status: 'succeeded', temporary: true, archived_at: null, unread: null,
    updated_at: '2026-12-12T12:00:00Z',
  };
}

test('automatic archiving keeps the opened conversation and unsent draft intact', async ({ page }) => {
  const root = conversation();
  const child = { ...root, id: 'child', title: 'Nested evidence', temporary: false, owner: { task_id: id, agent_id: 'owner' } };
  let refresh: () => void;
  const commands: string[] = [];
  await openFixtureApp(page, { command(command, _, socket, seq) {
    commands.push(command.type);
    if (command.type === 'list_tasks') {
      refresh = () => socket.send(JSON.stringify({ seq: 900, correlation: null, payload: { type: 'tasks_changed' } }));
      return { type: 'task_list', tasks: [root, child] };
    }
    if (command.type === 'subscribe_task') {
      const snapshot = respond(command, seq);
      if (snapshot.type === 'task_snapshot') return { ...snapshot, title: root.title, status: root.status };
    }
    if (command.type === 'set_task_archived') {
      expect(command).toEqual({ type: 'set_task_archived', task_id: id, archived: false });
      root.archived_at = null;
      root.temporary = false;
      queueMicrotask(refresh);
      return { type: 'ok', correlation: seq };
    }
  }});
  const recent = page.locator('[data-section="recent"] .task-item');
  const archive = page.getByRole('button', { name: 'Archive', exact: true });
  await recent.click();
  const draft = page.getByRole('textbox', { name: 'Chat message' });
  await draft.fill('finish this thought');
  const url = page.url();
  root.archived_at = '2026-12-12T12:15:00Z';
  refresh!();
  await expect(recent).toHaveCount(0);
  await expect(page.getByRole('heading', { name: root.title! })).toBeVisible();
  await expect(page.locator('.ws-header').getByRole('img', { name: 'Archive' })).toBeVisible();
  await expect(draft).toHaveValue('finish this thought');
  expect(page.url()).toBe(url);
  await archive.click();
  const archived = page.locator('[data-section="archive"] .task-item');
  await expect(archived).toHaveCount(1);
  await page.getByRole('textbox', { name: 'Filter tasks' }).fill('Nested evidence');
  await expect(page.locator('.subtask-item')).toHaveText('Nested evidence');
  await archived.click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Restore Conversation' }).click();
  await expect(archived).toHaveCount(0);
  await page.getByRole('button', { name: 'Tasks', exact: true }).click();
  await expect(recent).toHaveText(root.title!);
  await expect(draft).toHaveValue('finish this thought');
  expect(commands.filter((cmd) => cmd === 'subscribe_task')).toHaveLength(1);
  expect(commands).not.toContain('unsubscribe_task');
  expect(commands).not.toContain('delete_task');
});

test('touch users can keep a temporary task, archive a closed one and restore it', async ({ browser }) => {
  const page = await browser.newPage({ viewport: { width: 390, height: 740 }, hasTouch: true, reducedMotion: 'reduce' });
  const task = conversation();
  const changes: boolean[] = [];
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'list_tasks') return { type: 'task_list', tasks: [task] };
    if (command.type === 'set_task_archived') {
      changes.push(command.archived);
      task.archived_at = command.archived ? '2026-12-12T13:00:00Z' : null;
      if (!command.archived) task.temporary = false;
      queueMicrotask(() => socket.send(JSON.stringify({ seq: 1000 + seq, correlation: null, payload: { type: 'tasks_changed' } })));
      return { type: 'ok', correlation: seq };
    }
  }});
  await page.getByRole('button', { name: 'Open sidebar' }).tap();
  const recent = page.locator('[data-section="recent"] .task-actions');
  await expectUnobstructed(recent);
  await recent.tap();
  await page.getByRole('menuitem', { name: 'Keep Conversation' }).tap();
  await expect(page.locator('[data-section="recent"] [aria-label="Temporary task"]')).toHaveCount(0);
  await recent.tap();
  await page.getByRole('menuitem', { name: 'Archive Conversation' }).tap();
  await expect(recent).toHaveCount(0);
  await page.getByRole('button', { name: 'Archive', exact: true }).tap();
  const archived = page.locator('[data-section="archive"] .task-actions');
  await expectUnobstructed(archived);
  await archived.tap();
  await page.getByRole('menuitem', { name: 'Restore Conversation' }).tap();
  await expect(page.getByText('No archived conversations')).toBeVisible();
  await page.getByRole('button', { name: 'Tasks', exact: true }).tap();
  await expect(recent).toBeVisible();
  expect(changes).toEqual([false, true, false]);
  await expectNoHorizontalOverflow(page);
  await page.close();
});

test('a direct link to an archived conversation survives a delayed first list', async ({ page }) => {
  const root = { ...conversation(), archived_at: '2026-12-12T12:15:00Z' };
  let reads = 0;
  let releaseList: (() => void) | undefined;
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'list_tasks') {
      releaseList = () => socket.send(JSON.stringify({ seq, correlation: seq, payload: { type: 'task_list', tasks: [root] } }));
      return false;
    }
    if (command.type === 'subscribe_task') {
      reads++;
      const snapshot = respond(command, seq);
      if (snapshot.type === 'task_snapshot') return { ...snapshot, title: root.title, status: root.status };
    }
  }});
  await expect.poll(() => Boolean(releaseList)).toBe(true);
  await page.goto('/#conversation/' + root.id);
  await expect(page.getByRole('heading', { name: root.title! })).toBeVisible();
  releaseList!();
  await expect(page.getByRole('button', { name: 'Archive', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-section="archive"] .task-item.selected')).toHaveText(root.title!);
  expect(reads).toBe(1);
});

function delivery(seq: number): ChatMessage {
  return {
    id: 'result-' + seq, seq, task_id: id, timestamp: '2026-12-12T12:00:00Z',
    sender: { type: 'role', role: 'assistant' }, recipients: [], kind: 'delivery',
    content: 'Reviewed result ' + seq, reply_to: null, private: false, quote: null, deliveries: [],
  };
}

test('a read receipt needs the exact delivery in the foreground and a late acknowledgement cannot clear a newer result', async ({ page }) => {
  const task = conversation();
  task.unread = { revision: 'first', message_id: delivery(1).id };
  const receipts: string[] = [];
  let push: (payload: ServerEvent) => void;
  let acknowledgeFirst: () => void;
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'list_tasks') {
      push = (payload) => socket.send(JSON.stringify({ seq: 900, correlation: null, payload }));
      return { type: 'task_list', tasks: [task] };
    }
    if (command.type === 'subscribe_task') {
      const snapshot = respond(command, seq);
      if (snapshot.type === 'task_snapshot') return { ...snapshot, title: task.title, status: task.status };
    }
    if (command.type === 'mark_task_read') {
      expect(command.task_id).toBe(id);
      receipts.push(command.revision);
      if (command.revision === 'first') {
        acknowledgeFirst = () => socket.send(JSON.stringify({ seq, correlation: seq, payload: { type: 'ok', correlation: seq } }));
        return false;
      }
      task.unread = null;
      return { type: 'ok', correlation: seq };
    }
  }});
  const recent = page.locator('[data-section="recent"] .task-item');
  await expect(recent).toHaveAccessibleDescription('Unread result');
  await recent.click();
  await expect(page.getByRole('heading', { name: task.title! })).toBeVisible();
  const paint = () => page.evaluate(() => new Promise<void>((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await paint();
  expect(receipts).toEqual([]);
  await page.evaluate(() => {
    Object.defineProperty(document, 'hasFocus', { configurable: true, value: () => false });
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
  });
  push!({ type: 'task_chat', task_id: id, messages: [delivery(1)] });
  await expect(page.getByText('Reviewed result 1')).toBeVisible();
  await paint();
  expect(receipts).toEqual([]);
  await page.evaluate(() => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await paint();
  expect(receipts).toEqual([]);
  await page.evaluate(() => {
    Object.defineProperty(document, 'hasFocus', { configurable: true, value: () => true });
    window.dispatchEvent(new Event('focus'));
  });
  await expect.poll(() => receipts).toEqual(['first']);
  task.title = 'A second round';
  task.unread = { revision: 'second', message_id: delivery(2).id };
  push!({ type: 'tasks_changed' });
  await expect(recent).toHaveText(task.title);
  acknowledgeFirst!();
  await paint();
  await expect(recent).toHaveAccessibleDescription('Unread result');
  expect(receipts).toEqual(['first']);
  push!({ type: 'task_chat', task_id: id, messages: [delivery(2)] });
  await expect.poll(() => receipts).toEqual(['first', 'second']);
  await expect(recent).toHaveAccessibleDescription(/Completed/);
});

for (const { name, inSnapshot, delayedList } of [
  { name: 'opening an unread private result goes to its member channel', inSnapshot: true, delayedList: false },
  { name: 'a private result opens from a direct link when the task list arrives last', inSnapshot: true, delayedList: true },
  { name: 'a later private result leaves the current channel alone', inSnapshot: false, delayedList: false },
]) {
  test(name, async ({ page }) => {
    const task = conversation();
    const assistant: AgentNode = {
      id: 'assistant', task_id: id, parent_id: null, role: 'assistant', title: 'Root',
      model_binding: null, instruction: '', verification: null, status: 'succeeded', result: '',
    };
    const member: AgentNode = { ...assistant, id: 'peer', parent_id: assistant.id, role: 'executor', title: 'Peer' };
    const question: ChatMessage = {
      ...delivery(2), sender: { type: 'user' }, recipients: [member.id], kind: 'message', private: true,
      content: 'Please clarify', deliveries: [{ role: member.id, status: 'delivered', error: null }],
    };
    const reply: ChatMessage = {
      ...delivery(3), sender: { type: 'role', role: member.id }, kind: 'reply',
      reply_to: question.id, content: 'Private clarification',
    };
    task.unread = { revision: 'private', message_id: reply.id };
    const receipts: string[] = [];
    let sendReply: () => void;
    let releaseList: (() => void) | undefined;
    await openFixtureApp(page, { command(command, _, socket, seq) {
      if (command.type === 'list_tasks') {
        const payload: ServerEvent = { type: 'task_list', tasks: [task] };
        if (!delayedList) return payload;
        releaseList = () => socket.send(JSON.stringify({ seq, correlation: seq, payload }));
        return false;
      }
      if (command.type === 'subscribe_task') {
        const snapshot = respond(command, seq);
        const payload = { type: 'task_chat', task_id: id, messages: [reply] };
        sendReply = () => socket.send(JSON.stringify({ seq: 999, correlation: null, payload }));
        if (snapshot.type === 'task_snapshot') return {
          ...snapshot, status: task.status, agents: [assistant, member],
          messages: inSnapshot ? [delivery(1), question, reply] : [delivery(1), question],
        };
      }
      if (command.type === 'mark_task_read') {
        receipts.push(command.revision);
        return { type: 'ok', correlation: seq };
      }
    }});
    if (delayedList) {
      await expect.poll(() => Boolean(releaseList)).toBe(true);
      await page.goto('/#conversation/' + id);
      await expect(page.getByText('Reviewed result 1')).toBeVisible();
      expect(receipts).toEqual([]);
      releaseList!();
    } else {
      await page.locator('[data-section="recent"] .task-item').click();
    }
    if (!inSnapshot) {
      await expect(page.getByText('Reviewed result 1')).toBeVisible();
      sendReply!();
      await page.getByRole('button', { name: 'Members', exact: true }).click();
      await expect(page.getByText('Peer', { exact: true }).first()).toBeVisible();
      await expect(page.getByText('Reviewed result 1')).toBeVisible();
      await expect(page.getByText(reply.content)).toHaveCount(0);
      expect(receipts).toEqual([]);
      await page.getByText('Peer', { exact: true }).first().click();
    }
    await expect(page.getByText(reply.content)).toBeVisible();
    await expect.poll(() => receipts).toEqual(['private']);
  });
}

test('reading earlier messages keeps the offscreen final result unread', async ({ page }) => {
  const task = conversation();
  task.unread = { revision: 'latest', message_id: delivery(31).id };
  const receipts: string[] = [];
  let push: () => void;
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'list_tasks') return { type: 'task_list', tasks: [task] };
    if (command.type === 'subscribe_task') {
      const snapshot = respond(command, seq);
      const final = { ...delivery(31), content: 'A longer result with several paragraphs.\n\n'.repeat(12) };
      const payload = { type: 'task_chat', task_id: id, messages: [final] };
      push = () => socket.send(JSON.stringify({ seq: 901, correlation: null, payload }));
      if (snapshot.type === 'task_snapshot') return {
        ...snapshot, status: task.status, messages: Array.from({ length: 30 }, (_, i) => delivery(i + 1)),
      };
    }
    if (command.type === 'mark_task_read') {
      receipts.push(command.revision);
      return { type: 'ok', correlation: seq };
    }
  }});
  await page.locator('[data-section="recent"] .task-item').click();
  const stream = page.locator('.chat-stream');
  await expect(page.locator('#chat-message-result-30')).toBeInViewport();
  await stream.evaluate((el) => { el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); });
  await expect(page.locator('#chat-message-result-1')).toBeInViewport();
  push!();
  const result = page.locator('#chat-message-result-31');
  await expect(result).toBeAttached();
  await expect(result).not.toBeInViewport();
  expect(receipts).toEqual([]);
  await result.locator('.msg-content').evaluate((content) => {
    const stream = content.closest('.chat-stream')!;
    stream.scrollTop += content.getBoundingClientRect().top - stream.getBoundingClientRect().bottom + 1;
  });
  await expect(result.locator('.msg-content')).toBeInViewport();
  await page.evaluate(() => new Promise<void>((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  expect(receipts).toEqual([]);
  await result.scrollIntoViewIfNeeded();
  await expect.poll(() => receipts).toEqual(['latest']);
});

test('an open mobile drawer prevents reading a failure hidden behind it', async ({ browser }) => {
  const page = await browser.newPage({ viewport: { width: 390, height: 740 }, hasTouch: true, reducedMotion: 'reduce' });
  const task = conversation();
  task.status = 'failed';
  const receipts: string[] = [];
  let publish: () => void;
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'list_tasks') {
      publish = () => socket.send(JSON.stringify({ seq: 999, correlation: null, payload: { type: 'tasks_changed' } }));
      return { type: 'task_list', tasks: [task] };
    }
    if (command.type === 'subscribe_task') {
      const snapshot = respond(command, seq);
      if (snapshot.type === 'task_snapshot') return { ...snapshot, title: task.title, status: task.status };
    }
    if (command.type === 'mark_task_read') {
      receipts.push(command.revision);
      return { type: 'ok', correlation: seq };
    }
  }});
  const open = page.getByRole('button', { name: 'Open sidebar' });
  await open.tap();
  const recent = page.locator('[data-section="recent"] .task-item');
  await recent.tap();
  await expect(page.locator('.task-failure')).toBeVisible();
  await open.tap();
  task.unread = { revision: 'failure', message_id: null };
  publish!();
  await expect(recent).toHaveAccessibleDescription('Unread result');
  await page.evaluate(() => new Promise<void>((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  expect(receipts).toEqual([]);
  await page.locator('.sidebar-backdrop').tap({ position: { x: 380, y: 400 } });
  await expect.poll(() => receipts).toEqual(['failure']);
  await page.close();
});

test('failed follow-up is acknowledged only after the delivery error is shown', async ({ page }) => {
  const task = conversation();
  const sent: ChatMessage = {
    ...delivery(1), id: 'sent', sender: { type: 'user' }, kind: 'message', content: 'Can you check again?',
    deliveries: [{ role: 'assistant', status: 'pending', error: null }],
  };
  task.unread = { revision: 'delivery-error', message_id: sent.id };
  const receipts: string[] = [];
  let publishError: () => void;
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'list_tasks') return { type: 'task_list', tasks: [task] };
    if (command.type === 'subscribe_task') {
      const snapshot = respond(command, seq);
      publishError = () => {
        const failed = { ...sent, deliveries: [{ role: 'assistant', status: 'failed', error: 'Workspace unavailable' }] };
        const payload = { type: 'task_chat', task_id: id, messages: [failed] };
        socket.send(JSON.stringify({ seq: 999, correlation: null, payload }));
      };
      if (snapshot.type === 'task_snapshot') return { ...snapshot, status: task.status, messages: [sent] };
    }
    if (command.type === 'mark_task_read') {
      receipts.push(command.revision);
      return { type: 'ok', correlation: seq };
    }
  }});
  await page.locator('[data-section="recent"] .task-item').click();
  await expect(page.locator('.delivery-chip.pending')).toBeVisible();
  await page.evaluate(() => new Promise<void>((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  expect(receipts).toEqual([]);
  publishError!();
  await expect(page.locator('.delivery-chip.failed')).toContainText('Workspace unavailable');
  await expect.poll(() => receipts).toEqual(['delivery-error']);
});
