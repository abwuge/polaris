import { expect, test } from '@playwright/test';
import { openFixtureApp } from './app-fixture';

test('copies a conversation link and opens its task after browser reload', async ({ page, context, browserName }) => {
  const id = '550e8400-e29b-41d4-a716-446655440000';
  const title = 'Linked conversation';
  const snapshots: string[] = [];
  // WebKit grants writes on a user click and only exposes the read permission.
  await context.grantPermissions(browserName === 'webkit' ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [{
          id, owner: null, temporary: false, archived_at: null, unread: null, title, goal_text: title, status: 'succeeded', workspace: '/workspace/layout',
          updated_at: '2026-12-12T12:00:00Z',
        }] };
      }
      if (command.type === 'subscribe_task') {
        snapshots.push(command.task_id);
        return {
          type: 'task_snapshot', task_id: command.task_id, title, goal_text: title,
          status: 'succeeded', agents: [], messages: [], recent_events: [], models: [],
          use_memory: false, decisions: [],
          progress: { steps: 0, tokens_used: 0, wall_clock_secs: 0, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
        };
      }
    },
  });

  const recentRow = page.locator('[data-section="recent"] .task-row');
  await recentRow.hover();
  await recentRow.getByRole('button', { name: 'Conversation actions: ' + title }).click();
  await page.getByRole('menuitem', { name: 'Copy Link' }).click();
  const link = await page.evaluate(() => navigator.clipboard.readText());
  expect(link).toBe(new URL('/#conversation/' + id, page.url()).href);
  await page.goto(link);
  await expect(page.getByRole('heading', { name: title })).toBeVisible();
  await page.reload();
  await expect(page.getByRole('heading', { name: title })).toBeVisible();
  expect(snapshots).toEqual([id, id]);
});
