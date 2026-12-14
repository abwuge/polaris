import { expect, test } from '@playwright/test';
import { fixtureSettings, openFixtureApp, respond } from './app-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';
import type { Command, TaskRow } from '../src/lib/protocol/generated';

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
  await expect(toggle).toHaveAccessibleDescription(/73s/);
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
