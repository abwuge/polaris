import { expect, test } from '@playwright/test';
import type { AgentNode, ChatMessage, Command } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const assistant = 'assistant';
const worker = 'worker';
const qaOne = 'qa-1';
const qaTwo = 'qa-2';

const agents: AgentNode[] = [
  {
    id: assistant, task_id: taskId, parent_id: null, role: 'assistant', model_binding: null,
    title: '测试助理', instruction: '', verification: null, status: 'waiting', result: '',
  },
  {
    id: worker, task_id: taskId, parent_id: assistant, role: 'executor', model_binding: null,
    title: '测试执行者', instruction: '完成前端消息流重构', verification: null, status: 'running', result: '',
  },
  {
    id: qaOne, task_id: taskId, parent_id: assistant, role: 'quality_gate', model_binding: null,
    title: '独立质检', instruction: '', verification: null, status: 'running', result: '',
  },
  {
    id: qaTwo, task_id: taskId, parent_id: assistant, role: 'quality_gate', model_binding: null,
    title: '独立质检', instruction: '', verification: null, status: 'succeeded', result: '',
  },
];

const mainlinePrompt = 'How is delegation going?';
const dmPrompt = 'Private note for worker';
const delegatedReply = 'The worker is still running.';
const workerReply = 'Worker private reply';
const report = 'Internal progress report';
const toolOne = 'rg private src/';
const toolTwo = 'Internal tool output';

test('opens assistant primary view by default, supports Enter send, group @ autocomplete, YES broadcast, and private member DMs', async ({ page }) => {
  const sent: Extract<Command, { type: 'send_message' }>[] = [];
  const messages: ChatMessage[] = [];
  const add = (
    message: Omit<ChatMessage, 'seq' | 'task_id' | 'timestamp' | 'deliveries' | 'quote'> & {
      quote?: ChatMessage['quote'];
    },
  ) => {
    messages.push({
      quote: null,
      ...message,
      seq: messages.length + 1,
      task_id: taskId,
      timestamp: '2026-12-03T00:00:00Z',
      deliveries: [],
    });
  };
  add({
    id: 'report', sender: { type: 'role', role: assistant }, recipients: [],
    kind: 'reply', content: report, reply_to: null, private: false,
  });
  add({
    id: 'tool-1', sender: { type: 'role', role: assistant }, recipients: [],
    kind: 'tool', content: toolOne, reply_to: null, private: false,
  });
  add({
    id: 'tool-2', sender: { type: 'role', role: assistant }, recipients: [],
    kind: 'tool', content: toolTwo, reply_to: null, private: false,
  });

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot', title: null, task_id: command.task_id, recent_events: [], models: [],
          agents, messages, use_memory: true, decisions: [], status: 'running', goal_text: runningTask,
          progress: {
            steps: 3, tokens_used: 420, wall_clock_secs: 38, pct_used: 0,
            recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
          },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: command.task_id, messages };
      }
      if (command.type === 'send_message') {
        sent.push(command);
        add({
          id: command.message_id, sender: { type: 'user' }, recipients: command.recipients,
          kind: 'message', content: command.content, reply_to: null, private: command.private ?? false,
          quote: command.quote ?? null,
        });
        const responder = command.recipients[0] ?? assistant;
        add({
          id: `reply-${command.message_id}`, sender: { type: 'role', role: responder }, recipients: [],
          kind: 'reply', content: responder === worker ? workerReply : delegatedReply,
          reply_to: command.message_id, private: false,
        });
        return { type: 'ok', correlation: 0 };
      }
    },
  });

  // 1. Opening a task lands directly in the Assistant primary conversation (not Group Chat)
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const assistantView = page.locator('[aria-label="测试助理"]');
  await expect(assistantView).toBeVisible();

  // Initial goal is visible in Assistant primary view and can be quoted via right-click menu
  const draftQuote = page.locator('[aria-label="待发送的引用"]');
  const goalRow = assistantView.locator('#chat-message-goal');
  await expect(goalRow).toContainText(runningTask);
  await goalRow.click({ button: 'right' });
  const msgMenu = page.getByRole('menu', { name: '消息操作' });
  await expect(msgMenu).toBeVisible();
  const menuBg = await msgMenu.evaluate((el) => getComputedStyle(el).backgroundColor);
  expect(menuBg).not.toBe('rgba(0, 0, 0, 0)');
  await msgMenu.getByRole('menuitem', { name: '引用回复' }).click();
  await expect(draftQuote.locator('blockquote')).toHaveText(runningTask);
  await draftQuote.getByRole('button', { name: '移除引用' }).click();
  await expect(draftQuote).toHaveCount(0);

  // Consecutive tool calls are collapsed into a single step group, expandable with text-selection right-click quote
  const toolGroup = assistantView.locator('.phase-rail-root');
  await expect(toolGroup).toBeVisible();
  await toolGroup.locator('.rail-summary-bar').click();
  const secondTool = assistantView.locator('#chat-message-tool-2');
  await secondTool.locator('.rail-step-head').click();
  await secondTool.locator('pre').evaluate((element) => {
    const text = element.firstChild!;
    const range = document.createRange();
    range.setStart(text, 9);
    range.setEnd(text, 13);
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(range);
  });
  await secondTool.locator('pre').dispatchEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 200, clientY: 200 });
  await expect(msgMenu).toBeVisible();
  await msgMenu.getByRole('menuitem', { name: '引用所选回复' }).click();
  await expect(draftQuote.locator('blockquote')).toHaveText('tool');

  // Enter sends (Shift+Enter inserts newline; IME composition does not send)
  const textbox = page.getByRole('textbox', { name: '聊天消息' });
  await textbox.fill(mainlinePrompt);
  await textbox.dispatchEvent('keydown', { key: 'Enter', isComposing: true });
  expect(sent).toHaveLength(0);
  await textbox.press('Shift+Enter');
  await expect(textbox).toHaveValue(`${mainlinePrompt}\n`);
  await textbox.press('Enter');

  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]).toMatchObject({
    recipients: [assistant],
    broadcast: false,
    quote: { source: { type: 'message', message_id: 'tool-2' }, text: 'tool' },
  });
  expect(sent[0].private ?? false).toBe(false);
  await expect(assistantView.getByText(delegatedReply, { exact: true })).toBeVisible();

  // 2. Switch to # Group Chat via header channel switcher: public messages appear, tool outputs stay hidden
  await page.getByRole('tablist', { name: '会话切换' }).getByRole('tab', { name: /群聊/ }).click();
  const group = page.locator('[aria-label="全体成员群聊"]');
  await expect(group).toBeVisible();
  await expect(group.getByText(mainlinePrompt, { exact: true })).toBeVisible();
  await expect(group.getByText(delegatedReply, { exact: true })).toBeVisible();
  for (const hidden of [report, toolOne, toolTwo]) {
    await expect(group.getByText(hidden, { exact: true })).toHaveCount(0);
  }

  // Group @ autocomplete disambiguates same-title QA members (#1 / #2)
  await textbox.fill('@独立质检');
  const mentionList = page.getByRole('listbox', { name: '选择提及成员' });
  await expect(mentionList).toBeVisible();
  await expect(mentionList.getByRole('option', { name: /@独立质检 #1/ })).toBeVisible();
  await expect(mentionList.getByRole('option', { name: /@独立质检 #2/ })).toBeVisible();
  await textbox.press('ArrowDown');
  await textbox.press('Enter');
  await expect(page.getByLabel('已选接收对象')).toContainText('@独立质检 #2');
  await textbox.fill('Please check layout');
  await textbox.press('Enter');
  await expect.poll(() => sent.length).toBe(2);
  expect(sent[1]).toMatchObject({ recipients: [qaTwo], broadcast: false });

  // @全体成员 requires uppercase YES confirmation
  await page.getByRole('button', { name: '提及成员' }).click();
  await mentionList.getByRole('option', { name: /@全体成员/ }).click();
  await textbox.fill('Broadcast check');
  await textbox.press('Enter');
  const dialog = page.locator('dialog.modal[open]');
  await expect(dialog).toBeVisible();
  const confirmBtn = dialog.getByRole('button', { name: '确认发送' });
  await expect(confirmBtn).toBeDisabled();
  await dialog.getByRole('textbox', { name: '输入 YES 确认广播' }).fill('YES');
  await expect(confirmBtn).toBeEnabled();
  await confirmBtn.click();
  await expect.poll(() => sent.length).toBe(3);
  expect(sent[2]).toMatchObject({ broadcast: true, confirmation: 'YES' });

  // 3. Switch to child member DM via right Team inspector: private: true, isolated from group chat
  await page.getByRole('button', { name: '成员', exact: true }).click();
  await page.getByRole('button', { name: /^测试执行者/ }).click();
  const dm = page.locator('[aria-label="测试执行者"]');
  await expect(dm).toBeVisible();
  await textbox.fill(dmPrompt);
  await textbox.press('Enter');
  await expect.poll(() => sent.length).toBe(4);
  expect(sent[3]).toMatchObject({ recipients: [worker], private: true });
  await expect(dm.getByText(workerReply, { exact: true })).toBeVisible();

  await page.getByRole('tablist', { name: '会话切换' }).getByRole('tab', { name: /群聊/ }).click();
  await expect(group.getByText(dmPrompt, { exact: true })).toHaveCount(0);
  await expect(group.getByText(workerReply, { exact: true })).toHaveCount(0);
});
