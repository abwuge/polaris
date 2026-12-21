import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { Command, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, respond, runningTask } from './app-fixture';

for (const canResume of [true, false]) {
  test(`failed task retries in place with checkpoint availability ${canResume}`, async ({ page }) => {
    const sent: Command[] = [];
    await openFixtureApp(page, { command(command) {
      if (command.type === 'subscribe_task') {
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
    await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
    await expect(page.getByRole('button', { name: 'Retry from start' })).toHaveCount(0);
    await page.getByRole('button', { name: 'Retry Failed Task' }).click();
    await expect.poll(() => sent.map(({ type }) => type)).toEqual(['retry_task']);
    expect(sent[0]).toMatchObject({ task_id: 'layout-task-0' });
  });
}

test('a paused delivery shows the next action and keeps diagnostics out of the toolbar', async ({ page }) => {
  let socket: WebSocketRoute | undefined;
  const reason = 'Approve Git signing and choose Resume Task.';
  const diagnostic = 'git: ' + 'details'.repeat(100);
  await openFixtureApp(page, { command(command, _attempt, ws, frameSeq) {
    if (command.type === 'subscribe_task') {
      socket = ws;
      const task = respond(command, frameSeq);
      if (task.type === 'task_snapshot') return {
        ...task,
        status: 'halted',
        agents: [{
          id: 'root', task_id: command.task_id, role: 'assistant', parent_id: null, title: 'Assistant',
          model_binding: null, instruction: '', status: 'failed', verification: null,
          result: reason + '\n' + diagnostic,
        }],
      };
    }
  } });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const banner = page.locator('.ws-pause-reason');
  await expect(banner.locator('summary')).toHaveText(reason);
  await expect(banner.locator('pre')).not.toBeVisible();
  await banner.locator('summary').focus();
  await page.keyboard.press('Enter');
  await expect(banner.locator('pre')).toBeVisible();
  await page.setViewportSize({ width: 375, height: 720 });
  await expect(banner).toBeVisible();
  await expect.poll(() => banner.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  await expect(page.getByRole('button', { name: 'Resume Task' })).toBeVisible();
  socket?.send(JSON.stringify({ seq: 1000, correlation: null, payload: {
    type: 'task_status_changed', task_id: 'layout-task-0', status: 'succeeded',
  } }));
  await expect(banner).toHaveCount(0);
});

test('paused work retains interrupted messages, lifetime metering and same-task continuation', async ({ page }) => {
  const sent: Command[] = [];
  let ws: WebSocketRoute | undefined;
  let seq = 100;
  const push = (payload: ServerEvent) => ws?.send(JSON.stringify({ seq: seq++, correlation: null, payload }));
  const partialTaskUsage = { metered_events: 2, input_tokens: 60, output_tokens: 10, cached_input_tokens: 40, input_tokens_without_cache_breakdown: 5 };
  const partialSubtreeUsage = { metered_events: 5, input_tokens: 100, output_tokens: 20, cached_input_tokens: 50, input_tokens_without_cache_breakdown: 10 };
  await openFixtureApp(page, { command(command, _attempt, socket, frameSeq) {
    if (command.type === 'list_tasks') {
      const base = respond(command, frameSeq);
      if (base.type === 'task_list') {
        return {
          type: 'task_list',
          tasks: [
            base.tasks[0],
            { id: 'layout-subtask-0', owner: { task_id: 'layout-task-0', agent_id: 'root' }, temporary: false, archived_at: null, unread: null, status: 'succeeded', title: null, goal_text: 'Owned subtask', workspace: '/workspace/layout', updated_at: '2026-12-03T00:00:00Z' },
          ],
        };
      }
    }
    if (command.type === 'subscribe_task') {
      ws = socket;
      return { type: 'task_snapshot', title: null, task_id: command.task_id,
        recent_events: [], models: [], agents: [], use_memory: true,
        decisions: [], can_resume: true, status: 'halted', goal_text: runningTask,
        messages: [{ id:'original',seq:1,task_id:command.task_id,timestamp:'2026-12-03T00:00:00Z',
          sender:{type:'user'},recipients:['root'],kind:'message',content:'Keep this request on resume.',
          reply_to:null,quote:null,private:false,deliveries:[{role:'root',status:'interrupted',error:'Interrupted'}] }],
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0,
          recorded_usage: partialTaskUsage, subtree_usage: partialSubtreeUsage } };
    }
    if (command.type === 'resume_task') {
      sent.push(command);
      return { type:'task_started',task_id:command.task_id };
    }
  } });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const interrupted = page.locator('.delivery-chip', { hasText: 'Interrupted' });
  await expect(interrupted).toBeVisible();
  await expect(interrupted).toHaveAttribute('title', /Interrupted, resumes on continue/);
  await page.getByRole('button', { name: 'Run Details' }).click();
  const tokenKpi = page.locator('.kpi-token');
  await expect(tokenKpi).toContainText('120 tok');
  await tokenKpi.click();
  const detail = page.locator('.kpi-detail');
  const chips = page.locator('.ws-metrics .metric-chip');
  await expect(detail).toContainText('10 tok');
  // Partial unknown (subtree vs current task)
  await expect(detail).toContainText('Subtree total');
  await expect(chips).toHaveText(['↓ In 100', '↑ Out 20', 'Cached 50', 'Uncached 40', 'Uncategorized 10']);
  await page.getByRole('button', { name: 'Task only' }).click();
  await expect(detail).toContainText('Task total');
  await expect(tokenKpi).toContainText('70 tok');
  await expect(chips).toHaveText(['↓ In 60', '↑ Out 10', 'Cached 40', 'Uncached 15', 'Uncategorized 5']);
  await page.getByRole('button', { name: 'Include subtasks' }).click();

  // All unknown: do not show unknown as uncached or 0% hit
  const allUnknown = { metered_events: 2, input_tokens: 100, output_tokens: 20, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 100 };
  push({ type: 'task_progress', task_id: 'layout-task-0', progress: {
    steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: allUnknown, subtree_usage: allUnknown,
  } });
  await expect(chips).toHaveText(['↓ In 100', '↑ Out 20', 'Uncategorized 100']);
  await expect(detail).not.toContainText('Cached');
  await expect(detail).not.toContainText('Uncached');
  await expect(detail).not.toContainText('0%');

  // Full cache hit: 0 uncached and no unknown chip
  const fullHit = { metered_events: 3, input_tokens: 100, output_tokens: 20, cached_input_tokens: 100, input_tokens_without_cache_breakdown: 0 };
  push({ type: 'task_progress', task_id: 'layout-task-0', progress: {
    steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: fullHit, subtree_usage: fullHit,
  } });
  await expect(chips).toHaveText(['↓ In 100', '↑ Out 20', 'Cached 100', 'Uncached 0']);
  await expect(detail).not.toContainText('Uncategorized');

  await page.getByRole('button', { name: 'Resume Task' }).click();
  await expect.poll(() => sent.map(({ type }) => type)).toEqual(['resume_task']);
  expect(sent[0]).toMatchObject({task_id:'layout-task-0'});
});

test('markdown pause reason extracts blocker headline and renders markdown instead of raw pre', async ({ page }) => {
  const legacyMarkdownResult = [
    '任务暂停：补充修正说明：上一条回复中我跳过了构建步骤。',
    '',
    '### 本次已补齐的交付步骤',
    '- **已完成 Release 构建**：产出新版 `Polaris.app`。',
    '',
    '### 当前唯一阻塞：平滑重启排空被单个无响应并发任务卡住',
    '- 请先等待该任务完成后再重试。',
  ].join('\n');

  await openFixtureApp(page, {
    command(command, _attempt, _ws, frameSeq) {
      if (command.type === 'subscribe_task') {
        const task = respond(command, frameSeq);
        if (task.type === 'task_snapshot') {
          return {
            ...task,
            status: 'halted',
            agents: [{
              id: 'root',
              task_id: command.task_id,
              role: 'assistant',
              parent_id: null,
              title: 'Assistant',
              model_binding: null,
              instruction: '',
              status: 'failed',
              verification: null,
              result: legacyMarkdownResult,
            }],
          };
        }
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const banner = page.locator('.ws-pause-reason');
  await expect(banner.locator('summary')).toHaveText('任务暂停：当前唯一阻塞：平滑重启排空被单个无响应并发任务卡住');
  await expect(banner.locator('pre')).toHaveCount(0);
  await banner.locator('summary').click();
  const md = banner.locator('.ws-pause-markdown');
  await expect(md).toBeVisible();
  await expect(md.locator('h3').first()).toHaveText('本次已补齐的交付步骤');
  await expect(md.locator('strong').first()).toHaveText('已完成 Release 构建');
});

test('auto-waiting integration banner uses calm styling and omits duplicate chat body', async ({ page }) => {
  const body = '### 阻塞详情\n请先完成外部认证后再继续。';
  await openFixtureApp(page, {
    command(command, _attempt, _ws, frameSeq) {
      if (command.type === 'subscribe_task') {
        const task = respond(command, frameSeq);
        if (task.type === 'task_snapshot') {
          return {
            ...task,
            status: 'halted',
            agents: [{
              id: 'root',
              task_id: command.task_id,
              role: 'assistant',
              parent_id: null,
              title: 'Assistant',
              model_binding: null,
              instruction: '',
              status: 'failed',
              verification: null,
              result: `等待自动合入：${body}`,
            }],
            messages: [{
              id: 'blocked-reply-1',
              seq: 99,
              task_id: command.task_id,
              timestamp: new Date().toISOString(),
              sender: { type: 'role', role: 'root' },
              recipients: [],
              kind: 'reply',
              content: body,
              tool: null,
              reply_to: null,
              quote: null,
              images: [],
              private: false,
              artifacts: [],
              review_status: null,
              deliveries: [],
            }],
          };
        }
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const banner = page.locator('.ws-pause-reason');
  await expect(banner).toHaveClass(/is-auto-waiting/);
  await expect(banner).toHaveText('等待自动合入：请先完成外部认证后再继续。');
  await expect(banner.locator('details')).toHaveCount(0);
});
