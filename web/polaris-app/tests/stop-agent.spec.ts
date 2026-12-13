import { expect, test } from '@playwright/test';
import type { AgentNode, Command } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

test('the member stop control sends a child-scoped command', async ({ page }) => {
  const taskId = 'layout-task-0';
  const root: AgentNode = {
    id: 'assistant', task_id: taskId, parent_id: null, role: 'assistant',
    title: '助理', status: 'waiting', model_binding: null, instruction: '',
    verification: null, result: '',
  };
  const child: AgentNode = { ...root, id: 'worker', parent_id: root.id, role: 'executor', title: '运行中的执行者', status: 'running' };
  const requests: Command[] = [];
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot', task_id: command.task_id, title: null, goal_text: runningTask,
          status: 'running', agents: [root, child], messages: [], recent_events: [], models: [],
          use_memory: false, decisions: [],
          progress: { steps: 0, tokens_used: 0, wall_clock_secs: 0, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
        };
      }
      if (command.type === 'stop_agent') {
        requests.push(command);
        return { type: 'ok', correlation: 0 };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await page.getByRole('button', { name: 'Members', exact: true }).click();
  await page.getByRole('button', { name: /^运行中的执行者/ }).click();
  await page.getByRole('button', { name: 'Stop member', exact: true }).click();
  await expect(page.getByText('Stop requested for member', { exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Stopping…' })).toBeDisabled();
  expect(requests).toEqual([{ type: 'stop_agent', task_id: taskId, agent_id: child.id }]);
});
