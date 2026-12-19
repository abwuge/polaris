import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ChatMessage, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, respond } from './app-fixture';

function makeAgents(taskId: string): AgentNode[] {
  return [
    {
      id: 'assistant',
      task_id: taskId,
      parent_id: null,
      role: 'assistant',
      model_binding: null,
      title: 'Assistant',
      instruction: '',
      verification: null,
      status: 'succeeded',
      result: '',
    },
  ];
}

function makeLongMessages(taskId: string): ChatMessage[] {
  const longBody = Array.from(
    { length: 36 },
    (_, i) => `- 第 ${i + 1} 条内容：用于验证多行追问输入时聊天消息列表滚动位置保持稳定。`,
  ).join('\n');
  const baseTime = Date.UTC(2026, 11, 18, 6, 0, 0);
  return [
    {
      id: 'msg-1',
      seq: 1,
      task_id: taskId,
      sender: { type: 'user' },
      recipients: ['assistant'],
      kind: 'message',
      content: '第一轮问题',
      timestamp: new Date(baseTime).toISOString(),
      private: false,
      reply_to: null,
      quote: null,
      images: [],
      artifacts: [],
      deliveries: [],
    },
    {
      id: 'msg-2',
      seq: 2,
      task_id: taskId,
      sender: { type: 'role', role: 'assistant' },
      recipients: [],
      kind: 'reply',
      content: '第一轮回复',
      timestamp: new Date(baseTime + 1000).toISOString(),
      private: false,
      reply_to: 'msg-1',
      quote: null,
      images: [],
      artifacts: [],
      deliveries: [],
    },
    {
      id: 'msg-3',
      seq: 3,
      task_id: taskId,
      sender: { type: 'user' },
      recipients: ['assistant'],
      kind: 'message',
      content: '第二轮追问',
      timestamp: new Date(baseTime + 2000).toISOString(),
      private: false,
      reply_to: null,
      quote: null,
      images: [],
      artifacts: [],
      deliveries: [],
    },
    {
      id: 'msg-4',
      seq: 4,
      task_id: taskId,
      sender: { type: 'role', role: 'assistant' },
      recipients: [],
      kind: 'delivery',
      content: longBody,
      timestamp: new Date(baseTime + 3000).toISOString(),
      private: false,
      reply_to: null,
      quote: null,
      images: [],
      artifacts: [],
      deliveries: [],
    },
  ];
}

function pushEvent(socket: WebSocketRoute, seq: number, payload: ServerEvent) {
  socket.send(JSON.stringify({ seq, correlation: null, payload }));
}

test('typing in a multiline follow-up composer does not shift or clamp chat scroll position', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  let socket: WebSocketRoute | undefined;

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command, _attempt, _ws, seq) {
      if (command.type === 'subscribe_task') {
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') {
          return {
            ...base,
            status: 'succeeded',
            agents: makeAgents(command.task_id),
            messages: makeLongMessages(command.task_id),
          };
        }
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').first().click();
  const composer = page.getByRole('textbox', { name: 'Chat message' });
  await expect(composer).toBeVisible();

  const stream = page.locator('.chat-stream');
  await expect
    .poll(() => stream.evaluate((el) => el.scrollHeight > el.clientHeight + 200))
    .toBe(true);

  // Grow the composer to 6 lines so its height is far above the 42px single-line baseline.
  await composer.click();
  for (const line of ['1', '2', '3', '4', '5', '6']) {
    await page.keyboard.type(line);
    if (line !== '6') await page.keyboard.press('Shift+Enter');
  }

  await expect
    .poll(() => composer.evaluate((el) => el.getBoundingClientRect().height))
    .toBeGreaterThan(120);

  // Scroll the conversation all the way to the bottom (the exact scenario from user screenshots).
  const bottomBefore = await stream.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
    return Math.round(el.scrollTop);
  });
  await page.waitForTimeout(80);

  // Typing on the same line must NOT clamp scrollTop back toward the 1-line maxScrollTop.
  await page.keyboard.type('abc');
  await page.waitForTimeout(80);
  const afterSameLine = await stream.evaluate((el) => ({
    scrollTop: Math.round(el.scrollTop),
    dist: Math.round(el.scrollHeight - el.scrollTop - el.clientHeight),
  }));
  expect(afterSameLine.scrollTop).toBe(bottomBefore);
  expect(afterSameLine.dist).toBeLessThanOrEqual(2);
  await expect(page.locator('.jump-bottom')).toHaveCount(0);

  // Adding another line also preserves scrollTop without shifting earlier lines downward.
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.type('7');
  await page.waitForTimeout(80);
  const afterNewline = await stream.evaluate((el) => Math.round(el.scrollTop));
  expect(afterNewline).toBe(bottomBefore);

  // Scroll up ~100px (into the zone where jump-bottom is visible) and type again: must not shift.
  const scrolledUpTarget = await stream.evaluate((el) => {
    el.scrollTop = el.scrollHeight - el.clientHeight - 105;
    return Math.round(el.scrollTop);
  });
  await page.waitForTimeout(80);
  await expect(page.locator('.jump-bottom')).toBeVisible();

  await page.keyboard.type('xyz');
  await page.waitForTimeout(80);
  const afterScrolledUpType = await stream.evaluate((el) => Math.round(el.scrollTop));
  expect(afterScrolledUpType).toBe(scrolledUpTarget);

  // Scrolling manually within the 90px follow zone re-arms follow without snapping scrollTop.
  const nearBottomTarget = await stream.evaluate((el) => {
    el.scrollTop = el.scrollHeight - el.clientHeight - 60;
    return Math.round(el.scrollTop);
  });
  await page.waitForTimeout(80);
  await expect(page.locator('.jump-bottom')).toHaveCount(0);
  const afterNearBottom = await stream.evaluate((el) => Math.round(el.scrollTop));
  expect(afterNearBottom).toBe(nearBottomTarget);

  // Once follow is re-armed, a newly arriving message still auto-scrolls to the bottom.
  expect(socket).toBeDefined();
  pushEvent(socket!, 99, {
    type: 'task_chat',
    task_id: 'layout-task-0',
    messages: [
      {
        id: 'msg-5',
        seq: 5,
        task_id: 'layout-task-0',
        sender: { type: 'role', role: 'assistant' },
        recipients: [],
        kind: 'reply',
        content: '新到达的回复消息',
        timestamp: new Date(Date.UTC(2026, 11, 18, 6, 1, 0)).toISOString(),
        private: false,
        reply_to: null,
        quote: null,
        images: [],
        artifacts: [],
        deliveries: [],
      },
    ],
  });
  await expect(page.getByText('新到达的回复消息')).toBeVisible();
  await expect
    .poll(() => stream.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight)))
    .toBeLessThanOrEqual(2);
});

test('jump-bottom button stays horizontally centered when pressed and completes click', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });

  await openFixtureApp(page, {
    command(command, _attempt, _ws, seq) {
      if (command.type === 'subscribe_task') {
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') {
          return {
            ...base,
            status: 'succeeded',
            agents: makeAgents(command.task_id),
            messages: makeLongMessages(command.task_id),
          };
        }
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').first().click();
  const stream = page.locator('.chat-stream');
  await expect
    .poll(() => stream.evaluate((el) => el.scrollHeight > el.clientHeight + 200))
    .toBe(true);

  await stream.evaluate((el) => {
    el.scrollTop = 0;
  });

  const jumpBtn = page.locator('.jump-bottom');
  await expect(jumpBtn).toBeVisible();

  const wrapBox = await page.locator('.chat-body-wrap').boundingBox();
  const beforeBox = await jumpBtn.boundingBox();
  expect(wrapBox).not.toBeNull();
  expect(beforeBox).not.toBeNull();

  // Horizontally centered inside .chat-body-wrap
  const wrapCenter = wrapBox!.x + wrapBox!.width / 2;
  const btnCenter = beforeBox!.x + beforeBox!.width / 2;
  expect(Math.abs(btnCenter - wrapCenter)).toBeLessThanOrEqual(2);

  // Press on the left quarter of the button and wait past the 100ms transform transition.
  // Before the fix, button:active overwrote transform: translateX(-50%) and shifted the button right by ~50% width.
  const pressX = beforeBox!.x + beforeBox!.width * 0.25;
  const pressY = beforeBox!.y + beforeBox!.height / 2;
  await page.mouse.move(pressX, pressY);
  await page.mouse.down();
  await page.waitForTimeout(160);

  const activeBox = await jumpBtn.boundingBox();
  expect(activeBox).not.toBeNull();
  expect(Math.abs(activeBox!.x - beforeBox!.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(activeBox!.y - beforeBox!.y)).toBeLessThanOrEqual(1.5);

  // Releasing the mouse at the same point must still hit the button and scroll to bottom.
  await page.mouse.up();
  await expect(jumpBtn).toHaveCount(0);
  await expect
    .poll(() => stream.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight)))
    .toBeLessThanOrEqual(2);
});
