import { expect, test } from '@playwright/test';
import type { Command } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

for (const canResume of [true, false]) {
  test(`failed task retries in place with checkpoint availability ${canResume}`, async ({ page }) => {
    const sent: Command[] = [];
    await openFixtureApp(page, { command(command) {
      if (command.type === 'get_task_snapshot') {
        return { type: 'task_snapshot', title: null, task_id: command.task_id,
          recent_events: [], models: [], agents: [], messages: [], use_memory: true,
          decisions: [], can_resume: canResume, status: 'failed', goal_text: runningTask,
          progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } } };
      }
      if (command.type === 'retry_task' || command.type === 'resume_task') {
        sent.push(command);
        return { type: 'task_started', task_id: command.task_id };
      }
    } });
    await page.getByRole('listitem').filter({ hasText: runningTask }).locator('.task-item').click();
    await expect(page.getByRole('button', { name: '从头重试' })).toHaveCount(0);
    await page.getByRole('button', { name: '重试失败任务' }).click();
    await expect.poll(() => sent.map(({ type }) => type)).toEqual(['retry_task']);
    expect(sent[0]).toMatchObject({ task_id: 'layout-task-0' });
  });
}

test('paused work retains interrupted messages, lifetime metering and same-task continuation', async ({ page }) => {
  const sent: Command[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_task_snapshot') {
      return { type: 'task_snapshot', title: null, task_id: command.task_id,
        recent_events: [], models: [], agents: [], use_memory: true,
        decisions: [], can_resume: true, status: 'halted', goal_text: runningTask,
        messages: [{ id:'original',seq:1,task_id:command.task_id,timestamp:'2026-12-03T00:00:00Z',
          sender:{type:'user'},recipients:['root'],kind:'message',content:'Keep this request on resume.',
          reply_to:null,quote:null,private:false,deliveries:[{role:'root',status:'interrupted',error:'执行中断'}] }],
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0,
          recorded_usage: { metered_events: 5, input_tokens: 100, output_tokens: 20, cached_input_tokens: 50, input_tokens_without_cache_breakdown: 10 }, subtree_usage: { metered_events: 5, input_tokens: 100, output_tokens: 20, cached_input_tokens: 50, input_tokens_without_cache_breakdown: 10 } } };
    }
    if (command.type === 'resume_task') {
      sent.push(command);
      return { type:'task_started',task_id:command.task_id };
    }
  } });
  await page.getByRole('listitem').filter({ hasText: runningTask }).locator('.task-item').click();
  await expect(page.getByText('已中断，继续时恢复', { exact:false })).toBeVisible();
  await page.getByRole('button', { name:'运行详情' }).click();
  await expect(page.getByText('120 累计 tokens')).toBeVisible();
  await expect(page.getByText('10 tokens', {exact:true})).toBeVisible();
  await expect(page.getByText('缓存未知 10')).toBeVisible();
  await page.getByRole('button', { name:'继续任务' }).click();
  await expect.poll(() => sent.map(({ type }) => type)).toEqual(['resume_task']);
  expect(sent[0]).toMatchObject({task_id:'layout-task-0'});
});
