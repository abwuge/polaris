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
  await expect(page.getByText(/Send failed.*Try again/)).toBeVisible();
  await send.click();
  await expect.poll(() => attempts.length).toBe(2);
  expect(attempts[1]).toEqual(attempts[0]);
  expect(attempts[1]).toMatchObject({ content: '', images: [image] });
  await expect(page.getByLabel('Attached images').getByRole('img')).toHaveCount(2);
  await expect(preview).toHaveCount(0);
});
