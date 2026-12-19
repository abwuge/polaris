import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ChatMessage, Command, Event, EventKind, ServerEvent } from '../src/lib/protocol/generated';
import { appendTaskEvent, recentEvents } from '../src/lib/task-events';
import { fixtureSettings, openFixtureApp, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const gate: AgentNode = {
  id: 'qa', task_id: taskId, parent_id: null, role: 'quality_gate', model_binding: null,
  title: 'Independent QA', instruction: 'Verify actual delivery', verification: null, status: 'succeeded', result: '',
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
  return event(seq, { type: 'quality_review', subject, passed, reason: passed ? 'Validation added' : 'Missing empty check, add tests',
    criteria: ['Reject empty input'], checks: [`npm test (exit ${passed ? 0 : 1})`], evidence: ['Form receipt'] });
}

async function openGate(page: Page, events: Event[], status: AgentNode['status'] = 'succeeded', limit?: number) {
  const sent: Command[] = [];
  let ws: WebSocketRoute;
  const message = (id: string, seq: number, content: string): ChatMessage => ({
    id, seq, content, timestamp: '2026-05-11T10:00:00Z', task_id: taskId, sender: { type: 'user' },
    recipients: [gate.id], kind: 'message', private: true, reply_to: null, quote: null, deliveries: [],
  });
  const messages = Array.from({ length: 28 }, (_, i) => message(`old-${i}`, i + 1, `Historical follow-up ${i}`));
  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      if (command.type === 'get_settings' && limit !== undefined) {
        const settings = fixtureSettings();
        settings.tuning.recent_events_limit = limit;
        return { type: 'settings', settings };
      }
      if (command.type === 'subscribe_task') {
        ws = socket;
        return {
          type: 'task_snapshot', title: null, task_id: taskId, recent_events: events, models: [], messages,
          agents: [
            { ...gate, id: 'root', role: 'assistant', title: 'Task Assistant' },
            { ...gate, id: 'worker', parent_id: 'root', role: 'executor', title: 'Form Executor' },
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
  const report = page.getByRole('region', { name: 'QA Report' });
  await expect(report).toHaveCount(0);
  await page.getByRole('button', { name: 'Members', exact: true }).click();
  await page.getByRole('button', { name: /^Independent QA/ }).click();
  await expect(report.getByRole('heading', { name: 'QA Report' })).toBeInViewport();
  await expect(page.getByText('Historical follow-up 27', { exact: true })).not.toBeInViewport();
  return { report, sent, push(record: Event) {
    const payload: ServerEvent = { type: 'task_event', task_id: taskId, event: record };
    ws.send(JSON.stringify({ seq: 200 + record.seq, correlation: null, payload }));
  } };
}

test('completed activity is only a historical summary, not a verdict', async ({ page }) => {
  const { report } = await openGate(page, [activity(1, 'Legacy check finished'), activity(2, 'Summary claims passed')]);
  const dmDot = page.locator('.dm-strip .status-dot');
  await expect(dmDot).toHaveAttribute('data-status', 'succeeded');
  await expect(dmDot).toHaveAttribute('aria-label', 'Completed');
  await expect(page.locator('.dm-strip')).not.toContainText('Status:');
  await expect(report).toContainText('no explicit verdict');
  await expect(report.getByText('Legacy check finished')).toBeVisible();
  await expect(report.getByText('Summary claims passed')).toBeVisible();
  await expect(report.locator('strong')).toHaveCount(0);
});

test('missing records stay unknown even when a different reviewer passed', async ({ page }) => {
  const { report } = await openGate(page, [{ ...review(1, true), agent_id: 'other' }]);
  await expect(report).toContainText('QA records missing');
  await expect(report).not.toContainText('Passed');
});

test('opens latest review above long chat, retains old rounds and private follow-ups across channels', async ({ page }) => {
  const { report, sent } = await openGate(page, [activity(1, 'Early process summary'), review(2, false), review(3, true, 'root')]);
  const latest = report.locator('> details').first();
  await expect(latest.locator('> summary')).toContainText(/Round 2.*Passed.*Task Assistant/);
  await expect(latest.locator('> summary')).not.toContainText('(root)');
  await expect(latest.locator('> summary .review-subject')).toHaveAttribute('title', 'root');
  await expect(latest.locator('> summary time')).toHaveAttribute('datetime', '2026-05-11T08:00:03Z');
  await expect(latest.getByText('Validation added')).toBeInViewport();
  for (const text of ['Reject empty input', 'npm test (exit 0)']) await expect(latest.getByText(text)).toBeVisible();
  await expect(latest.locator('.chip.pass')).toContainText('npm test (exit 0)');
  await expect(latest.getByText('Form receipt')).toBeHidden();
  await latest.locator('details.evidence-fold > summary').click();
  await expect(latest.getByText('Form receipt')).toBeVisible();
  const issue = report.getByText('Missing empty check, add tests');
  await expect(issue).toBeHidden();
  await report.locator('summary').filter({ hasText: /Rejected.*Form Executor/ }).click();
  await expect(issue).toBeVisible();
  await report.locator('summary').filter({ hasText: 'Review Activity' }).click();
  await expect(report.getByText('Early process summary')).toBeVisible();
  const input = page.getByRole('textbox', { name: 'Chat message' });
  await input.fill('Can you explain why?');
  await input.press('Enter');
  await expect(page.getByText('Can you explain why?', { exact: true })).toBeInViewport();
  expect(sent[0]).toMatchObject({ private: true, recipients: ['qa'], broadcast: false });
  await page.getByRole('tab', { name: /Group/ }).click();
  await expect(report).toHaveCount(0);
  await expect(page.getByText('Can you explain why?')).toHaveCount(0);
  await page.getByRole('button', { name: /^Form Executor/ }).click();
  await expect(report).toHaveCount(0);
  await page.getByRole('button', { name: /^Independent QA/ }).click();
  await expect(latest.getByText('Validation added')).toBeInViewport();
});

test('live rejection waits for re-review, then a new call and verdict update the report', async ({ page }) => {
  const { report, push } = await openGate(page, [activity(1, 'Checking delivery', 'running')], 'running');
  await expect(report).toContainText('Reviewing');
  push(activity(2, 'Missing empty check, add tests'));
  push(review(3, false));
  await expect(report).toContainText('Waiting for re-review');
  await expect(report.locator('strong')).toHaveText('Rejected');
  push(activity(4, 'Checking revised materials', 'running'));
  await expect(report).toContainText('Reviewing');
  push(activity(5, 'Validation added'));
  push(review(6, true));
  await expect(report.locator('strong')).toHaveText(['Passed', 'Rejected']);
  await expect(report.locator('details[open]')).toHaveCount(1);
  await expect(report.locator('details[open]')).toContainText('Validation added');
  await expect(report).not.toContainText(/Reviewing|Waiting for re-review/);
});

test('a rolling event window preserves review evidence across reordering and duplicates', () => {
  const title = (seq: number) => event(seq, { type: 'task_title_changed', title: String(seq) });
  const before = [title(1), review(2, false), activity(3, 'Details'), title(4), title(5)];
  let events = recentEvents(before, 2);
  expect(events.map(e => e.seq)).toEqual([2, 3, 4, 5]);
  events = appendTaskEvent(events, title(7), 2);
  events = appendTaskEvent(events, title(6), 2);
  events = appendTaskEvent(events, review(1, true), 2);
  expect(appendTaskEvent(events, review(2, false), 2)).toBe(events);
  expect(events.map(e => e.seq)).toEqual([1, 2, 3, 6, 7]);
  expect(before.map(e => e.seq)).toEqual([1, 2, 3, 4, 5]);
  const larger = Array.from({ length: 520 }, (_, index) => title(index));
  expect(appendTaskEvent(larger, title(520), 520).at(0)?.seq).toBe(1);
});

test('a live review remains visible beyond a one-event history limit', async ({ page }) => {
  const { report, push } = await openGate(page, [review(1, false)], 'running', 1);
  push(event(2, { type: 'task_title_changed', title: 'Renamed task' }));
  push(activity(3, 'Review after rename'));
  push(review(4, true));
  await expect(report.locator('strong')).toHaveText(['Passed', 'Rejected']);
  await report.locator('summary').filter({ hasText: 'Review Activity' }).click();
  await expect(report.getByText('Review after rename')).toBeVisible();
});

test('renders pass/fail check badges, folds technical evidence, and collapses legacy event IDs', async ({ page }) => {
  const noisyReview = event(1, {
    type: 'quality_review',
    subject: 'worker',
    passed: true,
    reason: 'Verified both changed files and unit tests.',
    criteria: ['No regressions'],
    checks: ['cargo test qa（退出码：0）', 'npm run lint (exit 1)'],
    evidence: [
      'modified: crates/polaris-runtime/src/qa.rs',
      'modified: prompts/qa.md',
      '执行轨迹：共 18 条记录（2 次文件改动 · 1 次命令执行）',
      '事件 #11',
      '事件 #12',
      '事件 #13',
    ],
  });
  const { report } = await openGate(page, [noisyReview]);
  const card = report.locator('> details').first();
  await expect(card.locator('.chip.pass')).toContainText('cargo test qa（退出码：0）');
  await expect(card.locator('.chip.fail')).toContainText('npm run lint (exit 1)');
  await expect(card.locator('.chip.meta')).toContainText('2 file(s) changed');
  // Technical evidence stays folded by default and never floods the card with raw event IDs.
  await expect(card.getByText('modified: crates/polaris-runtime/src/qa.rs')).toBeHidden();
  await expect(card.getByText('事件 #11')).toHaveCount(0);
  await card.locator('details.evidence-fold > summary').click();
  await expect(card.getByText('modified: crates/polaris-runtime/src/qa.rs')).toBeVisible();
  await expect(card.getByText('执行轨迹：共 18 条记录（2 次文件改动 · 1 次命令执行）')).toBeVisible();
  await expect(card.getByText('Historical event references: 3 items (collapsed)')).toBeVisible();
  await expect(card.getByText('事件 #11')).toHaveCount(0);
});
