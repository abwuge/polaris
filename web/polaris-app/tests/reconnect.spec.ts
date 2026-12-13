import { expect, test, type WebSocketRoute } from '@playwright/test';
import { openFixtureApp, runningTask } from './app-fixture';

test('retries a server cutover and subscribes to the open conversation again', async ({ page }) => {
  let oldSocket: WebSocketRoute | undefined;
  const subscriptions: number[] = [];
  await openFixtureApp(page, {
    connect(socket, attempt) {
      if (attempt === 1) oldSocket = socket;
      if (attempt === 2) {
        socket.close({ code: 1012 });
        return false;
      }
    },
    command(command, attempt) {
      if (command.type === 'subscribe_task' && command.task_id === 'layout-task-0') {
        subscriptions.push(attempt);
      }
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect.poll(() => subscriptions).toEqual([1]);
  oldSocket?.close({ code: 1012 });
  await expect.poll(() => subscriptions, { timeout: 10000 }).toEqual([1, 3]);
  await expect(page.getByRole('button', { name: 'Run Details' })).toBeVisible();
});

test('replays a task submitted at cutover with the same request ID', async ({ page }) => {
  const submissions: string[] = [];
  await openFixtureApp(page, {
    command(command, attempt, socket) {
      if (command.type !== 'start_task') return;
      submissions.push(command.request_id);
      if (attempt === 1) {
        socket.close({ code: 1012 });
        return false;
      }
      return { type: 'task_started', task_id: 'layout-task-0' };
    },
  });
  await page.getByRole('textbox', { name: 'Task goal' }).fill('Start during cutover');
  await page.getByRole('button', { name: 'Start Task' }).click();
  await expect(page.getByRole('button', { name: 'Run Details' })).toBeVisible();
  expect(submissions).toHaveLength(2);
  expect(submissions[0]).toMatch(/^[0-9a-f-]{36}$/);
  expect(submissions[1]).toBe(submissions[0]);
});

test('replays an unacknowledged chat message without a new message ID', async ({ page }) => {
  const submissions: string[] = [];
  await openFixtureApp(page, {
    command(command, attempt, socket) {
      if (command.type !== 'send_message') return;
      submissions.push(command.message_id);
      if (attempt === 1) {
        socket.close({ code: 1012 });
        return false;
      }
      return { type: 'ok', correlation: 0 };
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const draft = page.getByRole('textbox', { name: 'Chat message' });
  await draft.fill('A message at cutover');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(draft).toHaveValue('');
  expect(submissions).toHaveLength(2);
  expect(submissions[1]).toBe(submissions[0]);
});
