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
  await expect(page.locator('.workspace-popup .task-control-option span')).toHaveText(['/workspace/layout', '/shared/one']);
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
