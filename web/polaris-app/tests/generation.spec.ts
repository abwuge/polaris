import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const task = 'layout-task-0';
const assistant: AgentNode = {
  id: 'assistant', task_id: task, parent_id: null, role: 'assistant', model_binding: null,
  title: '测试助理', instruction: '', verification: null, status: 'running', result: '',
};
const worker: AgentNode = {
  ...assistant, id: 'worker', parent_id: assistant.id, role: 'executor', title: '测试执行者',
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
  preview(assistant.id, '正在思考');
  await expect(stream.getByRole('status')).toHaveText('正在思考');
  preview(assistant.id, '正在生成回复', '初稿');
  await expect(stream).toContainText('初稿');
  preview(assistant.id, '正在生成回复', '新稿 <img src="preview">');
  preview(assistant.id, '正在生成回复', '其他任务', 'layout-task-1');
  preview(worker.id, '正在准备工具', '执行者草稿');
  await expect(stream.locator('.generation .markdown')).toHaveText('新稿');
  await expect(stream.locator('img')).toHaveCount(0);
  await page.getByRole('button', { name: '成员', exact: true }).click();
  const member = page.getByRole('button', { name: /^测试执行者/ });
  await expect(member).toContainText('正在准备工具');
  await expect(page.getByText('执行者草稿')).toHaveCount(0);
  await member.click();
  await expect(stream.locator('.generation .markdown')).toHaveText('执行者草稿');
  await page.getByRole('tab', { name: /群聊/ }).click();
  await expect(stream.locator('.generation')).toHaveCount(0);
  await page.getByRole('tab', { name: '助理' }).click();
  await expect(stream).toContainText('新稿');
  preview(assistant.id, '超时重试');
  await expect(stream.getByRole('status')).toHaveText('超时重试');
  await expect(stream).not.toContainText('新稿');
  preview(assistant.id, '');
  await expect(stream.locator('.generation')).toHaveCount(0);
  await expect(member).toContainText('正在准备工具');
});

test('renders streaming conversation text as markdown incrementally', async ({ page }) => {
  const { preview } = await openTask(page);
  const stream = page.locator('.chat-stream');
  const markdown = stream.locator('.generation .markdown');

  preview(
    assistant.id,
    '正在生成回复',
    '## 进展\n\n已修复 **流式渲染** 与 `Markdown`：\n\n- 列表项一\n\n```ts\nconst ok = true;',
  );

  await expect(markdown.locator('h2')).toHaveText('进展');
  await expect(markdown.locator('strong')).toHaveText('流式渲染');
  await expect(markdown.locator('p code')).toHaveText('Markdown');
  await expect(markdown.locator('li')).toHaveText('列表项一');
  await expect(markdown.locator('pre code')).toContainText('const ok = true;');
});

test('keeps an outputted reply visible during QA and upgrades it in place on delivery', async ({ page }) => {
  const { preview, send } = await openTask(page);
  const stream = page.locator('.chat-stream');
  const content = '## 结论\n\n已完成 **修复**。';

  preview(assistant.id, '正在生成回复', content);
  await expect(stream.locator('.generation .markdown strong')).toHaveText('修复');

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
  preview(assistant.id, '正在独立质检交付内容', '');

  const row = stream.locator('#chat-message-reply-during-qa');
  await expect(row).toBeVisible();
  await expect(row.locator('.markdown strong')).toHaveText('修复');
  await expect(row.locator('.delivery-box')).toHaveCount(0);
  await expect(stream.locator('.generation').getByRole('status')).toHaveText('正在独立质检交付内容');

  send({
    type: 'task_chat',
    task_id: task,
    messages: [{ ...replyMessage, kind: 'delivery' as const }],
  });
  preview(assistant.id, '');
  send({ type: 'task_status_changed', task_id: task, status: 'succeeded' });

  await expect(stream.locator('#chat-message-reply-during-qa')).toHaveCount(1);
  await expect(row.locator('.delivery-box .markdown strong')).toHaveText('修复');
  await expect(stream.locator('.generation')).toHaveCount(0);
});

test('shows live tool details alongside streaming assistant text and clears cleanly', async ({ page }) => {
  const { preview } = await openTask(page);
  const stream = page.locator('.chat-stream');
  preview(
    assistant.id,
    '正在准备运行命令 · 验证测试',
    '我会先运行测试确认结果。',
    task,
    '$ npm run check\n\nsvelte-check running...',
  );
  await expect(stream.getByRole('status')).toHaveText('正在准备运行命令 · 验证测试');
  await expect(stream.locator('.generation .markdown')).toHaveText('我会先运行测试确认结果。');
  await expect(stream.locator('.generation-detail')).toContainText('$ npm run check');
  await expect(stream.locator('.generation-detail')).toContainText('svelte-check running...');
  preview(assistant.id, '');
  await expect(stream.locator('.generation')).toHaveCount(0);
});

test('drops previews on resync, completion, task switch and connection loss', async ({ page }) => {
  const { preview, send, disconnect } = await openTask(page);
  const live = page.locator('.generation');
  const show = async (taskId = task) => {
    preview(assistant.id, '正在生成回复', '处理中', taskId);
    await expect(live).toContainText('处理中');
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
  await page.getByRole('button', { name: '运行详情' }).click();
  await page.getByText('任务模型分配').click();
  const roles = page.locator('details').filter({ hasText: '任务模型分配' });
  await expect(roles.locator('dt')).toHaveText(['助理', '执行者（默认）', '记忆反思', worker.title]);
  await expect(roles.locator('dd')).toHaveText([
    'suite · 高 · Layout test provider',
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
  await page.getByRole('button', { name: '运行详情' }).click();
  await page.getByText('任务模型分配').click();
  const roles = page.locator('details').filter({ hasText: '任务模型分配' });
  await expect(roles.locator('dt')).toHaveText(['助理']);
  send({ ...snapshot, models, use_memory: true });
  await expect(roles.locator('dt')).toHaveText(['助理', '记忆反思']);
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
      kind: { type: 'self_report' as const, step: seq, current_action: '检查界面',
        completed: [], blocked: null, self_assessment: null },
    })),
  });
  await page.getByRole('button', { name: '运行详情' }).click();
  await expect(page.locator('.event-row')).toHaveCount(30);
  const header = page.getByText('任务模型分配');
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
  await page.getByRole('button', { name: '运行详情' }).click();
  const metrics = page.locator('.kpi-value');
  await expect(metrics).toContainText(['43 步', '0s', '待统计']);
  await expect(page.getByLabel('累计模型用量')).toHaveCount(0);
  send({ type: 'task_status_changed', task_id: task, status: 'aborted' });
  await expect(metrics).toContainText(['43 步', '0s', '未记录']);
  const recorded = { ...usage, metered_events: 1, input_tokens: 84, output_tokens: 16 };
  send({ type: 'task_progress', task_id: task, progress: {
    ...progress, tokens_used: 100, recorded_usage: recorded, subtree_usage: recorded,
  } });
  await expect(metrics).toContainText(['43 步', '0s', '100 tok']);
  await page.locator('.kpi-token').click();
  await expect(page.locator('.kpi-detail')).toContainText('100 tok');
  await expect(page.getByLabel('累计模型用量')).toContainText('输入 84');
});
