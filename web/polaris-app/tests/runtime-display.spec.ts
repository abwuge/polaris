import { expect, test } from '@playwright/test';
import { fixtureSettings, openFixtureApp, respond, runningTask } from './app-fixture';

test('runtime workspace picker bounds distinct folders without exposing temporary or archived tasks', async ({ page }) => {
  const settings = fixtureSettings();
  settings.tuning.recent_workspaces_limit = 2;
  const paths = ['/workspace/layout', '/private/temp', '/private/archive', '/shared/one', '/shared/two'];
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'list_project_todos') return { type: 'project_todos', todos: [] };
      if (command.type === 'list_tasks') {
        const result = respond(command, seq);
        if (result.type === 'task_list') return {
          ...result,
          tasks: result.tasks.map((task, i) => ({
            ...task, workspace: paths[i], temporary: i === 1,
            archived_at: i === 2 ? '2026-12-12T12:00:00Z' : null,
          })),
        };
      }
    },
  });
  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();
  await page.getByRole('button', { name: 'Change workspace directory', exact: true }).click();
  await expect(
    page.locator('.workspace-popup .workspace-row').evaluateAll((rows) =>
      rows.map((row) => row.getAttribute('data-workspace-path')),
    ),
  ).resolves.toEqual(['/workspace/layout', '/shared/one']);
});

test('runtime activity feed takes newest matching events in reverse order', async ({ page }) => {
  const settings = fixtureSettings();
  settings.tuning.activity_events_limit = 2;
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'subscribe_task') {
        const result = respond(command, seq);
        if (result.type === 'task_snapshot') return {
          ...result,
          recent_events: [1, 2, 3, 4].map((step) => ({
            seq: step, task_id: command.task_id, agent_id: null, timestamp: '2026-12-13T04:42:00Z',
            executor_intent: null,
            kind: step === 3 ? { type: 'task_title_changed' as const, title: 'Renamed task' } : {
              type: 'self_report' as const, step, current_action: 'Activity ' + step,
              completed: [], blocked: null, self_assessment: null,
            },
          })),
        };
      }
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await page.getByRole('button', { name: 'Run Details' }).click();
  await expect(page.locator('.event-row')).toContainText(['Activity 4', 'Activity 2']);
  await expect(page.locator('.event-row')).toHaveCount(2);
});

test('runtime chat grouping includes the configured boundary and breaks beyond it', async ({ page }) => {
  const settings = fixtureSettings();
  settings.tuning.chat_group_secs = 2;
  const messages = [0, 2, 5].map((seconds, i) => ({
    id: 'gap-' + i, task_id: 'layout-task-0', seq: i + 1,
    timestamp: '2026-12-12T14:00:0' + seconds + 'Z', sender: { type: 'user' as const },
    kind: 'message' as const, content: 'Gap ' + i, recipients: [], private: false,
    reply_to: null, quote: null, images: [], deliveries: [],
  }));
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'subscribe_task' || command.type === 'get_task_chat') {
        const result = respond(command, seq);
        if (result.type === 'task_snapshot' || result.type === 'task_chat') return { ...result, messages };
      }
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator('#chat-message-gap-1')).toHaveClass(/\bgrouped\b/);
  await expect(page.locator('#chat-message-gap-2')).toBeVisible();
  await expect(page.locator('#chat-message-gap-2')).not.toHaveClass(/\bgrouped\b/);
});

test('runtime completed todo pages expand by the configured size and stop at the last row', async ({ page }) => {
  const settings = fixtureSettings();
  settings.tuning.closed_todos_page = 2;
  const todos = Array.from({ length: 5 }, (_, i) => ({
    id: 'done-' + i, workspace: '/workspace/layout', title: 'Finished item ' + i,
    description: '', closed: true, source: null,
  }));
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'list_project_todos') return { type: 'project_todos', todos };
    },
  });
  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();
  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Completed/ }).click();
  const rows = page.getByRole('heading', { name: /Finished item/ });
  const more = page.getByRole('button', { name: /Load more/ });
  await expect(rows).toHaveCount(2);
  await more.click();
  await expect(rows).toHaveCount(4);
  await more.click();
  await expect(rows).toHaveCount(5);
  await expect(more).toHaveCount(0);
});
