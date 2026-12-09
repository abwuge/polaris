import { createHash } from 'node:crypto';
import { expect, test } from '@playwright/test';
import type { ChatMessage } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

test('delivered image renders inline and opens without a host file path', async ({ page }) => {
  const taskId = 'layout-task-0';
  const image = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC', 'base64');
  const artifact = { id: 'concept', name: 'concept.png', mime: 'image/png', size_bytes: image.length,
    sha256: createHash('sha256').update(image).digest('hex') };
  const messages: ChatMessage[] = [{
    id: 'delivery', task_id: taskId, seq: 1, timestamp: new Date().toISOString(),
    sender: { type: 'role', role: 'assistant-id' }, recipients: [], kind: 'delivery',
    content: 'Here is the concept image', reply_to: null, quote: null, private: false,
    artifacts: [artifact], deliveries: [],
  }];
  const requests: number[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_task_snapshot') return {
      type: 'task_snapshot', task_id: command.task_id, title: null, goal_text: 'Visual design',
      status: 'succeeded', agents: [], messages, recent_events: [], models: [], initial_images: [],
      use_memory: false, decisions: [], can_resume: false,
      progress: { steps: 0, tokens_used: 0, wall_clock_secs: 0, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
    };
    if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
    if (command.type === 'get_artifact_chunk') {
      expect(command.task_id).toBe(taskId);
      expect(command.artifact_id).toBe(artifact.id);
      requests.push(command.offset);
      const chunk = image.subarray(command.offset, command.offset + 32);
      return { type: 'artifact_chunk', task_id: taskId, artifact_id: artifact.id, offset: command.offset,
        data: chunk.toString('base64'), eof: command.offset + chunk.length === image.length };
    }
  } });
  await page.locator('.task-item').first().click();
  const preview = page.getByRole('button', { name: '查看原图 concept.png' });
  await expect(preview).toBeVisible();
  await expect.poll(() => preview.locator('img').evaluate((img: HTMLImageElement) => img.naturalWidth)).toBe(1);
  expect(requests).toEqual([0, 32, 64]);
  await preview.click();
  await expect(page.getByRole('dialog', { name: 'concept.png' })).toBeVisible();
  await page.getByRole('button', { name: '关闭原图' }).click();
  await expect(page.getByRole('dialog', { name: 'concept.png' })).not.toBeVisible();
  await page.reload();
  await page.locator('.task-item').first().click();
  await expect(preview).toBeVisible();
});
