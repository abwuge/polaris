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

test('isolates unpromoted autonomous patrol tasks out of sidebar into Launchpad history drawer until promoted', async ({ page }) => {
  const stopped: string[] = [];
  const deleted: string[] = [];
  const opened: string[] = [];

  const tasks: TaskRow[] = [
    {
      ...makeTask('user-main', 'User primary task', 'succeeded', '/workspace/main', 15),
      autonomous: false,
      autonomous_background: false,
    },
    {
      ...makeTask('auto-bg-running', 'Patrol: inspect dormant repo', 'running', '/workspace/dormant', 1),
      autonomous: true,
      autonomous_background: true,
    },
    {
      ...makeTask('auto-bg-done', 'Patrol: audit open todos', 'succeeded', '/workspace/main', 5),
      autonomous: true,
      autonomous_background: true,
      unread: null,
    },
    {
      ...makeTask('auto-promoted', 'Promoted preview implementation', 'succeeded', '/workspace/main', 10),
      autonomous: true,
      autonomous_background: false,
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
      if (command.type === 'get_autonomous_snapshot') {
        return {
          type: 'autonomous_snapshot',
          snapshot: {
            settings: { ...fixtureSettings().autonomous, enabled: true, onboarding_dismissed: true },
            items: [],
            needs_onboarding: false,
            onboarding_task_id: null,
            host: null,
            providers: [],
            today_autonomous_tokens: 0,
          },
        };
      }
      if (command.type === 'stop_task') {
        stopped.push(command.task_id);
        return { type: 'ok', correlation: 0 };
      }
      if (command.type === 'delete_task') {
        deleted.push(command.task_id);
        return { type: 'ok', correlation: 0 };
      }
      if (command.type === 'subscribe_task') {
        opened.push(command.task_id);
      }
    },
  });

  // Main sidebar only shows user tasks + promoted autonomous tasks (no unpromoted background patrols).
  const recent = page.locator('[data-section="recent"]');
  await expect(recent.locator('.task-item')).toHaveText([
    'Promoted preview implementation',
    'User primary task',
  ]);
  await expect(page.locator('[data-section="projects"] .project-group')).toHaveCount(1);
  // Sidebar Tasks nav tab must not count background autonomous running tasks.
  await expect(page.locator('nav.nav-tabs .nav-badge')).toHaveCount(0);

  // Launchpad history drawer surfaces all autonomous patrol runs with running status & quick actions.
  const trigger = page.locator('[data-autonomous-history-trigger]');
  await expect(trigger).toBeVisible();
  await expect(trigger).toContainText('3');
  await trigger.click();

  const drawer = page.locator('[data-autonomous-history-drawer]');
  await expect(drawer).toBeVisible();
  await expect(drawer).toContainText('1 running');
  const historyRows = drawer.locator('[data-autonomous-history-row]');
  await expect(historyRows).toHaveCount(3);
  await expect(historyRows.nth(0)).toContainText('Patrol: inspect dormant repo');
  await expect(historyRows.nth(1)).toContainText('Patrol: audit open todos');
  await expect(historyRows.nth(2)).toContainText('Promoted preview implementation');
  await expect(historyRows.nth(2)).toContainText('In tasks');

  // Stop running patrol task and delete completed patrol task directly from the drawer.
  await historyRows.nth(0).getByRole('button', { name: 'Stop patrol task' }).click();
  await historyRows.nth(1).getByRole('button', { name: 'Delete patrol run' }).click();
  expect(stopped).toEqual(['auto-bg-running']);
  expect(deleted).toEqual(['auto-bg-done']);

  // Clicking a history item opens the full task and closes the drawer.
  await historyRows.nth(1).locator('.history-item').click();
  await expect(drawer).toHaveCount(0);
  await expect.poll(() => opened).toContain('auto-bg-done');
});

test('shows subtle long-term mark with focus tooltip and allows opt-out from context menu', async ({ page }) => {
  const cleared: Array<{ task_id: string; enabled: boolean }> = [];
  let refresh: (() => void) | undefined;

  const longTermTask: TaskRow = {
    ...makeTask('lt-task', 'Cache rollout soak', 'succeeded', '/workspace/polaris', 12),
    long_term: {
      focus: 'Monitor hit rate and memory stability over 48h',
      updated_at: new Date(Date.now() - 60_000).toISOString(),
    },
  };
  const normalTask: TaskRow = makeTask('normal-task', 'Quick typo fix', 'succeeded', '/workspace/polaris', 5);
  const tasks: TaskRow[] = [normalTask, longTermTask];

  await openFixtureApp(page, {
    command(command, _, socket) {
      if (command.type === 'list_tasks') {
        refresh = () =>
          socket.send(
            JSON.stringify({ seq: 901, correlation: null, payload: { type: 'tasks_changed' } }),
          );
        return { type: 'task_list', tasks };
      }
      if (command.type === 'set_task_long_term') {
        cleared.push({ task_id: command.task_id, enabled: command.enabled });
        if (!command.enabled) delete longTermTask.long_term;
        setTimeout(() => refresh?.(), 0);
        return { type: 'ok', correlation: 0 };
      }
    },
  });

  const recent = page.locator('[data-section="recent"]');
  const ltRow = recent.locator('.task-row', { hasText: 'Cache rollout soak' });
  const normalRow = recent.locator('.task-row', { hasText: 'Quick typo fix' });

  await expect(ltRow.locator('.long-term-mark')).toHaveCount(1);
  await expect(ltRow.locator('.long-term-mark')).toHaveAttribute(
    'title',
    'Long-term task · Monitor hit rate and memory stability over 48h',
  );
  await expect(normalRow.locator('.long-term-mark')).toHaveCount(0);

  // Normal task stays quiet in context menu (no long-term toggle clutter).
  await normalRow.locator('.task-item').click({ button: 'right' });
  await expect(page.getByRole('menuitem', { name: 'Stop Long-Term Watch' })).toHaveCount(0);
  await page.keyboard.press('Escape');

  // Long-term task offers 1-click opt-out in context menu.
  await ltRow.locator('.task-item').click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Stop Long-Term Watch' }).click();
  expect(cleared).toEqual([{ task_id: 'lt-task', enabled: false }]);
  await expect(ltRow.locator('.long-term-mark')).toHaveCount(0);
});
