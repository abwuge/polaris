import { expect, test } from '@playwright/test';
import type { Command } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

test('submits the chosen reasoning effort for the selected primary model', async ({ page }) => {
  const submitted: Extract<Command, { type: 'start_task' }>[] = [];
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_provider_models') return {
        type: 'provider_models',
        provider_id: command.provider_id,
        models: [{
          id: 'layout-model',
          name: 'Layout Model',
          capabilities: null,
          cost_hint: null,
          reasoning_efforts: ['low', 'high'],
        }],
      };
      if (command.type === 'start_task') {
        submitted.push(command);
        return { type: 'task_started', task_id: 'layout-task-0' };
      }
    },
  });

  const effort = page.getByRole('combobox', { name: '思考强度' });
  await expect(effort).toHaveValue('');
  expect(await effort.locator('option').evaluateAll((options) =>
    options.map((option) => (option as HTMLOptionElement).value),
  )).toEqual(['', 'low', 'high']);
  await effort.selectOption('high');
  await page.getByRole('textbox', { name: '任务目标' }).fill('选择思考强度');
  await page.getByRole('button', { name: '开始任务' }).click();
  await expect.poll(() => submitted[0]?.reasoning).toEqual({
    provider_id: 'layout-provider',
    model: 'layout-model',
    effort: 'high',
  });
});
