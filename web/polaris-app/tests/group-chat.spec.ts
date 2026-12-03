import { expect, test } from '@playwright/test';
import type { AgentNode, ChatMessage, Command } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const assistant = 'assistant';
const worker = 'worker';
const agents: AgentNode[] = [
  { id: assistant, task_id: taskId, parent_id: null, role: 'assistant', model_binding: null,
    title: '测试助理', instruction: '', verification: null, status: 'waiting', result: '' },
  { id: worker, task_id: taskId, parent_id: assistant, role: 'executor', model_binding: null,
    title: '测试执行者', instruction: '', verification: null, status: 'running', result: '' },
];

const publicPrompt = 'How is delegation going?';
const privatePrompt = 'Private note for the same assistant';
const delegatedReply = 'The worker is still running.';
const privateReply = 'Reply to the private note';
const report = 'Internal progress report';
const tool = 'Internal tool output';

test('group shows replies to group messages while the assistant delegates', async ({ page }) => {
  const sent: Extract<Command, { type: 'send_message' }>[] = [];
  const messages: ChatMessage[] = [];
  const add = (message: Omit<ChatMessage, 'seq' | 'task_id' | 'timestamp' | 'deliveries' | 'quote'> & { quote?: ChatMessage['quote'] }) => {
    messages.push({ quote: null, ...message, seq: messages.length + 1, task_id: taskId,
      timestamp: '2026-12-03T00:00:00Z', deliveries: [] });
  };
  add({ id: 'report', sender: { type: 'role', role: assistant }, recipients: [],
    kind: 'reply', content: report, reply_to: null, private: false });
  add({ id: 'tool', sender: { type: 'role', role: assistant }, recipients: [],
    kind: 'tool', content: tool, reply_to: null, private: false });

  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_task_snapshot') {
      return { type: 'task_snapshot', title: null, task_id: command.task_id, recent_events: [], models: [],
        agents, messages, use_memory: true, decisions: [], status: 'running', goal_text: runningTask,
        progress: { steps: 3, tokens_used: 420, wall_clock_secs: 38, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } } };
    }
    if (command.type === 'get_task_chat') {
      return { type: 'task_chat', task_id: command.task_id, messages };
    }
    if (command.type === 'send_message') {
      sent.push(command);
      add({ id: command.message_id, sender: { type: 'user' }, recipients: command.recipients,
        kind: 'message', content: command.content, reply_to: null, private: command.private ?? false,
        quote: command.quote ?? null });
      add({ id: `reply-${command.message_id}`, sender: { type: 'role', role: assistant }, recipients: [],
        kind: 'reply', content: command.content === publicPrompt ? delegatedReply : privateReply,
        reply_to: command.message_id, private: false });
      return { type: 'ok', correlation: 0 };
    }
  } });

  await page.getByRole('listitem').filter({ hasText: runningTask }).locator('.task-item').click();
  const group = page.locator('[aria-label="全体成员群聊"]');
  await expect(group).toBeVisible();
  const send = async (content: string) => {
    await page.getByRole('textbox', { name: '聊天消息' }).fill(content);
    await page.getByRole('button', { name: '发送', exact: true }).click();
  };
  const draftQuote = page.locator('[aria-label="待发送的引用"]');
  const goalRow = group.locator('article.msg').filter({ hasText: runningTask });
  await goalRow.getByRole('button', { name: '回复', exact: true }).click();
  await expect(draftQuote.locator('blockquote')).toHaveText(runningTask);
  await draftQuote.getByRole('button', { name: '移除引用' }).click();
  await expect(draftQuote).toHaveCount(0);
  await goalRow.getByRole('button', { name: '回复', exact: true }).click();
  await send(publicPrompt);
  expect(sent[0].quote).toEqual({ source: { type: 'goal' }, text: runningTask });
  await expect(group.locator('article.msg').filter({ hasText: publicPrompt }).locator('blockquote'))
    .toHaveText(runningTask);
  await expect(group.getByText(publicPrompt, { exact: true })).toBeVisible();
  await expect(group.getByText(delegatedReply, { exact: true })).toBeVisible();

  await page.getByRole('button', { name: '成员', exact: true }).click();
  await page.getByRole('button', { name: /测试助理/ }).first().click();
  const toolRow = page.locator('article.is-tool');
  await toolRow.locator('summary').click();
  await toolRow.locator('pre').evaluate((element) => {
    const text = element.firstChild!;
    const range = document.createRange();
    range.setStart(text, 9);
    range.setEnd(text, 13);
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(range);
  });
  await toolRow.getByRole('button', { name: '回复', exact: true }).click();
  await expect(draftQuote.locator('blockquote')).toHaveText('tool');
  await send(privatePrompt);
  expect(sent[1].quote).toEqual({ source: { type: 'message', message_id: 'tool' }, text: 'tool' });
  await expect(page.locator('article.msg').filter({ hasText: privatePrompt }).locator('blockquote'))
    .toHaveText('tool');
  await expect(page.getByText(privateReply, { exact: true })).toBeVisible();
  expect(sent.map(({ recipients, private: isPrivate }) => [recipients, isPrivate ?? false]))
    .toEqual([[[assistant], false], [[assistant], true]]);

  await page.getByRole('button', { name: '返回群聊' }).click();
  await expect(group.getByText(delegatedReply, { exact: true })).toBeVisible();
  for (const content of [privatePrompt, privateReply, report, tool, 'tool']) {
    await expect(group.getByText(content, { exact: true })).toHaveCount(0);
  }

  await page.reload();
  await page.getByRole('listitem').filter({ hasText: runningTask }).locator('.task-item').click();
  await expect(group.locator('article.msg').filter({ hasText: publicPrompt }).locator('blockquote'))
    .toHaveText(runningTask);
  await page.getByRole('button', { name: '成员', exact: true }).click();
  await page.getByRole('button', { name: /测试助理/ }).first().click();
  await expect(page.locator('article.msg').filter({ hasText: privatePrompt }).locator('blockquote'))
    .toHaveText('tool');
});
