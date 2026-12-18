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
          id: taskId, owner: null, temporary: false, archived_at: null, unread: null, goal_text: runningTask, title: savedTitle,
          status: 'running', workspace: '/workspace/layout',
          updated_at: '2026-12-12T12:00:00Z',
        }] };
      }
    },
  });

  const row = page.locator('[data-section="recent"] .task-item');
  await expect(row).toContainText(runningTask);
  await row.click();
  await expect(page.getByRole('heading', { name: runningTask })).toBeVisible();
  const conversation = page.locator('[aria-label="Assistant"]');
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
  await expect(row).toHaveAttribute('title', `${title}\nRunning · layout`);
  await expect(row).toHaveText(title);
});

test('only overflowing task titles scroll on hover, without adding a status line', async ({ page }) => {
  const titles = ['短标题', '这是需要滚动显示的任务标题'.repeat(8)];
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks: titles.map((title, i) => ({
        id: `layout-task-${i}`, owner: null, temporary: false, archived_at: null, unread: null, title, goal_text: runningTask,
        status: 'running' as const, workspace: '/workspace/layout',
        updated_at: new Date(Date.UTC(2026, 11, 12, 12, 0 - i)).toISOString(),
      })) };
    },
  });
  const recent = page.locator('[data-section="recent"]');
  for (const title of titles) {
    const row = recent.locator('.task-item').filter({ hasText: title });
    await expect(row.locator('.task-item-title > span')).toHaveCSS('animation-name', 'none');
    await row.hover();
    await expect(row).toHaveAttribute('title', `${title}\nRunning · layout`);
    await expect(row).toHaveText(title);
    const metrics = await row.locator('.task-item-title > span').evaluate(text => {
      const clip = text.parentElement!;
      const animation = text.getAnimations()[0];
      animation.pause();
      animation.currentTime = 0;
      const start = text.getBoundingClientRect();
      animation.currentTime = Number(animation.effect!.getTiming().duration);
      const end = text.getBoundingClientRect();
      return { moved: start.left - end.left, gap: end.right - clip.getBoundingClientRect().right,
        lines: start.height / parseFloat(getComputedStyle(text).lineHeight) };
    });
    expect(metrics.lines).toBeCloseTo(1, 1);
    expect(metrics.gap).toBeCloseTo(0, 0);
    if (title === titles[0]) expect(metrics.moved).toBe(0);
    else expect(metrics.moved).toBeGreaterThan(0);
  }
  await page.emulateMedia({ reducedMotion: 'reduce' });
  const longRow = recent.locator('.task-item').last();
  await longRow.hover();
  await expect(longRow.locator('.task-item-title > span')).toHaveCSS('animation-name', 'none');
});

test('autonomous onboarding hides internal prompt and opens with Polaris proactive message', async ({ page }) => {
  const proactiveId = 'autonomous-onboard-1';
  const legacyId = 'autonomous-onboard-legacy';
  const greeting = 'Hello! Want to align how Polaris should help in the background?';
  const legacyRawPrompt = '[AUTONOMOUS_ONBOARDING]\nYou are conducting a natural alignment conversation.';
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return {
          type: 'task_list',
          tasks: [
            {
              id: proactiveId,
              owner: null,
              temporary: false,
              autonomous: true,
              archived_at: null,
              unread: null,
              title: 'Align autonomous preferences',
              goal_text: '',
              status: 'succeeded',
              workspace: '/workspace/layout',
              updated_at: '2026-12-18T01:00:00Z',
            },
            {
              id: legacyId,
              owner: null,
              temporary: false,
              autonomous: true,
              archived_at: null,
              unread: null,
              title: null,
              goal_text: legacyRawPrompt,
              status: 'succeeded',
              workspace: '/workspace/layout',
              updated_at: '2026-12-18T00:00:00Z',
            },
          ],
        };
      }
      if ((command.type === 'subscribe_task' || command.type === 'get_task_snapshot') && command.task_id === proactiveId) {
        return {
          type: 'task_snapshot',
          task_id: proactiveId,
          title: 'Align autonomous preferences',
          can_resume: false,
          recent_events: [],
          models: [],
          agents: [
            {
              id: 'assistant-1',
              task_id: proactiveId,
              parent_id: null,
              role: 'assistant',
              model_binding: null,
              title: 'Assistant',
              instruction: '',
              verification: null,
              status: 'succeeded',
              result: greeting,
            },
          ],
          messages: [
            {
              id: 'msg-greeting-1',
              task_id: proactiveId,
              seq: 1,
              timestamp: '2026-12-18T01:00:01Z',
              sender: { type: 'role', role: 'assistant-1' },
              recipients: [],
              kind: 'delivery',
              content: greeting,
              private: false,
              reply_to: null,
              quote: null,
              deliveries: [],
              images: [],
            },
          ],
          use_memory: true,
          decisions: [],
          status: 'succeeded',
          goal_text: '',
          initial_images: [],
          progress: {
            steps: 1,
            tokens_used: 0,
            wall_clock_secs: 1,
            pct_used: 0,
            recorded_usage: { input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0, metered_events: 0 },
            subtree_usage: { input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0, metered_events: 0 },
          },
        };
      }
      if ((command.type === 'subscribe_task' || command.type === 'get_task_snapshot') && command.task_id === legacyId) {
        return {
          type: 'task_snapshot',
          task_id: legacyId,
          title: null,
          can_resume: false,
          recent_events: [],
          models: [],
          agents: [
            {
              id: 'assistant-legacy',
              task_id: legacyId,
              parent_id: null,
              role: 'assistant',
              model_binding: null,
              title: 'Assistant',
              instruction: '',
              verification: null,
              status: 'succeeded',
              result: greeting,
            },
          ],
          messages: [
            {
              id: 'msg-greeting-legacy',
              task_id: legacyId,
              seq: 1,
              timestamp: '2026-12-18T00:00:01Z',
              sender: { type: 'role', role: 'assistant-legacy' },
              recipients: [],
              kind: 'delivery',
              content: greeting,
              private: false,
              reply_to: null,
              quote: null,
              deliveries: [],
              images: [],
            },
          ],
          use_memory: true,
          decisions: [],
          status: 'succeeded',
          goal_text: legacyRawPrompt,
          initial_images: [],
          progress: {
            steps: 1,
            tokens_used: 0,
            wall_clock_secs: 1,
            pct_used: 0,
            recorded_usage: { input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0, metered_events: 0 },
            subtree_usage: { input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0, metered_events: 0 },
          },
        };
      }
    },
  });

  const rows = page.locator('[data-section="recent"] .task-item');
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0)).toContainText('Align autonomous preferences');
  await expect(rows.nth(1)).toContainText('Align autonomous preferences');
  await expect(rows.nth(1)).not.toContainText('[AUTONOMOUS_ONBOARDING]');

  // Open structured proactive onboarding task: no user goal bubble, Polaris opens first.
  await rows.nth(0).click();
  await expect(page.getByRole('heading', { name: 'Align autonomous preferences' })).toBeVisible();
  await expect(page.locator('#chat-message-goal')).toHaveCount(0);
  await expect(page.locator('[aria-label="Assistant"]')).toContainText(greeting);

  // Open legacy onboarding task: defensive sanitization hides [AUTONOMOUS_ONBOARDING] prompt too.
  await rows.nth(1).click();
  await expect(page.getByRole('heading', { name: 'Align autonomous preferences' })).toBeVisible();
  await expect(page.locator('#chat-message-goal')).toHaveCount(0);
  await expect(page.locator('[aria-label="Assistant"]')).not.toContainText('[AUTONOMOUS_ONBOARDING]');
  await expect(page.locator('[aria-label="Assistant"]')).toContainText(greeting);
});
