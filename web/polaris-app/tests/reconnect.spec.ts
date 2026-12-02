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
  await page.getByRole('listitem').filter({ hasText: runningTask }).locator('.task-item').click();
  await expect.poll(() => subscriptions).toEqual([1]);
  oldSocket?.close({ code: 1012 });
  await expect.poll(() => subscriptions, { timeout: 10000 }).toEqual([1, 3]);
  await expect(page.getByRole('button', { name: '运行详情' })).toBeVisible();
});
