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
