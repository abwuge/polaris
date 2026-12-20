import { createHash } from 'node:crypto';
import { expect, test, type Locator, type Page } from '@playwright/test';
import type { ChatMessage, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, respond, runningTask } from './app-fixture';

const task = 'layout-task-0';
const hash = '012abc3';
const revisions = `- Updated \`${hash}\`\n`.repeat(12);
const longBody = 'A paragraph in the conversation.\n\n'.repeat(32);

test.afterEach(async ({ page }) => {
  expect(await page.pageErrors()).toEqual([]);
});

function message(seq: number, content: string): ChatMessage {
  return {
    id: `message-${seq}`, seq, task_id: task, timestamp: '2026-12-19T03:00:00Z',
    sender: { type: 'role', role: 'assistant' }, recipients: [], kind: 'message',
    content, reply_to: null, quote: null, private: false, deliveries: [],
  };
}

async function openThread(page: Page, messages: ChatMessage[], {
  source, image,
}: { source?: ChatMessage; image?: Buffer } = {}) {
  let release: (() => void) | undefined;
  await openFixtureApp(page, {
    command(command, _, ws, seq) {
      function defer(payload: ServerEvent): false {
        release = () => ws.send(JSON.stringify({ seq, correlation: seq, payload }));
        return false;
      }
      if (command.type === 'subscribe_task') {
        const base = respond(command, seq);
        if (base.type === 'task_snapshot') return { ...base, messages };
      }
      if (command.type === 'list_project_todos' && source) {
        return { type: 'project_todos', todos: [{
          id: 'todo-1', workspace: '/workspace/layout', title: 'Check change', description: '',
          closed: false, source: { task_id: task, message_id: source.id },
        }] };
      }
      if (command.type === 'get_artifact_chunk' && image) {
        return defer({
          type: 'artifact_chunk', task_id: command.task_id, artifact_id: command.artifact_id,
          offset: 0, data: image.toString('base64'), eof: true,
        });
      }
      if (command.type === 'resolve_git_commits' && command.hashes.includes(hash)) {
        return defer({
          type: 'git_commits_resolved', workspace: command.workspace,
          commits: { [hash]: {
            hash: hash.padEnd(40, '0'), short_hash: hash,
            subject: '修复多次增量加载时引用消息跳转后自动滚回对话底部的问题，确保锚点跟随用户选择并保留正在阅读的位置，不影响用户在其它页面之间切换',
          } },
        });
      }
    },
  });
  if (source) {
    await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();
    await page.getByRole('button', { name: 'View source message' }).click();
  } else {
    const menu = page.getByRole('button', { name: 'Open sidebar' });
    if (await menu.isVisible()) await menu.click();
    await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  }
  const stream = page.locator('.chat-stream');
  await expect(stream.locator(`#chat-message-${messages[0].id}`)).toBeVisible();
  return {
    stream,
    jump: page.getByRole('button', { name: 'Scroll to latest message' }),
    async finishLoading() {
      await expect.poll(() => Boolean(release)).toBeTruthy();
      const before = await stream.evaluate(el => el.scrollHeight);
      release!();
      await expect.poll(() => stream.evaluate(el => el.scrollHeight)).toBeGreaterThan(before + 90);
    },
  };
}

function bottomGap(stream: Locator) {
  return stream.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight);
}

async function openSource(page: Page) {
  const messages = Array.from({ length: 40 }, (_, i) => message(i + 1, i === 0 ? revisions : `Update ${i}`));
  const source = messages[10];
  const thread = await openThread(page, messages, { source });
  const target = thread.stream.locator(`#chat-message-${source.id}`);
  await expect(target).toBeFocused();
  await expect(target).toBeInViewport({ ratio: 1 });
  return { ...thread, target };
}

test('follows delayed title expansion at the end of a single mobile reply', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 700 });
  const { stream, jump, finishLoading } = await openThread(page, [message(1, longBody + revisions)]);
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
  await finishLoading();
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
  await expect(jump).toHaveCount(0);
});

test('a late attachment keeps the end of a mobile delivery visible', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 700 });
  const image = Buffer.from(await page.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 240;
    return canvas.toDataURL().split(',')[1];
  }), 'base64');
  const { stream, finishLoading } = await openThread(page, [{
    ...message(1, longBody), kind: 'delivery', artifacts: [{
      id: 'attachment', name: 'result.png', mime: 'image/png', size_bytes: image.length,
      sha256: createHash('sha256').update(image).digest('hex'),
    }],
  }], { image });
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
  await finishLoading();
  await expect(stream.getByRole('figure').getByText('result.png')).toBeInViewport({ ratio: 1 });
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
});

for (const shift of [29, -120]) {
  const action = shift > 0 ? 'restoring a clamped position' : 'scrolling up to read';
  test(`a queued scroll during content growth respects ${action}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 700 });
    const { stream, jump } = await openThread(page, [
      message(1, `${longBody}<details><summary>Output</summary>\n\n${longBody}</details>`),
    ]);
    await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
    const position = await stream.evaluate((el, offset) => {
      // Reproduce a scroll delivered after layout grew but before ResizeObserver
      // ran, without depending on whether the browser decoded an image in time.
      const previousEnd = el.scrollTop;
      el.querySelector('details')!.open = true;
      el.scrollTop = previousEnd + offset;
      el.dispatchEvent(new Event('scroll'));
      return el.scrollTop;
    }, shift);
    if (shift > 0) {
      await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
      await expect(jump).toHaveCount(0);
    } else {
      await expect(jump).toBeInViewport();
      expect(await stream.evaluate(el => el.scrollTop)).toBe(position);
    }
  });
}

test('a reader can scroll up in one long message and return to the end after a reflow', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 700 });
  const { stream, jump, finishLoading } = await openThread(page, [message(1, longBody + revisions)]);
  await stream.evaluate(el => { el.scrollTop = 0; });
  await expect(jump).toBeInViewport();
  await finishLoading();
  await expect(page.locator('#chat-message-goal')).toBeInViewport();
  await jump.click();
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
});

test('a shorter mobile viewport preserves the current line and exposes the way back to the end', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 820 });
  const { stream, jump } = await openThread(page, [message(1, longBody)]);
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
  const before = await stream.evaluate(el => el.scrollTop);
  await page.setViewportSize({ width: 390, height: 540 });
  await expect.poll(() => bottomGap(stream)).toBeGreaterThan(90);
  await expect(jump).toBeInViewport();
  expect(await stream.evaluate(el => el.scrollTop)).toBe(before);
  await jump.click();
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
});

test('the measured selection toolbar stays centered and clear of the latest button', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 700 });
  const { stream, jump } = await openThread(page, [message(1, longBody)]);
  // Larger touch targets make the actual toolbar differ from its first-pass estimate.
  await page.addStyleTag({ content: '.selection-bar-btn { min-height: 44px; min-width: 96px; }' });
  const line = stream.locator('#chat-message-message-1 [data-quote-content] p').nth(17);
  await line.evaluate(el => {
    const viewport = el.closest('.chat-stream')!;
    viewport.scrollTop += el.getBoundingClientRect().bottom - viewport.getBoundingClientRect().bottom + 4;
  });
  await expect(jump).toBeInViewport();
  const center = await line.evaluate(el => {
    const range = document.createRange();
    range.selectNodeContents(el);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    const box = range.getBoundingClientRect();
    return box.left + box.width / 2;
  });
  const toolbar = page.getByRole('toolbar', { name: 'Selection actions' });
  await expect(toolbar).toBeInViewport({ ratio: 1 });
  await expect.poll(() => toolbar.evaluate((el, x) => {
    const box = el.getBoundingClientRect();
    return Math.abs(box.left + box.width / 2 - x);
  }, center)).toBeLessThanOrEqual(1);
  expect(await toolbar.evaluate(el => el.getBoundingClientRect().bottom))
    .toBeLessThan(await jump.evaluate(el => el.getBoundingClientRect().top));
});

test('a todo opens its source in a long conversation and retains it as earlier rows expand', async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 680 });
  const { target, jump, finishLoading } = await openSource(page);
  await finishLoading();
  await expect(target).toBeInViewport({ ratio: 1 });
  await expect(target).toBeFocused();
  await page.setViewportSize({ width: 1024, height: 390 });
  await expect(target).toBeInViewport({ ratio: 1 });
  await expect(jump).toBeInViewport();
});

test('scrolling away from the source releases it before a later reflow', async ({ page }) => {
  const { stream, target, finishLoading } = await openSource(page);
  await stream.evaluate(el => { el.scrollTop = 0; });
  await expect(target).not.toBeInViewport();
  await finishLoading();
  await expect(stream.locator('#chat-message-goal')).toBeInViewport();
});

test('a source taller than the viewport opens at the start of the reply', async ({ page }) => {
  const source = message(1, longBody);
  const { stream, jump } = await openThread(page, [source], { source });
  const target = stream.locator(`#chat-message-${source.id}`);
  await expect(target).toBeFocused();
  await expect.poll(() => target.evaluate(el => {
    const top = el.closest('.chat-stream')!.getBoundingClientRect().top;
    return Math.abs(el.getBoundingClientRect().top - top);
  })).toBeLessThanOrEqual(2);
  await expect(jump).toBeInViewport();
});

for (const activation of ['keyboard', 'pointer']) {
  test(`expanding a long section with the ${activation} keeps its summary in view`, async ({ page }) => {
    const { stream, jump } = await openThread(page, [
      message(1, `${longBody}<details><summary>Check output</summary>\n\n${longBody}</details>`),
    ]);
    const summary = stream.locator('summary');
    if (activation === 'keyboard') {
      await summary.press('Enter');
    } else {
      await summary.hover();
      await summary.click();
    }
    await expect(stream.locator('details[open]')).toBeVisible();
    await expect(jump).toBeInViewport();
    await expect(summary).toBeInViewport();
    await jump.press('Enter');
    await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
  });
}

test('smooth scroll-to-bottom stays auto-following through intermediate frames while streaming and yields to manual upward scroll', async ({ page }) => {
  await page.setViewportSize({ width: 420, height: 640 });
  let socket!: import('@playwright/test').WebSocketRoute;
  let seq = 200;
  const push = (payload: ServerEvent) =>
    socket.send(JSON.stringify({ seq: seq++, correlation: null, payload }));

  const assistantId = 'assistant';
  const agents = [{
    id: assistantId,
    task_id: task,
    parent_id: null,
    role: 'assistant' as const,
    model_binding: null,
    title: 'Test Assistant',
    instruction: '',
    verification: null,
    status: 'running' as const,
    result: '',
  }];

  await openFixtureApp(page, {
    command(command, _, ws, reqSeq) {
      if (command.type === 'subscribe_task') {
        socket = ws;
        const base = respond(command, reqSeq);
        if (base.type === 'task_snapshot') {
          return {
            ...base,
            status: 'running',
            agents,
            messages: [message(1, longBody + longBody)],
          };
        }
      }
    },
  });

  const menu = page.getByRole('button', { name: 'Open sidebar' });
  if (await menu.isVisible()) await menu.click();
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();

  const stream = page.locator('.chat-stream');
  const jump = page.getByRole('button', { name: 'Scroll to latest message' });
  await expect(stream.locator('#chat-message-message-1')).toBeVisible();
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);

  // Scroll away from bottom to read history
  await stream.evaluate((el) => {
    el.scrollTop = 0;
    el.dispatchEvent(new Event('scroll'));
  });
  await expect(jump).toBeVisible();
  await expect(jump).toContainText('Latest');
  await expect(jump).not.toHaveAttribute('data-streaming', 'true');

  // Start streaming -> jump button shows live streaming feedback
  push({
    type: 'task_generation',
    task_id: task,
    agent_id: assistantId,
    status: 'Generating reply',
    text: 'Streaming chunk 1\n\n' + 'More streamed line.\n\n'.repeat(6),
  });
  await expect(jump).toHaveAttribute('data-streaming', 'true');
  await expect(jump).toContainText('Live output');
  await expect(jump.locator('.jump-live-dot')).toBeVisible();

  // Intercept smooth scrollTo to simulate real multi-frame intermediate scroll events
  // far from the bottom before reaching the end (and cancel on user wheel like browsers do).
  await stream.evaluate((el) => {
    let pendingTimer: number | null = null;
    let animating = false;
    el.addEventListener(
      'scrollend',
      (ev) => {
        // Assigning el.scrollTop inside the mock emits an instant scrollend each frame;
        // suppress synthetic intermediate scrollend until the simulated animation finishes.
        if (animating) ev.stopImmediatePropagation();
      },
      true,
    );
    el.addEventListener('wheel', () => {
      animating = false;
      if (pendingTimer !== null) {
        clearTimeout(pendingTimer);
        pendingTimer = null;
      }
    });
    el.scrollTo = ((options?: ScrollToOptions | number, y?: number) => {
      if (pendingTimer !== null) clearTimeout(pendingTimer);
      animating = true;
      const targetTop = typeof options === 'number' ? (y ?? 0) : (options?.top ?? 0);
      const start = el.scrollTop;
      const mid1 = Math.round(start + (targetTop - start) * 0.25);
      const mid2 = Math.round(start + (targetTop - start) * 0.55);
      // Intermediate frame 1: still far from bottom (would previously flip follow=false!)
      el.scrollTop = mid1;
      el.dispatchEvent(new Event('scroll'));
      pendingTimer = window.setTimeout(() => {
        pendingTimer = null;
        el.scrollTop = mid2;
        el.dispatchEvent(new Event('scroll'));
        animating = false;
      }, 25);
    }) as typeof el.scrollTo;
  });

  await jump.click();
  // Wait for both intermediate frames to fire while still far from bottom
  await page.waitForTimeout(60);

  // Now push a new streaming chunk: because follow stayed true during smooth scroll,
  // ChatThread must snap and stay pinned to the bottom!
  push({
    type: 'task_generation',
    task_id: task,
    agent_id: assistantId,
    status: 'Generating reply',
    text: 'Streaming chunk 1\n\n' + 'More streamed line.\n\n'.repeat(18) + 'FINAL_CHUNK_MARKER',
  });

  await expect(stream).toContainText('FINAL_CHUNK_MARKER');
  await expect.poll(() => bottomGap(stream)).toBeLessThanOrEqual(2);
  await expect(jump).toHaveCount(0);

  // Verify genuine upward wheel/reverse scroll interrupts smooth scroll protection
  await stream.evaluate((el) => {
    el.scrollTop = 0;
    el.dispatchEvent(new Event('scroll'));
  });
  await expect(jump).toBeVisible();
  await jump.click();
  // User immediately scrolls upward mid-animation
  const interruptedTop = await stream.evaluate((el) => {
    el.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true }));
    el.scrollTop = Math.max(0, el.scrollTop - 80);
    el.dispatchEvent(new Event('scroll'));
    return el.scrollTop;
  });
  await page.waitForTimeout(60);

  push({
    type: 'task_generation',
    task_id: task,
    agent_id: assistantId,
    status: 'Generating reply',
    text: 'Streaming chunk 1\n\n' + 'More streamed line.\n\n'.repeat(28) + 'AFTER_INTERRUPT_MARKER',
  });
  await expect(stream).toContainText('AFTER_INTERRUPT_MARKER');
  // Reader position stayed near where they scrolled back up instead of snapping to bottom
  await expect(jump).toBeVisible();
  expect(await stream.evaluate((el) => el.scrollTop)).toBeLessThan(interruptedTop + 600);
});

