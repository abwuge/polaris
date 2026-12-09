import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { Frame, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

test('task title replaces the fallback without changing the selected conversation', async ({ page }) => {
  const taskId = 'layout-task-0';
  const title = '检查布局';
  let subscription: WebSocketRoute | undefined;
  let savedTitle: string | null = null;
  await openFixtureApp(page, {
    command(command, _attempt, socket) {
      if (command.type === 'subscribe_task') subscription = socket;
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [{
          id: taskId, owner: null, goal_text: runningTask, title: savedTitle,
          status: 'running', workspace: '/workspace/layout',
        }] };
      }
    },
  });

  const row = page.locator('.task-item');
  await expect(row).toContainText(runningTask);
  await row.click();
  await expect(page.getByRole('heading', { name: runningTask })).toBeVisible();
  const conversation = page.locator('[aria-label="助理"]');
  await expect(conversation.locator('article.msg').filter({ hasText: runningTask })).toBeVisible();
  await expect.poll(() => Boolean(subscription)).toBe(true);

  const push = (seq: number, payload: ServerEvent) => {
    const frame: Frame<ServerEvent> = { seq, correlation: null, payload };
    subscription!.send(JSON.stringify(frame));
  };
  savedTitle = title;
  push(100, { type: 'task_event', task_id: taskId, event: {
    seq: 1, task_id: taskId, agent_id: null, timestamp: '2026-12-01T00:00:00Z',
    kind: { type: 'task_title_changed', title }, executor_intent: null,
  } });
  push(101, { type: 'tasks_changed' });

  await expect(page.getByRole('heading', { name: title })).toBeVisible();
  await expect(row).toContainText(title);
  await expect(row).toHaveClass(/\bselected\b/);
  await expect(conversation.locator('article.msg').filter({ hasText: runningTask })).toBeVisible();
});
