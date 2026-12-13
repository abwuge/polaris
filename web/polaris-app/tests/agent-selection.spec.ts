import { expect, test, type Page } from '@playwright/test';
import type { AppSettings, Command, ModelOption, ProviderListItem } from '../src/lib/protocol/generated';
import { openFixtureApp, respond } from './app-fixture';
import { agentModels, openModels, plugin, provider, providerId } from './agent-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';

const apiModels: ModelOption[] = [
  { id: 'suite', name: 'API Suite', capabilities: null, cost_hint: null, reasoning_efforts: ['low', 'high'], default_reasoning_effort: 'high' },
];
const api: ProviderListItem = {
  profile: { id: 'api', name: 'API profile', protocol: 'openai', endpoint: 'https://example.invalid', default_model: 'suite' },
  account: null, has_key: true, ready: true,
};

async function setup(page: Page, { finite = false, discoveryFails = false, memory, overrides }: {
  finite?: boolean;
  discoveryFails?: boolean;
  memory?: Partial<AppSettings["memory"]>;
  overrides?: Partial<Pick<AppSettings, 'primary_provider' | 'tech_director' | 'executor' | 'quality_gate'>>;
} = {}) {
  const initial = respond({ type: 'get_settings' }, 0);
  if (initial.type !== 'settings') throw new Error('Settings fixture missing');
  let settings = structuredClone(initial.settings);
  Object.assign(settings, overrides);
  if (finite) settings.task_budget.max_tokens = 800;
  if (memory) Object.assign(settings.memory, memory);
  let profiles = [provider(true), structuredClone(api)];
  const submitted: Extract<Command, { type: 'start_task' }>[] = [];
  const saved: AppSettings[] = [];
  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      switch (command.type) {
        case 'get_settings': return { type: 'settings', settings };
        case 'list_plugins': return { type: 'plugin_list', plugins: [plugin] };
        case 'list_providers': return {
          type: 'provider_list', pending_login: null, protocols: ['team', 'openai'], providers: profiles,
        };
        case 'list_provider_models': {
          if (discoveryFails && command.provider_id === providerId) {
            discoveryFails = false;
            return { type: 'err', correlation: seq, message: 'Catalog unavailable' };
          }
          return { type: 'provider_models', provider_id: command.provider_id,
            models: command.provider_id === providerId ? agentModels : apiModels };
        }
        case 'set_primary_model': {
          settings.primary_provider = command.provider_id;
          profiles.find((entry) => entry.profile.id === command.provider_id)!.profile.default_model = command.model;
          // Simulate a delayed broadcast. The acknowledgement already confirms the saved choice.
          return { type: 'ok', correlation: seq };
        }
        case 'save_settings': {
          const { type, ...next } = command;
          settings = next;
          saved.push(next);
          queueMicrotask(() => socket.send(JSON.stringify({
            seq, correlation: null, payload: { type: 'settings_changed' },
          })));
          return { type: 'ok', correlation: seq };
        }
        case 'delete_provider': {
          profiles = profiles.filter((entry) => entry.profile.id !== command.id);
          if (settings.primary_provider === command.id) settings.primary_provider = '';
          return { type: 'ok', correlation: seq };
        }
        case 'start_task':
          submitted.push(command);
          return { type: 'task_started', task_id: 'layout-task-0' };
      }
    },
  });
  return { saved, submitted };
}

test('a finite token limit blocks agent work and editing the limit keeps the pending draft', async ({ page }) => {
  const { saved, submitted } = await setup(page, { finite: true });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  const start = page.getByRole('button', { name: 'Start Task' });
  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  const adjust = page.getByRole('button', { name: 'Adjust Limits' });
  await expect(adjust).toBeVisible();
  await goal.fill('keep this draft');
  await trigger.click();
  await page.getByRole('switch', { name: 'Apply to all roles' }).check();
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Disable long-term memory for this task' }).click();
  await expect(start).toBeDisabled();
  await goal.press('Control+Enter');
  await adjust.click();
  const limit = page.getByRole('spinbutton', { name: 'Task Token Limit' });
  await expect(limit).toHaveValue('800');
  await limit.clear();
  await page.getByRole('button', { name: 'Save Settings' }).click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].task_budget.max_tokens).toBeNull();
  await expect(page.getByRole('button', { name: 'Save Settings' })).toHaveCount(0);
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(adjust).toHaveCount(0);
  await expect(goal).toHaveValue('keep this draft');
  await expect(trigger.locator('[data-all-roles="true"]')).toBeVisible();
  await start.click();
  await expect.poll(() => submitted.length).toBe(1);
  expect(submitted[0]).toMatchObject({
    use_memory: false, goal: 'keep this draft', reasoning: { provider_id: providerId, model: 'suite', effort: 'fast', all_roles: true },
  });
});

test('a failed catalog cannot submit a guessed effort or stale agent default', async ({ page }) => {
  const { submitted } = await setup(page, { discoveryFails: true });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  await goal.fill('never guess');
  const start = page.getByRole('button', { name: 'Start Task' });
  const retry = page.getByRole('button', { name: 'Reload' });
  await expect(retry).toBeVisible();
  await expect(start).toBeDisabled();
  await goal.press('Control+Enter');
  await retry.click();
  await expect(page.getByRole('button', { name: /Switch primary model/ })).toHaveAttribute('data-effort', 'fast');
  await start.click();
  await expect.poll(() => submitted.length).toBe(1);
  expect(submitted[0].reasoning).toEqual({ provider_id: providerId, model: 'suite', effort: 'fast' });
});

test('a capped API task flags only incompatible manual roles and can pin the API for one task', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 780 });
  const agentRole = { profile_id: providerId, model_override: 'suite' };
  const { saved, submitted } = await setup(page, {
    finite: true,
    overrides: {
      primary_provider: 'api', executor: agentRole, quality_gate: agentRole,
      tech_director: { profile_id: 'api', model_override: 'suite' },
    },
  });
  const warning = page.getByText('Executor, Quality Gate do not support token limits');
  const pin = page.getByRole('button', { name: 'Use primary model for all' });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  await goal.fill('keep the limit');
  await expect(warning).toBeVisible();
  await expectUnobstructed(pin);
  await expectNoHorizontalOverflow(page);
  // A task that needs neither optional role can still start.
  const start = page.getByRole('button', { name: 'Start Task' });
  await expect(start).toBeEnabled();
  await pin.click();
  await expect(warning).toHaveCount(0);
  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  await expect(trigger.locator('[data-all-roles="true"]')).toBeVisible();
  await trigger.click();
  await page.getByRole('switch', { name: 'Apply to all roles' }).uncheck();
  await page.keyboard.press('Escape');
  await expect(warning).toBeVisible();
  await pin.click();
  await start.click();
  await expect.poll(() => submitted.length).toBe(1);
  expect(submitted[0]).toMatchObject({ goal: 'keep the limit', reasoning: {
    provider_id: 'api', model: 'suite', effort: 'high', all_roles: true,
  } });
  expect(saved).toEqual([]);
});

test('clearing the task cap keeps the assigned agent and separate reflection settings', async ({ page }) => {
  const role = { profile_id: providerId, model_override: 'special', reasoning_effort: 'focused' };
  const { saved } = await setup(page, {
    finite: true, overrides: { primary_provider: 'api', tech_director: role },
    memory: { reflection: role },
  });
  const warning = page.getByText('Tech Lead do not support token limits');
  await expect(warning).toBeVisible();
  await openModels(page);
  await page.getByRole('button', { name: 'Execution & Context' }).click();
  const hint = page.getByText(/To use the assigned model for Tech Lead/);
  await expect(hint).toBeVisible();
  await page.getByRole('spinbutton', { name: 'Task Token Limit' }).clear();
  await expect(hint).toHaveCount(0);
  await page.getByRole('button', { name: 'Save Settings' }).click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].tech_director).toEqual(role);
  expect(saved[0].memory.reflection).toEqual(role);
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(warning).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Switch primary model/ }).locator('[data-all-roles="true"]')).toHaveCount(0);
});

test('reflection limits respect all-role pinning, memory opt-out and a manual API role', async ({ page }) => {
  const { saved, submitted } = await setup(page, { memory: {
    reflection_max_tokens: 300, reflection_daily_tokens: 2000,
    reflection: { profile_id: 'api', model_override: '' },
  } });
  const adjust = page.getByRole('button', { name: 'Adjust Reflection Limits' });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  const start = page.getByRole('button', { name: 'Start Task' });
  const memory = page.getByRole('button', { name: 'Disable long-term memory for this task' });
  await goal.fill('keep existing memories');
  await expect(start).toBeEnabled();
  await expect(adjust).toHaveCount(0);
  await page.getByRole('button', { name: /Switch primary model/ }).click();
  await page.getByRole('switch', { name: 'Apply to all roles' }).check();
  await page.keyboard.press('Escape');
  await expect(adjust).toBeVisible();
  await expect(start).toBeEnabled();
  await memory.click();
  await expect(adjust).toHaveCount(0);
  await memory.click();
  await adjust.click();
  const single = page.getByRole('spinbutton', { name: 'Per-Run Output Token Limit' });
  const daily = page.getByRole('spinbutton', { name: /Daily Reflection Token/ });
  await expect(single).toHaveValue('300');
  await expect(daily).toHaveValue('2000');
  await daily.clear();
  const explain = page.getByText('Clear both per-run and daily limits for agent models to run memory reflection.');
  await expect(explain).toBeVisible();
  await single.clear();
  await expect(explain).toHaveCount(0);
  await expect(single).toBeVisible();
  await page.getByRole('button', { name: 'Save Settings' }).click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].memory).toMatchObject({
    reflection: { profile_id: 'api' }, reflection_max_tokens: null, reflection_daily_tokens: null,
  });
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(adjust).toHaveCount(0);
  await start.click();
  await expect.poll(() => submitted.length).toBe(1);
  expect(submitted[0]).toMatchObject({ use_memory: true, reasoning: { all_roles: true } });
});

test('automatic reflection follows the agent until a task switches to API', async ({ page }) => {
  const { submitted } = await setup(page, { memory: { reflection_max_tokens: 300 } });
  const adjust = page.getByRole('button', { name: 'Adjust Reflection Limits' });
  await expect(adjust).toBeVisible();
  await page.getByRole('button', { name: /Switch primary model/ }).click();
  await page.getByRole('button', { name: 'API Suite', exact: true }).click();
  await expect(adjust).toHaveCount(0);
  await page.getByRole('textbox', { name: 'Task goal' }).fill('switch to API');
  await page.getByRole('button', { name: 'Start Task' }).click();
  await expect.poll(() => submitted.length).toBe(1);
  expect(submitted[0].reasoning?.provider_id).toBe('api');
});

for (const pause of [{ maintenance_paused: true }, { reflection_daily_tokens: 0 }]) {
  test(`deliberately paused reflection stays quiet (${Object.keys(pause)[0]})`, async ({ page }) => {
    await setup(page, { memory: { reflection_max_tokens: 300, ...pause } });
    await page.getByRole('textbox', { name: 'Task goal' }).fill('no reflection planned');
    await expect(page.getByRole('button', { name: 'Start Task' })).toBeEnabled();
    await expect(page.getByRole('button', { name: 'Adjust Reflection Limits' })).toHaveCount(0);
  });
}

test('same model ID keeps separate API and agent choices across switch, reload and removal', async ({ page }) => {
  const { submitted } = await setup(page, { finite: true });
  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  const start = page.getByRole('button', { name: 'Start Task' });
  const choose = async (name: string) => {
    await goal.hover();
    await trigger.click();
    await page.getByRole('button', { name, exact: true }).click();
    await expect(trigger).toContainText(name);
  };
  const effort = async (key: string) => {
    await trigger.hover();
    await page.getByRole('slider', { name: 'Reasoning effort', exact: true }).press(key);
  };
  await goal.fill('API only');
  await expect(trigger).toContainText('Team Suite');
  await effort('End');
  await expect(trigger).toHaveAttribute('data-effort', 'careful');
  await choose('API Suite');
  await expect(start).toBeEnabled();
  await effort('Home');
  await expect(trigger).toHaveAttribute('data-effort', 'low');
  await choose('Team Suite');
  await expect(trigger).toHaveAttribute('data-effort', 'careful');
  await expect(start).toBeDisabled();
  await page.reload();
  await expect(trigger).toHaveAttribute('data-effort', 'careful');
  await openModels(page);
  await page.getByRole('button', { name: 'Remove Team profile' }).click();
  await expect(page.getByRole('button', { name: 'Remove Team profile' })).toHaveCount(0);
  await page.getByText('Advanced Model & Role Overrides').click();
  await expect(page.getByRole('combobox', { name: 'Executor connection' }).locator('option:checked')).toHaveText('Chosen by primary');
  await expect(page.getByRole('combobox', { name: 'Reflection connection' }).locator('option:checked')).toHaveText('Follow primary');
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(trigger).toContainText('API Suite');
  await expect(trigger).toHaveAttribute('data-effort', 'low');
  await goal.fill('API only');
  await start.click();
  await expect.poll(() => submitted.length).toBe(1);
  expect(submitted[0].reasoning).toEqual({ provider_id: 'api', model: 'suite', effort: 'low' });
});

for (const width of [1280, 390]) test(`explicit agent roles use catalog model and effort at ${width}px`, async ({ page }) => {
  await page.setViewportSize({ width, height: 780 });
  const { saved } = await setup(page);
  await openModels(page);
  const advanced = page.getByText('Advanced Model & Role Overrides');
  await advanced.click();
  await expect(page.getByLabel('Selection Preference')).toHaveCount(0);
  for (const role of ['Executor', 'Tech Lead', 'Quality Gate', 'Reflection']) {
    const connection = page.getByRole('combobox', { name: role + ' connection' });
    await expect(connection.locator('option:checked')).toHaveText('Follow primary');
  }
  const connection = page.getByRole('combobox', { name: 'Executor connection' });
  const model = page.getByRole('combobox', { name: 'Executor model' });
  const effort = page.getByRole('combobox', { name: 'Executor reasoning effort' });
  await connection.selectOption(providerId);
  await expect(effort.locator('option')).toHaveText(['Inherit effort', 'fast', 'careful']);
  await effort.selectOption('careful');
  await model.selectOption('special');
  await expect(effort.locator('option')).toHaveText(['Inherit effort', 'focused', 'thorough']);
  await expect(effort).toHaveValue('');
  await effort.selectOption('focused');
  for (const field of [connection, model, effort]) await expectUnobstructed(field);
  await expectNoHorizontalOverflow(page);
  const save = page.getByRole('button', { name: 'Save Settings' });
  await save.click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].executor).toEqual({ profile_id: providerId, model_override: 'special', reasoning_effort: 'focused' });
  await page.reload();
  await openModels(page);
  await advanced.click();
  await expect(model).toHaveValue('special');
  await expect(effort).toHaveValue('focused');
  await connection.selectOption('api');
  await expect(page.getByRole('textbox', { name: 'Executor model' })).toHaveValue('');
  await expect(effort.locator('option')).toHaveText(['Inherit effort', 'Low', 'High']);
  await expect(effort).toHaveValue('');
  await connection.selectOption('');
  await expect(effort).toHaveCount(0);
  await save.click();
  await expect.poll(() => saved.length).toBe(2);
  expect(saved[1].executor).toEqual({ profile_id: '', model_override: '' });
});
