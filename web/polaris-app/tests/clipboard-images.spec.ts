import { expect, test, type Locator } from '@playwright/test';
import type { ChatMessage, Command, ImageAttachment } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

const image: ImageAttachment = {
  mime: 'png',
  data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC',
};

async function pastePng(input: Locator) {
  await input.evaluate((element, data) => {
    const clipboard = new DataTransfer();
    const bytes = Uint8Array.from(atob(data), char => char.charCodeAt(0));
    clipboard.items.add(new File([bytes], 'clipboard.png', { type: 'image/png' }));
    element.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard, bubbles: true, cancelable: true }));
  }, image.data);
}

test('clipboard images preview, remove and send without text in either composer', async ({ page }) => {
  const taskId = 'layout-task-0';
  const messages: ChatMessage[] = [];
  let initial: Extract<Command, { type: 'start_task' }> | undefined;
  const attempts: Extract<Command, { type: 'send_message' }>[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'start_task') {
      initial = command;
      return { type: 'task_started', task_id: taskId };
    }
    if (command.type === 'subscribe_task') {
      return { type: 'task_snapshot', title: null, task_id: command.task_id, recent_events: [], models: [], agents: [],
        messages, use_memory: true, decisions: [], can_resume: false, status: 'running', goal_text: '',
        initial_images: initial?.images ?? [], progress: { steps: 0, tokens_used: 0, wall_clock_secs: 0, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } } };
    }
    if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
    if (command.type === 'send_message') {
      attempts.push(command);
      if (attempts.length === 1) return { type: 'err', correlation: 0, message: 'Try again' };
      messages.push({ id: command.message_id, seq: 1, task_id: taskId, timestamp: new Date().toISOString(),
        sender: { type: 'user' }, recipients: [], kind: 'message', content: command.content, reply_to: null,
        quote: null, private: false, images: command.images ?? [], deliveries: [] });
      return { type: 'ok', correlation: 0 };
    }
  } });

  const preview = page.getByLabel('Images to send');
  const remove = page.getByRole('button', { name: 'Remove image 1' });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  const start = page.getByRole('button', { name: 'Start Task' });
  await expect(start).toBeDisabled();
  await pastePng(goal);
  await expect(preview.getByRole('img')).toHaveAttribute('src', `data:image/png;base64,${image.data}`);
  await remove.click();
  await expect(start).toBeDisabled();
  await pastePng(goal);
  await start.click();
  await expect.poll(() => initial).toMatchObject({ goal: '', images: [image] });
  await expect(page.getByLabel('Attached images').getByRole('img')).toHaveCount(1);

  const followup = page.getByRole('textbox', { name: 'Chat message' });
  await expect(followup).toBeVisible();
  expect(await followup.evaluate((element) => {
    const clipboard = new DataTransfer();
    clipboard.setData('text/plain', 'ordinary text');
    return element.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard, bubbles: true, cancelable: true }));
  })).toBe(true);
  await pastePng(followup);
  await expect(preview.getByRole('img')).toBeVisible();
  const send = page.getByRole('button', { name: 'Send', exact: true });
  await send.click();
  const failedRow = page.locator('.failed-row');
  await expect(failedRow).toContainText(/Send failed.*Try again/);
  await expect(preview).toHaveCount(0);
  await failedRow.getByRole('button', { name: 'Retry', exact: true }).click();
  await expect.poll(() => attempts.length).toBe(2);
  expect(attempts[1]).toEqual(attempts[0]);
  expect(attempts[1]).toMatchObject({ content: '', images: [image] });
  await expect(failedRow).toHaveCount(0);
  await expect(page.getByLabel('Attached images').getByRole('img')).toHaveCount(2);
  await expect(preview).toHaveCount(0);
});

test('accepts images larger than 2 MiB and opens full-size lightbox on click', async ({ page }) => {
  const taskId = 'layout-task-0';
  const messages: ChatMessage[] = [];
  let initial: Extract<Command, { type: 'start_task' }> | undefined;
  await openFixtureApp(page, { command(command) {
    if (command.type === 'start_task') {
      initial = command;
      return { type: 'task_started', task_id: taskId };
    }
    if (command.type === 'subscribe_task') {
      return {
        type: 'task_snapshot', title: null, task_id: command.task_id, recent_events: [], models: [], agents: [],
        messages, use_memory: true, decisions: [], can_resume: false, status: 'running', goal_text: '',
        initial_images: initial?.images ?? [],
        progress: { steps: 0, tokens_used: 0, wall_clock_secs: 0, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
      };
    }
    if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
    if (command.type === 'send_message') {
      messages.push({
        id: command.message_id, seq: 1, task_id: taskId, timestamp: new Date().toISOString(),
        sender: { type: 'user' }, recipients: [], kind: 'message', content: command.content, reply_to: null,
        quote: null, private: false, images: command.images ?? [], deliveries: [],
      });
      return { type: 'ok', correlation: 0 };
    }
  } });

  const goal = page.getByRole('textbox', { name: 'Task goal' });
  // Paste a synthetic > 2 MiB (base64 ~2.8 MiB) image file to confirm the old 2 MiB ceiling is gone.
  const largeSize = await goal.evaluate(async (element) => {
    const pngBase = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC'), c => c.charCodeAt(0));
    const padded = new Uint8Array(2_100_000);
    padded.set(pngBase, 0);
    const clipboard = new DataTransfer();
    clipboard.items.add(new File([padded], 'retina.png', { type: 'image/png' }));
    element.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard, bubbles: true, cancelable: true }));
    return padded.byteLength;
  });
  expect(largeSize).toBeGreaterThan(2 * 1024 * 1024);

  const preview = page.getByLabel('Images to send');
  await expect(preview.getByRole('img')).toHaveCount(1);
  await expect(page.getByRole('alert')).toHaveCount(0);

  // Paste a second image so multi-image lightbox navigation can be verified.
  await pastePng(goal);
  await expect(preview.getByRole('img')).toHaveCount(2);

  // Click thumbnail in composer to open lightbox without submitting the form.
  await preview.getByRole('button', { name: 'View image 1' }).click();
  const dialog = page.getByRole('dialog', { name: 'Image 1' });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText('1 / 2')).toBeVisible();

  // Navigate to image 2 and back via button and keyboard.
  await dialog.getByRole('button', { name: 'Next image' }).click();
  const dialog2 = page.getByRole('dialog', { name: 'Image 2' });
  await expect(dialog2).toBeVisible();
  await expect(dialog2.getByText('2 / 2')).toBeVisible();
  await dialog2.press('ArrowLeft');
  await expect(page.getByRole('dialog', { name: 'Image 1' })).toBeVisible();

  // Toggle actual size zoom and close viewer.
  await dialog.getByRole('button', { name: 'Actual size' }).first().click();
  await expect(dialog.getByRole('button', { name: 'Fit to screen' }).first()).toBeVisible();
  await dialog.getByRole('button', { name: 'Close image preview' }).click();
  await expect(dialog).not.toBeVisible();

  // Start task and verify attached image in chat can also be clicked to view full size.
  await page.getByRole('button', { name: 'Start Task' }).click();
  await expect.poll(() => initial?.images?.length ?? 0).toBe(2);
  expect(initial!.images![0].data.length).toBeGreaterThan(2 * 1024 * 1024);

  const attached = page.getByLabel('Attached images');
  await expect(attached.getByRole('img')).toHaveCount(2);
  await attached.getByRole('button', { name: 'View image 2' }).click();
  const attachedDialog = page.getByRole('dialog', { name: 'Image 2' });
  await expect(attachedDialog).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(attachedDialog).not.toBeVisible();
});

test('attaches arbitrary files via quiet icon button and drag-and-drop in both composers, guards window drop, and allows >12 images', async ({ page }) => {
  const taskId = 'layout-task-0';
  const messages: ChatMessage[] = [];
  let initial: Extract<Command, { type: 'start_task' }> | undefined;
  const sentMessages: Extract<Command, { type: 'send_message' }>[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'start_task') {
      initial = command;
      return { type: 'task_started', task_id: taskId };
    }
    if (command.type === 'subscribe_task') {
      return {
        type: 'task_snapshot', title: null, task_id: command.task_id, recent_events: [], models: [], agents: [],
        messages, use_memory: true, decisions: [], can_resume: false, status: 'running', goal_text: initial?.goal ?? '',
        initial_images: initial?.images ?? [],
        initial_artifacts: (initial?.files ?? []).map((f, idx) => ({
          id: `00000000-0000-4000-8000-00000000000${idx + 1}`,
          name: f.name,
          mime: f.name.endsWith('.pdf') ? 'application/pdf' : 'text/plain',
          size_bytes: Buffer.from(f.data, 'base64').byteLength,
          sha256: '0'.repeat(64),
        })),
        progress: { steps: 0, tokens_used: 0, wall_clock_secs: 0, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
      };
    }
    if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
    if (command.type === 'send_message') {
      sentMessages.push(command);
      if (sentMessages.length === 1) return { type: 'err', correlation: 0, message: 'Temporary error' };
      messages.push({
        id: command.message_id, seq: 1, task_id: taskId, timestamp: new Date().toISOString(),
        sender: { type: 'user' }, recipients: [], kind: 'message', content: command.content, reply_to: null,
        quote: null, private: false, images: command.images ?? [],
        artifacts: (command.files ?? []).map((f, idx) => ({
          id: `00000000-0000-4000-8000-00000000010${idx + 1}`,
          name: f.name,
          mime: f.name.endsWith('.md') ? 'text/markdown' : 'text/plain',
          size_bytes: Buffer.from(f.data, 'base64').byteLength,
          sha256: '0'.repeat(64),
        })),
        deliveries: [],
      });
      return { type: 'ok', correlation: 0 };
    }
  } });

  // 1. Quiet icon-only attach button in TaskView with unrestricted hidden multi-file input.
  const attachBtn = page.getByRole('button', { name: 'Attach files' });
  await expect(attachBtn).toBeVisible();
  expect((await attachBtn.innerText()).trim()).toBe('');
  const taskFileInput = page.locator('form.composer-card input[type="file"]');
  await expect(taskFileInput).toBeHidden();
  await expect(taskFileInput).toHaveCSS('display', 'none');
  await expect(taskFileInput).not.toHaveAttribute('accept', /.+/);

  // 2. Window-level drag guard prevents browser navigation on outside drop and keeps draft intact.
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  await goal.fill('keep my draft');
  const windowGuarded = await page.evaluate(() => {
    const dt = new DataTransfer();
    dt.items.add(new File(['hello'], 'stray.txt', { type: 'text/plain' }));
    const over = new DragEvent('dragover', { dataTransfer: dt, bubbles: true, cancelable: true });
    window.dispatchEvent(over);
    const drop = new DragEvent('drop', { dataTransfer: dt, bubbles: true, cancelable: true });
    window.dispatchEvent(drop);
    return { overPrevented: over.defaultPrevented, dropPrevented: drop.defaultPrevented };
  });
  expect(windowGuarded).toEqual({ overPrevented: true, dropPrevented: true });
  await expect(goal).toHaveValue('keep my draft');
  await goal.fill('');

  // 3. Drag-and-drop mixed non-image PDF + PNG with empty MIME type (extension fallback) into TaskView.
  const taskForm = page.locator('form.composer-card');
  await taskForm.evaluate((el, pngBase64) => {
    const dt = new DataTransfer();
    const bytes = Uint8Array.from(atob(pngBase64), c => c.charCodeAt(0));
    dt.items.add(new File([bytes], 'screen.png', { type: '' }));
    dt.items.add(new File(['%PDF-1.7 sample'], 'report.pdf', { type: 'application/pdf' }));
    el.dispatchEvent(new DragEvent('dragenter', { dataTransfer: dt, bubbles: true, cancelable: true }));
    el.dispatchEvent(new DragEvent('dragover', { dataTransfer: dt, bubbles: true, cancelable: true }));
  }, image.data);
  await expect(taskForm.getByText('Drop files to attach')).toBeVisible();

  await taskForm.evaluate((el, pngBase64) => {
    const dt = new DataTransfer();
    const bytes = Uint8Array.from(atob(pngBase64), c => c.charCodeAt(0));
    dt.items.add(new File([bytes], 'screen.png', { type: '' }));
    dt.items.add(new File(['%PDF-1.7 sample'], 'report.pdf', { type: 'application/pdf' }));
    el.dispatchEvent(new DragEvent('drop', { dataTransfer: dt, bubbles: true, cancelable: true }));
  }, image.data);
  await expect(taskForm.getByText('Drop files to attach')).toHaveCount(0);
  await expect(page.getByLabel('Images to send').getByRole('img')).toHaveCount(1);
  await expect(page.getByLabel('Files to send')).toContainText('report.pdf');

  // 4. No arbitrary 12-image count limit: attaching 14 more PNGs (15 total) succeeds with 0 errors.
  const pngBuffer = Buffer.from(image.data, 'base64');
  await taskFileInput.setInputFiles(
    Array.from({ length: 14 }, (_, i) => ({
      name: `shot-${i + 1}.png`,
      mimeType: 'image/png',
      buffer: pngBuffer,
    })),
  );
  await expect(page.getByLabel('Images to send').getByRole('img')).toHaveCount(15);
  await expect(page.getByRole('alert')).toHaveCount(0);

  // Remove images down to none and start task with ONLY the attached PDF (no text, no images).
  for (let remaining = 15; remaining > 0; remaining--) {
    await page.getByRole('button', { name: 'Remove image 1', exact: true }).click();
  }
  await expect(page.getByLabel('Images to send')).toHaveCount(0);
  await expect(page.getByLabel('Files to send')).toContainText('report.pdf');
  const startBtn = page.getByRole('button', { name: 'Start Task' });
  await expect(startBtn).toBeEnabled();
  await startBtn.click();
  await expect.poll(() => initial?.files?.map((f) => f.name)).toEqual(['report.pdf']);
  await expect(page.locator('#chat-message-goal')).toContainText('report.pdf');

  // 5. ChatComposer also offers quiet icon-only attach button + hidden file input + drag-and-drop for non-image files + failed retry.
  const chatAttachBtn = page.locator('form.chat-composer').getByRole('button', { name: 'Attach files' });
  await expect(chatAttachBtn).toBeVisible();
  expect((await chatAttachBtn.innerText()).trim()).toBe('');
  const chatFileInput = page.locator('form.chat-composer input[type="file"]');
  await expect(chatFileInput).toBeHidden();
  await expect(chatFileInput).toHaveCSS('display', 'none');

  const chatForm = page.locator('form.chat-composer');
  await chatForm.evaluate((el) => {
    const dt = new DataTransfer();
    dt.items.add(new File(['# Notes\nhello'], 'notes.md', { type: 'text/markdown' }));
    el.dispatchEvent(new DragEvent('dragenter', { dataTransfer: dt, bubbles: true, cancelable: true }));
    el.dispatchEvent(new DragEvent('dragover', { dataTransfer: dt, bubbles: true, cancelable: true }));
    el.dispatchEvent(new DragEvent('drop', { dataTransfer: dt, bubbles: true, cancelable: true }));
  });
  await expect(page.getByLabel('Files to send')).toContainText('notes.md');
  const sendBtn = page.getByRole('button', { name: 'Send', exact: true });
  await expect(sendBtn).toBeEnabled();
  await sendBtn.click();

  // First attempt fails -> failed row preserves file preview -> retry sends identical payload.
  const failedRow = page.locator('.failed-row');
  await expect(failedRow).toContainText('notes.md');
  await failedRow.getByRole('button', { name: 'Retry', exact: true }).click();
  await expect.poll(() => sentMessages.length).toBe(2);
  expect(sentMessages[1]).toEqual(sentMessages[0]);
  expect(sentMessages[1].files?.map((f) => f.name)).toEqual(['notes.md']);
  await expect(failedRow).toHaveCount(0);
  await expect(page.locator('.chat-stream')).toContainText('notes.md');
});

test('image thumbnails tightly hug wide/tall images and message focus stays inside bounds', async ({ page }) => {
  const taskId = 'layout-task-0';
  let initialImages: ImageAttachment[] = [];
  const messages: ChatMessage[] = [
    {
      id: 'msg-user-reply',
      seq: 1,
      task_id: taskId,
      timestamp: new Date().toISOString(),
      sender: { type: 'user' },
      recipients: [],
      kind: 'message',
      content: 'Follow-up message for focus boundary check',
      reply_to: null,
      quote: null,
      private: false,
      images: [],
      deliveries: [],
    },
  ];
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'start_task') {
        initialImages = command.images ?? [];
        return { type: 'task_started', task_id: taskId };
      }
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: null,
          task_id: command.task_id,
          recent_events: [],
          models: [],
          agents: [],
          messages,
          use_memory: true,
          decisions: [],
          can_resume: false,
          status: 'running',
          goal_text: 'Check thumbnail fit and message focus ring bounds',
          initial_images: initialImages,
          progress: {
            steps: 0,
            tokens_used: 0,
            wall_clock_secs: 0,
            pct_used: 0,
            recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
            subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
          },
        };
      }
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
    },
  });

  // Generate real PNGs with wide (1600x300), landscape (800x600), and portrait (400x800) aspect ratios.
  const pngs = await page.evaluate(() =>
    [
      [1600, 300],
      [800, 600],
      [400, 800],
    ].map(([w, h], idx) => {
      const canvas = document.createElement('canvas');
      canvas.width = w;
      canvas.height = h;
      const ctx = canvas.getContext('2d')!;
      ctx.fillStyle = idx === 0 ? '#2563eb' : idx === 1 ? '#16a34a' : '#dc2626';
      ctx.fillRect(0, 0, w, h);
      return {
        name: `sample-${w}x${h}.png`,
        base64: canvas.toDataURL('image/png').split(',')[1],
      };
    }),
  );

  const fileInput = page.locator('form.composer-card input[type="file"]');
  await fileInput.setInputFiles(
    pngs.map((item) => ({
      name: item.name,
      mimeType: 'image/png',
      buffer: Buffer.from(item.base64, 'base64'),
    })),
  );

  // Verify compact composer thumbnails tightly wrap their images (no extra grey borders).
  const pendingThumbs = page.getByLabel('Images to send').locator('button.thumb');
  await expect(pendingThumbs).toHaveCount(3);
  for (let i = 0; i < 3; i++) {
    const metrics = await pendingThumbs.nth(i).evaluate((btn) => {
      const img = btn.querySelector('img')!;
      const br = btn.getBoundingClientRect();
      const ir = img.getBoundingClientRect();
      return { bw: br.width, bh: br.height, iw: ir.width, ih: ir.height };
    });
    expect(metrics.bw).toBeLessThanOrEqual(112.5);
    expect(Math.abs(metrics.bw - metrics.iw)).toBeLessThanOrEqual(3);
    expect(Math.abs(metrics.bh - metrics.ih)).toBeLessThanOrEqual(3);
  }

  await page.getByRole('button', { name: 'Start Task' }).click();

  // Verify attached chat thumbnails tightly wrap their images (especially the 1600x300 wide image).
  const attachedThumbs = page.getByLabel('Attached images').locator('button.thumb');
  await expect(attachedThumbs).toHaveCount(3);
  for (let i = 0; i < 3; i++) {
    const metrics = await attachedThumbs.nth(i).evaluate((btn) => {
      const img = btn.querySelector('img')!;
      const br = btn.getBoundingClientRect();
      const ir = img.getBoundingClientRect();
      return { bw: br.width, bh: br.height, iw: ir.width, ih: ir.height };
    });
    expect(metrics.bw).toBeLessThanOrEqual(224.5);
    expect(metrics.bh).toBeLessThanOrEqual(158.5);
    expect(Math.abs(metrics.bw - metrics.iw)).toBeLessThanOrEqual(3);
    expect(Math.abs(metrics.bh - metrics.ih)).toBeLessThanOrEqual(3);
  }

  // Clicking a message row must not show a clipped default browser focus outline.
  const goalArticle = page.locator('#chat-message-goal');
  await goalArticle.click({ position: { x: 10, y: 10 } });
  const goalFocusOnClick = await goalArticle.evaluate((el) => {
    const style = getComputedStyle(el);
    return {
      active: document.activeElement === el,
      outlineStyle: style.outlineStyle,
    };
  });
  expect(goalFocusOnClick.active).toBe(true);
  expect(goalFocusOnClick.outlineStyle).toBe('none');

  // Same for regular chat message rows; keyboard focus uses an inset outline inside the row.
  const msgArticle = page.locator('#chat-message-msg-user-reply');
  await msgArticle.click({ position: { x: 10, y: 10 } });
  const msgFocusOnClick = await msgArticle.evaluate((el) => ({
    active: document.activeElement === el,
    outlineStyle: getComputedStyle(el).outlineStyle,
  }));
  expect(msgFocusOnClick.active).toBe(true);
  expect(msgFocusOnClick.outlineStyle).toBe('none');

  // Verify keyboard-triggered :focus-visible uses an inset outline so left/right sides are never clipped.
  await page.keyboard.press('Tab');
  await goalArticle.evaluate((el) => (el as HTMLElement).focus({ preventScroll: true }));
  const goalKeyboardFocus = await goalArticle.evaluate((el) => {
    const style = getComputedStyle(el);
    return {
      matchesFocusVisible: el.matches(':focus-visible'),
      outlineStyle: style.outlineStyle,
      outlineOffset: parseFloat(style.outlineOffset),
    };
  });
  if (goalKeyboardFocus.matchesFocusVisible) {
    expect(goalKeyboardFocus.outlineStyle).toBe('solid');
    expect(goalKeyboardFocus.outlineOffset).toBeLessThanOrEqual(-2);
  }
});


