import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const task = 'layout-task-0';
const assistant: AgentNode = {
  id: 'assistant', task_id: task, parent_id: null, role: 'assistant', model_binding: null,
  title: 'Test Assistant', instruction: '', verification: null, status: 'running', result: '',
};
const worker: AgentNode = {
  ...assistant, id: 'worker', parent_id: assistant.id, role: 'executor', title: 'Test Executor',
};
const usage = {
  metered_events: 0, input_tokens: 0, output_tokens: 0,
  cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0,
};
const snapshot: Extract<ServerEvent, { type: 'task_snapshot' }> = {
  type: 'task_snapshot', title: null, task_id: task, recent_events: [], models: [],
  agents: [assistant, worker], messages: [], use_memory: true, initial_images: [],
  decisions: [], can_resume: false, status: 'running', goal_text: runningTask,
  progress: {
    steps: 0, tokens_used: 0, wall_clock_secs: 0, pct_used: 0,
    recorded_usage: usage, subtree_usage: usage,
  },
};

async function openTask(page: Page) {
  let socket: WebSocketRoute;
  let seq = 100;
  const send = (payload: ServerEvent) => socket.send(JSON.stringify({ seq: seq++, correlation: null, payload }));
  await openFixtureApp(page, {
    command(command, _, route) {
      if (command.type === 'subscribe_task') {
        socket = route;
        return { ...snapshot, task_id: command.task_id };
      }
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator('#chat-message-goal')).toBeVisible();
  return {
    send,
    disconnect: () => socket.close({ code: 1012 }),
    preview: (agent_id: string, status: string, text = '', task_id = task, detail?: string) =>
      send({ type: 'task_generation', task_id, agent_id, status, text, ...(detail !== undefined ? { detail } : {}) }),
  };
}

test('replaces the preview in its own conversation and keeps it out of group chat', async ({ page }) => {
  const { preview } = await openTask(page);
  const stream = page.locator('.chat-stream');
  preview(assistant.id, 'Thinking');
  await expect(stream.locator('.generation-status')).toHaveText('Thinking');
  preview(assistant.id, 'Generating reply', 'First draft');
  await expect(stream).toContainText('First draft');
  preview(assistant.id, 'Generating reply', 'New draft <img src="preview">');
  preview(assistant.id, 'Generating reply', 'Other task', 'layout-task-1');
  preview(worker.id, 'Preparing tool', 'Worker draft');
  await expect(stream.locator('.generation .markdown')).toHaveText('New draft');
  await expect(stream.locator('img')).toHaveCount(0);
  await page.getByRole('button', { name: 'Members', exact: true }).click();
  const member = page.getByRole('button', { name: /^Test Executor/ });
  await expect(member).toContainText('Preparing tool');
  await expect(page.getByText('Worker draft')).toHaveCount(0);
  await member.click();
  await expect(stream.locator('.generation .markdown')).toHaveText('Worker draft');
  await page.getByRole('tab', { name: /Group/ }).click();
  await expect(stream.locator('.generation')).toHaveCount(0);
  await page.getByRole('tab', { name: 'Assistant' }).click();
  await expect(stream).toContainText('New draft');
  preview(assistant.id, 'Retrying after timeout');
  await expect(stream.locator('.generation-status')).toHaveText('Retrying after timeout');
  await expect(stream).not.toContainText('New draft');
  preview(assistant.id, '');
  await expect(stream.locator('.generation')).toHaveCount(0);
  await expect(member).toContainText('Preparing tool');
});

test('renders streaming conversation text as markdown incrementally', async ({ page }) => {
  const { preview } = await openTask(page);
  const stream = page.locator('.chat-stream');
  const markdown = stream.locator('.generation .markdown');

  preview(
    assistant.id,
    'Generating reply',
    '## Progress\n\nFixed **streaming rendering** and `Markdown`:\n\n- List item one\n\n```ts\nconst ok = true;',
  );

  await expect(markdown.locator('h2')).toHaveText('Progress');
  await expect(markdown.locator('strong')).toHaveText('streaming rendering');
  await expect(markdown.locator('p code')).toHaveText('Markdown');
  await expect(markdown.locator('li')).toHaveText('List item one');
  await expect(markdown.locator('pre code')).toContainText('const ok = true;');
});

test('keeps an outputted reply visible during QA and upgrades it in place on delivery', async ({ page }) => {
  const { preview, send } = await openTask(page);
  const stream = page.locator('.chat-stream');
  const content = '## Conclusion\n\nCompleted **fix**.';

  preview(assistant.id, 'Generating reply', content);
  await expect(stream.locator('.generation .markdown strong')).toHaveText('fix');

  const replyMessage = {
    id: 'reply-during-qa',
    seq: 1,
    task_id: task,
    timestamp: '2026-12-14T01:46:33Z',
    sender: { type: 'role' as const, role: assistant.id },
    recipients: [],
    kind: 'reply' as const,
    content,
    tool: null,
    reply_to: null,
    quote: null,
    images: [],
    private: false,
    artifacts: [],
    deliveries: [],
  };

  send({ type: 'task_chat', task_id: task, messages: [replyMessage] });
  preview(assistant.id, 'Reviewing delivery', '');

  const row = stream.locator('#chat-message-reply-during-qa');
  await expect(row).toBeVisible();
  await expect(row.locator('.markdown strong')).toHaveText('fix');
  await expect(row.locator('.delivery-box')).toHaveCount(0);
  await expect(stream.locator('.generation .generation-status')).toHaveText('Reviewing delivery');

  send({
    type: 'task_chat',
    task_id: task,
    messages: [{ ...replyMessage, kind: 'delivery' as const }],
  });
  preview(assistant.id, '');
  send({ type: 'task_status_changed', task_id: task, status: 'succeeded' });

  await expect(stream.locator('#chat-message-reply-during-qa')).toHaveCount(1);
  await expect(row.locator('.delivery-box .markdown strong')).toHaveText('fix');
  await expect(stream.locator('.generation')).toHaveCount(0);
});

test('shows live tool details alongside streaming assistant text and clears cleanly', async ({ page }) => {
  const { preview } = await openTask(page);
  const stream = page.locator('.chat-stream');
  preview(
    assistant.id,
    'Preparing command · Verification',
    'I will run the checks first.',
    task,
    '$ npm run check\n\nsvelte-check running...',
  );
  await expect(stream.locator('.generation-status')).toHaveText('Preparing command · Verification');
  await expect(stream.locator('.generation .markdown')).toHaveText('I will run the checks first.');
  await expect(stream.locator('.generation-detail')).toContainText('$ npm run check');
  await expect(stream.locator('.generation-detail')).toContainText('svelte-check running...');
  preview(assistant.id, '');
  await expect(stream.locator('.generation')).toHaveCount(0);
});

test('drops previews on resync, completion, task switch and connection loss', async ({ page }) => {
  const { preview, send, disconnect } = await openTask(page);
  const live = page.locator('.generation');
  const show = async (taskId = task) => {
    preview(assistant.id, 'Generating reply', 'Working', taskId);
    await expect(live).toContainText('Working');
  };
  await show();
  send(snapshot);
  await expect(live).toHaveCount(0);
  await show();
  send({ type: 'task_status_changed', task_id: task, status: 'succeeded' });
  await expect(live).toHaveCount(0);
  send({ type: 'task_status_changed', task_id: task, status: 'running' });
  await show();
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Previous layout task 1' }).click();
  await expect(live).toHaveCount(0);
  await show('layout-task-1');
  await disconnect();
  await expect(live).toHaveCount(0);
});

test('task assignments show role effort separately from member overrides', async ({ page }) => {
  const { send } = await openTask(page);
  send({
    ...snapshot,
    models: [
      { role: 'assistant', connection_id: 'layout-provider', model: 'suite', reasoning_effort: 'high' },
      { role: 'executor', connection_id: 'layout-provider', model: 'suite', reasoning_effort: 'careful' },
      { role: 'reflection', connection_id: 'layout-provider', model: 'unresolved' },
    ],
    agents: [assistant, {
      ...worker,
      model_binding: { profile_id: 'removed-connection', model_override: 'worker-model', reasoning_effort: 'light' },
    }],
  });
  await page.getByRole('button', { name: 'Run Details' }).click();
  await page.getByText('Task model assignments').click();
  const roles = page.locator('details').filter({ hasText: 'Task model assignments' });
  await expect(roles.locator('dt')).toHaveText(['Assistant', 'Executor (default)', 'Reflection', worker.title]);
  await expect(roles.locator('dd')).toHaveText([
    'suite · High · Layout test provider',
    'suite · careful · Layout test provider',
    'unresolved · Layout test provider',
    'worker-model · light · removed-connection',
  ]);
});

test('a task pin only shows reflection while task memory is enabled', async ({ page }) => {
  const { send } = await openTask(page);
  const models = ['assistant', 'reflection'].map((role) => ({
    role, connection_id: 'layout-provider', model: 'suite', reasoning_effort: 'high',
  }));
  send({ ...snapshot, models, use_memory: false });
  await page.getByRole('button', { name: 'Run Details' }).click();
  await page.getByText('Task model assignments').click();
  const roles = page.locator('details').filter({ hasText: 'Task model assignments' });
  await expect(roles.locator('dt')).toHaveText(['Assistant']);
  send({ ...snapshot, models, use_memory: true });
  await expect(roles.locator('dt')).toHaveText(['Assistant', 'Reflection']);
});

test('task assignments stay readable above a long activity feed', async ({ page }) => {
  const { send } = await openTask(page);
  send({
    ...snapshot,
    models: ['assistant', 'tech_director', 'executor', 'quality_gate', 'reflection'].map((role) => ({
      role, connection_id: 'layout-provider', model: 'gemini-4-neon', reasoning_effort: 'xhigh',
    })),
    recent_events: Array.from({ length: 30 }, (_, seq) => ({
      seq, task_id: task, agent_id: assistant.id, timestamp: '2026-12-13T04:42:00Z',
      executor_intent: null,
      kind: { type: 'self_report' as const, step: seq, current_action: 'Checking UI',
        completed: [], blocked: null, self_assessment: null },
    })),
  });
  await page.getByRole('button', { name: 'Run Details' }).click();
  await expect(page.locator('.event-row')).toHaveCount(30);
  const header = page.getByText('Task model assignments');
  await expect(header).toBeInViewport({ ratio: 0.95, timeout: 2000 });
  await header.click();
  const roles = page.locator('details').filter({ has: header });
  await expect(roles.locator('dd')).toHaveCount(5);
  const last = roles.locator('dd').last();
  await last.scrollIntoViewIfNeeded();
  await expect(last).toBeInViewport({ ratio: 0.95 });
});

test('tools can precede turn usage without showing zero consumption', async ({ page }) => {
  const { send } = await openTask(page);
  const progress = { ...snapshot.progress, steps: 43 };
  send({ type: 'task_progress', task_id: task, progress });
  await page.getByRole('button', { name: 'Run Details' }).click();
  const metrics = page.locator('.kpi-value');
  await expect(metrics).toContainText(['43 steps', '0s', 'Pending']);
  await expect(page.getByLabel('Cumulative model usage')).toHaveCount(0);
  send({ type: 'task_status_changed', task_id: task, status: 'aborted' });
  await expect(metrics).toContainText(['43 steps', '0s', 'Unrecorded']);
  const recorded = { ...usage, metered_events: 1, input_tokens: 84, output_tokens: 16 };
  send({ type: 'task_progress', task_id: task, progress: {
    ...progress, tokens_used: 100, recorded_usage: recorded, subtree_usage: recorded,
  } });
  await expect(metrics).toContainText(['43 steps', '0s', '100 tok']);
  await page.locator('.kpi-token').click();
  await expect(page.locator('.kpi-detail')).toContainText('100 tok');
  await expect(page.getByLabel('Cumulative model usage')).toContainText('In 84');
});
