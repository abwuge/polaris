import { expect, test } from '@playwright/test';
import type { TaskRow, TaskStatus } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';

function makeTask(
  id: string,
  title: string,
  status: TaskStatus,
  workspace: string,
  minutesAgo: number,
  owner: TaskRow['owner'] = null,
): TaskRow {
  return {
    id,
    owner,
    temporary: false,
    archived_at: null, unread: null,
    title,
    goal_text: title,
    status,
    workspace,
    updated_at: new Date(Date.UTC(2026, 11, 12, 12, 0) - minutesAgo * 60_000).toISOString(),
  };
}

test('groups sidebar tasks into recent (capped at 8 without expand), projects (5 + expand) and flat all (5 + expand)', async ({ page }) => {
  const tasks: TaskRow[] = [
    // 2 running + 1 failed + 1 halted (focus) + 10 completed = 14 roots across 2 workspaces
    makeTask('p-run-1', 'Alpha running task', 'running', '/workspace/alpha', 15),
    makeTask('p-run-1-sub', 'Alpha subtask', 'running', '/workspace/alpha', 10, {
      task_id: 'p-run-1',
      agent_id: 'agent-1',
    }),
    makeTask('b-run-1', 'Beta running task', 'running', '/workspace/beta', 5),
    makeTask('p-fail-1', 'Alpha failed task', 'failed', '/workspace/alpha', 25),
    makeTask('p-halt-1', 'Alpha halted task', 'halted', '/workspace/alpha', 40),
    makeTask('b-ok-1', 'Beta latest done', 'succeeded', '/workspace/beta', 2),
    makeTask('p-ok-1', 'Alpha done 1', 'succeeded', '/workspace/alpha', 8),
    makeTask('p-ok-2', 'Alpha done 2', 'succeeded', '/workspace/alpha', 12),
    makeTask('p-ok-3', 'Alpha done 3', 'succeeded', '/workspace/alpha', 20),
    makeTask('p-ok-4', 'Alpha done 4', 'succeeded', '/workspace/alpha', 30),
    makeTask('p-ok-5', 'Alpha done 5', 'succeeded', '/workspace/alpha', 50),
    makeTask('p-ok-6', 'Alpha done 6', 'succeeded', '/workspace/alpha', 60),
    makeTask('b-ok-2', 'Beta done 2', 'succeeded', '/workspace/beta', 70),
    makeTask('b-ok-3', 'Beta done 3', 'succeeded', '/workspace/beta', 80),
    makeTask('b-ok-4', 'Beta done 4', 'succeeded', '/workspace/beta', 90),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
    },
  });

  // 1. Recent section: 8 items, no expand button
  const recent = page.locator('[data-section="recent"]');
  await expect(recent.locator('.major-header')).toHaveText('Recent');
  await expect(recent.locator('.task-item')).toHaveCount(8);
  await expect(recent.locator('.group-more-btn')).toHaveCount(0);
  // Running tasks come first in Recent even if Beta latest done has a newer timestamp
  await expect(recent.locator('.task-item').first()).toHaveText('Beta running task');
  await expect(recent.locator('.task-item').nth(1)).toHaveText('Alpha running task');
  await expect(recent.locator('.task-item').nth(2)).toHaveText('Alpha failed task');
  await expect(recent.locator('.task-item').nth(3)).toHaveText('Alpha halted task');
  await expect(recent.locator('.task-item').nth(4)).toHaveText('Beta latest done');

  // Inline subtask expand & selection inside sidebar
  const subToggle = recent.getByRole('button', { name: 'Expand 1 subtasks' });
  await expect(subToggle).toBeVisible();
  await subToggle.click();
  const subItem = recent.locator('.subtask-item').filter({ hasText: 'Alpha subtask' });
  await expect(subItem).toBeVisible();
  await subItem.click();
  await expect(subItem).toHaveClass(/\bselected\b/);

  // 2. Projects section: workspace groups each default to 5 rows and expand on click
  const projects = page.locator('[data-section="projects"]');
  const alphaGroup = projects.locator('.project-group[data-workspace="/workspace/alpha"]');
  const betaGroup = projects.locator('.project-group[data-workspace="/workspace/beta"]');
  await expect(alphaGroup.locator('.task-item')).toHaveCount(5);
  await expect(alphaGroup.locator('.group-more-btn')).toHaveText('+4');
  await expect(alphaGroup.locator('.group-more-btn')).toHaveAccessibleName('Show 4 more');
  await expect(betaGroup.locator('.task-item')).toHaveCount(5);
  await expect(betaGroup.locator('.group-more-btn')).toHaveCount(0);

  await alphaGroup.locator('.group-more-btn').click();
  await expect(alphaGroup.locator('.task-item')).toHaveCount(9);
  await expect(alphaGroup.locator('.group-more-btn')).toHaveText('');
  await expect(alphaGroup.locator('.group-more-btn')).toHaveAccessibleName('Collapse');
  await alphaGroup.locator('.group-more-btn').click();
  await expect(alphaGroup.locator('.task-item')).toHaveCount(5);

  // Clicking '+' on a workspace group selects that workspace and opens new task composer
  await betaGroup.locator('.project-head').hover();
  await betaGroup.getByRole('button', { name: 'New task in beta' }).click();
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'New Task' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Change workspace directory', exact: true })).toHaveAttribute('title', '/workspace/beta');

  // 3. Flat chronological All section: purely sorted by updated_at desc, default 5 rows + expand
  const all = page.locator('[data-section="all"]');
  await expect(all.locator('.task-item')).toHaveCount(5);
  await expect(all.locator('.task-item').first()).toHaveText('Beta latest done');
  await expect(all.locator('.group-more-btn')).toHaveText('+9');
  await expect(all.locator('.group-more-btn')).toHaveAccessibleName('Show 9 more');
  await all.locator('.group-more-btn').click();
  await expect(all.locator('.task-item')).toHaveCount(14);

  // 4. Search bypasses caps and matches subtasks
  const search = page.getByRole('textbox', { name: 'Filter tasks' });
  await search.fill('Alpha subtask');
  await expect(recent.locator('.task-item')).toHaveCount(1);
  await expect(recent.locator('.subtask-item')).toContainText('Alpha subtask');
});

test('recent section expands beyond 8 when more than 8 tasks are running', async ({ page }) => {
  const tasks: TaskRow[] = Array.from({ length: 12 }, (_, i) =>
    makeTask(
      `run-${i}`,
      i < 10 ? `Running task ${i}` : `History task ${i}`,
      i < 10 ? 'running' : 'succeeded',
      '/workspace/alpha',
      i,
    ),
  );

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
    },
  });

  const recent = page.locator('[data-section="recent"]');
  await expect(recent.locator('.task-item')).toHaveCount(10);
  await expect(recent.locator('.group-more-btn')).toHaveCount(0);
});

test('unread results outrank newer running work and both survive a small recent limit', async ({ page }) => {
  const task = (name: string, status: TaskStatus, age: number) =>
    makeTask(name, name, status, '/workspace/alpha', age);
  const root = task('Older completed', 'succeeded', 60);
  const child = { ...task('Child reply', 'succeeded', 30), owner: { task_id: 'Parent', agent_id: 'assistant' } };
  root.unread = { revision: 'v1', message_id: 'one' };
  child.unread = { revision: 'v2', message_id: 'two' };
  const tasks = [
    task('Busy', 'running', 0), task('Pending', 'pending', 2), task('Already read', 'succeeded', 1),
    task('Parent', 'succeeded', 31), root, child,
  ];
  let refresh: () => void;
  await openFixtureApp(page, { command(command, _, socket) {
    if (command.type === 'get_settings') {
      const settings = fixtureSettings();
      settings.tuning.recent_tasks_limit = 1;
      settings.tuning.task_group_rows = 2;
      return { type: 'settings', settings };
    }
    if (command.type === 'list_tasks') {
      refresh = () => socket.send(JSON.stringify({ seq: 900, correlation: null, payload: { type: 'tasks_changed' } }));
      return { type: 'task_list', tasks };
    }
  }});
  const recent = page.locator('[data-section="recent"]');
  const rows = recent.locator('.task-item');
  await expect(rows).toHaveText(['Parent', 'Older completed', 'Busy', 'Pending']);
  await expect(rows.first()).toHaveAccessibleDescription('Unread result');
  await recent.getByRole('button', { name: 'Expand 1 subtasks' }).click();
  await expect(recent.locator('.subtask-item')).toHaveAccessibleDescription('Unread result');
  await expect(page.locator('[data-section="projects"] .task-item')).toHaveCount(2);
  await expect(page.locator('[data-section="all"] .task-item')).toHaveText(['Busy', 'Already read']);
  child.unread = null;
  root.unread = null;
  refresh!();
  await expect(rows).toHaveText(['Busy', 'Pending']);
});
