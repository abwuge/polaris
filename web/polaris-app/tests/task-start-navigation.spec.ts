import { expect, test } from '@playwright/test';
import type { AutonomousItem, AutonomousSnapshot, ServerEvent, TaskRow } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp, respond, runningTask } from './app-fixture';

test.use({ reducedMotion: 'reduce' });

function makeTaskRow(id: string, title: string, status: TaskRow['status'] = 'running'): TaskRow {
  return {
    id,
    owner: null,
    temporary: false,
    archived_at: null,
    unread: null,
    status,
    title,
    goal_text: title,
    workspace: '/workspace/layout',
    updated_at: '2026-12-18T12:00:00Z',
  };
}

function makeSnapshot(taskId: string, title: string, status: TaskRow['status'] = 'running'): ServerEvent {
  return {
    type: 'task_snapshot',
    title,
    task_id: taskId,
    recent_events: [],
    models: [],
    agents: [],
    messages: [],
    use_memory: true,
    initial_images: [],
    can_resume: status === 'halted',
    decisions: [],
    status,
    goal_text: title,
    progress: {
      steps: 1,
      tokens_used: 10,
      wall_clock_secs: 1,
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

test('stays on the newly selected task when a pending start_task responds later', async ({ page }) => {
  const newTaskId = 'started-task-delayed';
  const newTaskTitle = 'Delayed task start';
  const tasks: TaskRow[] = [
    makeTaskRow('layout-task-0', runningTask, 'running'),
    makeTaskRow('layout-task-1', 'Other existing task', 'succeeded'),
  ];
  let releaseStart: (() => void) | null = null;
  const subscribed: string[] = [];

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [...tasks] };
      }
      if (command.type === 'subscribe_task') {
        subscribed.push(command.task_id);
        const row = tasks.find((item) => item.id === command.task_id);
        return makeSnapshot(command.task_id, row?.title ?? command.task_id, row?.status ?? 'running');
      }
      if (command.type === 'start_task') {
        releaseStart = () => {
          tasks.unshift(makeTaskRow(newTaskId, newTaskTitle, 'running'));
          socket.send(JSON.stringify({
            seq,
            correlation: seq,
            payload: { type: 'task_started', task_id: newTaskId },
          }));
        };
        return false;
      }
    },
  });

  await page.getByRole('textbox', { name: 'Task goal' }).fill(newTaskTitle);
  await page.getByRole('button', { name: 'Start Task', exact: true }).click();
  await expect.poll(() => Boolean(releaseStart)).toBe(true);

  // Switch to another task before start_task responds.
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Other existing task' }).click();
  await expect(page.getByRole('heading', { name: 'Other existing task' })).toBeVisible();

  // Now the original start_task responds.
  releaseStart!();

  // The new task appears in the sidebar, but the user stays on the task they switched to.
  await expect(page.locator('[data-section="recent"] .task-item').filter({ hasText: newTaskTitle })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Other existing task' })).toBeVisible();
  await expect(page.locator('[data-section="recent"] .task-item.selected')).toContainText('Other existing task');
  expect(subscribed).toEqual(['layout-task-1']);

  // Returning to New Task shows the draft was cleared and is ready again.
  await page.getByRole('button', { name: 'New Task', exact: true }).click();
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  await expect(goal).toHaveValue('');
  await expect(goal).not.toHaveAttribute('readonly', '');
});

test('does not hijack New Task if the user left and returned before start_task responds', async ({ page }) => {
  const newTaskId = 'started-task-roundtrip';
  const tasks: TaskRow[] = [makeTaskRow('layout-task-1', 'Other existing task', 'succeeded')];
  let releaseStart: (() => void) | null = null;
  const subscribed: string[] = [];

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [...tasks] };
      }
      if (command.type === 'subscribe_task') {
        subscribed.push(command.task_id);
        const row = tasks.find((item) => item.id === command.task_id);
        return makeSnapshot(command.task_id, row?.title ?? command.task_id, row?.status ?? 'running');
      }
      if (command.type === 'start_task') {
        releaseStart = () => {
          tasks.unshift(makeTaskRow(newTaskId, 'Roundtrip started task', 'running'));
          socket.send(JSON.stringify({
            seq,
            correlation: seq,
            payload: { type: 'task_started', task_id: newTaskId },
          }));
        };
        return false;
      }
    },
  });

  await page.getByRole('textbox', { name: 'Task goal' }).fill('Roundtrip started task');
  await page.getByRole('button', { name: 'Start Task', exact: true }).click();
  await expect.poll(() => Boolean(releaseStart)).toBe(true);

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Other existing task' }).click();
  await expect(page.getByRole('heading', { name: 'Other existing task' })).toBeVisible();

  await page.getByRole('button', { name: 'New Task', exact: true }).click();
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toBeVisible();

  releaseStart!();

  await expect(page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Roundtrip started task' })).toBeVisible();
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toBeVisible();
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toHaveValue('');
  expect(subscribed).toEqual(['layout-task-1']);
});

test('stays on non-task view when start_task responds after user navigates to settings', async ({ page }) => {
  const newTaskId = 'started-task-while-in-settings';
  const tasks: TaskRow[] = [makeTaskRow('layout-task-0', runningTask, 'running')];
  let releaseStart: (() => void) | null = null;

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [...tasks] };
      }
      if (command.type === 'start_task') {
        releaseStart = () => {
          tasks.unshift(makeTaskRow(newTaskId, 'Started before settings', 'running'));
          socket.send(JSON.stringify({
            seq,
            correlation: seq,
            payload: { type: 'task_started', task_id: newTaskId },
          }));
        };
        return false;
      }
    },
  });

  await page.getByRole('textbox', { name: 'Task goal' }).fill('Started before settings');
  await page.getByRole('button', { name: 'Start Task', exact: true }).click();
  await expect.poll(() => Boolean(releaseStart)).toBe(true);

  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Models & Accounts' })).toBeVisible();

  releaseStart!();

  await expect(page.getByRole('heading', { name: 'Models & Accounts' })).toBeVisible();
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Started before settings' })).toBeVisible();
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toBeVisible();
});

test('opens the started task normally when the user stays on New Task waiting', async ({ page }) => {
  const newTaskId = 'started-task-normal';
  const tasks: TaskRow[] = [makeTaskRow('layout-task-0', runningTask, 'running')];
  let releaseStart: (() => void) | null = null;

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [...tasks] };
      }
      if (command.type === 'subscribe_task') {
        const row = tasks.find((item) => item.id === command.task_id);
        return makeSnapshot(command.task_id, row?.title ?? command.task_id, row?.status ?? 'running');
      }
      if (command.type === 'start_task') {
        releaseStart = () => {
          tasks.unshift(makeTaskRow(newTaskId, 'Normal waited task', 'running'));
          socket.send(JSON.stringify({
            seq,
            correlation: seq,
            payload: { type: 'task_started', task_id: newTaskId },
          }));
        };
        return false;
      }
    },
  });

  await page.getByRole('textbox', { name: 'Task goal' }).fill('Normal waited task');
  await page.getByRole('button', { name: 'Start Task', exact: true }).click();
  await expect.poll(() => Boolean(releaseStart)).toBe(true);

  releaseStart!();

  await expect(page.getByRole('heading', { name: 'Normal waited task' })).toBeVisible();
});

test('stays on the switched task when a delayed retry_task response arrives', async ({ page }) => {
  const tasks: TaskRow[] = [
    makeTaskRow('failed-task', 'Failed task to retry', 'failed'),
    makeTaskRow('other-task', 'Other task to inspect', 'succeeded'),
  ];
  let releaseRetry: (() => void) | null = null;

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [...tasks] };
      }
      if (command.type === 'subscribe_task') {
        const row = tasks.find((item) => item.id === command.task_id);
        return makeSnapshot(command.task_id, row?.title ?? command.task_id, row?.status ?? 'running');
      }
      if (command.type === 'retry_task') {
        releaseRetry = () => {
          tasks[0] = { ...tasks[0], status: 'running' };
          socket.send(JSON.stringify({
            seq,
            correlation: seq,
            payload: { type: 'task_started', task_id: command.task_id },
          }));
        };
        return false;
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Failed task to retry' }).click();
  await page.getByRole('button', { name: 'Retry Failed Task' }).click();
  await expect.poll(() => Boolean(releaseRetry)).toBe(true);

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Other task to inspect' }).click();
  await expect(page.getByRole('heading', { name: 'Other task to inspect' })).toBeVisible();

  releaseRetry!();

  await expect(page.getByRole('heading', { name: 'Other task to inspect' })).toBeVisible();
  await expect(page.locator('[data-section="recent"] .task-item.selected')).toContainText('Other task to inspect');
});

test('stays on the switched task when a delayed autonomous preview accept resolves', async ({ page }) => {
  const item: AutonomousItem = {
    id: 'preview-item-delayed',
    kind: 'preview',
    status: 'active',
    workspace: '/workspace/layout',
    task_id: 'patrol-task-delayed',
    title: 'Delayed preview item',
    summary: 'Confirm to continue.',
    cost_summary: null,
    preview_artifact_id: null,
    preview_html: '<!doctype html><html><body><p>Preview</p></body></html>',
    quick_replies: [],
    commit_sha: null,
    unread: true,
    created_at: '2026-12-18T02:00:00Z',
    updated_at: '2026-12-18T02:00:00Z',
  };
  const snapshot: AutonomousSnapshot = {
    settings: {
      ...fixtureSettings().autonomous,
      enabled: true,
      onboarding_dismissed: true,
    },
    items: [item],
    needs_onboarding: false,
    onboarding_task_id: null,
    host: null,
    providers: [],
    today_autonomous_tokens: 0,
  };
  const tasks: TaskRow[] = [makeTaskRow('other-task', 'Other existing task', 'succeeded')];
  let releaseAccept: (() => void) | null = null;

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [...tasks] };
      }
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot };
      }
      if (command.type === 'subscribe_task') {
        const row = tasks.find((t) => t.id === command.task_id);
        return makeSnapshot(command.task_id, row?.title ?? command.task_id, row?.status ?? 'running');
      }
      if (command.type === 'act_on_autonomous_item' && command.action === 'accept') {
        releaseAccept = () => {
          tasks.unshift(makeTaskRow('patrol-task-delayed', 'Delayed preview item', 'running'));
          socket.send(JSON.stringify({
            seq,
            correlation: seq,
            payload: { type: 'task_started', task_id: 'patrol-task-delayed' },
          }));
        };
        return false;
      }
      if (command.type === 'act_on_autonomous_item') {
        return { type: 'autonomous_item_updated', item };
      }
      return respond(command, seq);
    },
  });

  await page.locator('.orbit-bubble').first().click();
  const dialog = page.getByRole('dialog', { name: 'Delayed preview item' });
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: 'Accept', exact: true }).click();
  await expect.poll(() => Boolean(releaseAccept)).toBe(true);

  // Close the modal and switch to another task while the autonomous accept request is still in flight.
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Other existing task' }).click();
  await expect(page.getByRole('heading', { name: 'Other existing task' })).toBeVisible();

  releaseAccept!();

  await expect(page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Delayed preview item' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Other existing task' })).toBeVisible();
  await expect(page.locator('[data-section="recent"] .task-item.selected')).toContainText('Other existing task');
});
