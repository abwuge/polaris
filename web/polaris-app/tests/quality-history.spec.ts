import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ChatMessage, Command, Event, EventKind, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const gate: AgentNode = {
  id: 'qa', task_id: taskId, parent_id: null, role: 'quality_gate', model_binding: null,
  title: '独立质检', instruction: '核对实际交付', verification: null, status: 'succeeded', result: '',
};
const usage = { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 };

function event(seq: number, kind: EventKind, agent_id = gate.id): Event {
  return { seq, task_id: taskId, agent_id, timestamp: `2026-05-11T08:00:0${seq}Z`, kind, executor_intent: null };
}

function activity(seq: number, summary: string, status: 'running' | 'completed' = 'completed') {
  return event(seq, { type: 'role_activity', role: 'quality_gate', status, model: 'audit-model', summary,
    input_tokens: 1, output_tokens: 1, cached_input_tokens: null });
}

function review(seq: number, passed: boolean, subject = 'worker') {
  return event(seq, { type: 'quality_review', subject, passed, reason: passed ? '已补齐校验' : '缺少空值校验，请补测',
    criteria: ['拒绝空值'], checks: [`npm test (exit ${passed ? 0 : 1})`], evidence: ['表单回执'] });
}

async function openGate(page: Page, events: Event[], status: AgentNode['status'] = 'succeeded') {
  const sent: Command[] = [];
  let ws: WebSocketRoute;
  const message = (id: string, seq: number, content: string): ChatMessage => ({
    id, seq, content, timestamp: '2026-05-11T10:00:00Z', task_id: taskId, sender: { type: 'user' },
    recipients: [gate.id], kind: 'message', private: true, reply_to: null, quote: null, deliveries: [],
  });
  const messages = Array.from({ length: 28 }, (_, i) => message(`old-${i}`, i + 1, `历史追问 ${i}`));
  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      if (command.type === 'subscribe_task') {
        ws = socket;
        return {
          type: 'task_snapshot', title: null, task_id: taskId, recent_events: events, models: [], messages,
          agents: [
            { ...gate, id: 'root', role: 'assistant', title: '任务助理' },
            { ...gate, id: 'worker', parent_id: 'root', role: 'executor', title: '表单执行者' },
            { ...gate, status },
          ],
          use_memory: true, initial_images: [], can_resume: false, decisions: [], status: 'running', goal_text: runningTask,
          progress: { steps: 3, tokens_used: 420, wall_clock_secs: 38, pct_used: 0, recorded_usage: usage, subtree_usage: usage },
        };
      }
      if (command.type === 'send_message') {
        sent.push(command);
        messages.push(message(command.message_id, messages.length + 1, command.content));
        return { type: 'ok', correlation: seq };
      }
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: taskId, messages };
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const report = page.getByRole('region', { name: '质检报告' });
  await expect(report).toHaveCount(0);
  await page.getByRole('button', { name: '成员', exact: true }).click();
  await page.getByRole('button', { name: /^独立质检/ }).click();
  await expect(report.getByRole('heading', { name: '质检报告' })).toBeInViewport();
  await expect(page.getByText('历史追问 27', { exact: true })).not.toBeInViewport();
  return { report, sent, push(record: Event) {
    const payload: ServerEvent = { type: 'task_event', task_id: taskId, event: record };
    ws.send(JSON.stringify({ seq: 200 + record.seq, correlation: null, payload }));
  } };
}

test('completed activity is only a historical summary, not a verdict', async ({ page }) => {
  const { report } = await openGate(page, [activity(1, '旧版检查结束'), activity(2, '摘要声称通过')]);
  const dmDot = page.locator('.dm-strip .status-dot');
  await expect(dmDot).toHaveAttribute('data-status', 'succeeded');
  await expect(dmDot).toHaveAttribute('aria-label', '已完成');
  await expect(page.locator('.dm-strip')).not.toContainText('执行状态：');
  await expect(report).toContainText('尚无明确判定');
  await expect(report.getByText('旧版检查结束')).toBeVisible();
  await expect(report.getByText('摘要声称通过')).toBeVisible();
  await expect(report.locator('strong')).toHaveCount(0);
});

test('missing records stay unknown even when a different reviewer passed', async ({ page }) => {
  const { report } = await openGate(page, [{ ...review(1, true), agent_id: 'other' }]);
  await expect(report).toContainText('质检记录缺失');
  await expect(report).not.toContainText('通过');
});

test('opens latest review above long chat, retains old rounds and private follow-ups across channels', async ({ page }) => {
  const { report, sent } = await openGate(page, [activity(1, '早期过程摘要'), review(2, false), review(3, true, 'root')]);
  const latest = report.locator('details').first();
  await expect(latest.locator('summary')).toContainText(/第 2 轮.*通过.*任务助理/);
  await expect(latest.locator('summary')).not.toContainText('（root）');
  await expect(latest.locator('summary .review-subject')).toHaveAttribute('title', 'root');
  await expect(latest.locator('time')).toHaveAttribute('datetime', '2026-05-11T08:00:03Z');
  await expect(latest.getByText('已补齐校验')).toBeInViewport();
  for (const text of ['拒绝空值', 'npm test (exit 0)', '表单回执']) await expect(latest.getByText(text)).toBeVisible();
  const issue = report.getByText('缺少空值校验，请补测');
  await expect(issue).toBeHidden();
  await report.locator('summary').filter({ hasText: /驳回.*表单执行者/ }).click();
  await expect(issue).toBeVisible();
  await report.locator('summary').filter({ hasText: '质检过程' }).click();
  await expect(report.getByText('早期过程摘要')).toBeVisible();
  const input = page.getByRole('textbox', { name: '聊天消息' });
  await input.fill('能说明依据吗？');
  await input.press('Enter');
  await expect(page.getByText('能说明依据吗？', { exact: true })).toBeInViewport();
  expect(sent[0]).toMatchObject({ private: true, recipients: ['qa'], broadcast: false });
  await page.getByRole('tab', { name: /群聊/ }).click();
  await expect(report).toHaveCount(0);
  await expect(page.getByText('能说明依据吗？')).toHaveCount(0);
  await page.getByRole('button', { name: /^表单执行者/ }).click();
  await expect(report).toHaveCount(0);
  await page.getByRole('button', { name: /^独立质检/ }).click();
  await expect(latest.getByText('已补齐校验')).toBeInViewport();
});

test('live rejection waits for re-review, then a new call and verdict update the report', async ({ page }) => {
  const { report, push } = await openGate(page, [activity(1, '核对交付', 'running')], 'running');
  await expect(report).toContainText('正在质检');
  push(activity(2, '缺少空值校验，请补测'));
  push(review(3, false));
  await expect(report).toContainText('等待复审');
  await expect(report.locator('strong')).toHaveText('驳回');
  push(activity(4, '核对补充材料', 'running'));
  await expect(report).toContainText('正在质检');
  push(activity(5, '已补齐校验'));
  push(review(6, true));
  await expect(report.locator('strong')).toHaveText(['通过', '驳回']);
  await expect(report.locator('details[open]')).toHaveCount(1);
  await expect(report.locator('details[open]')).toContainText('已补齐校验');
  await expect(report).not.toContainText(/正在质检|等待复审/);
});
