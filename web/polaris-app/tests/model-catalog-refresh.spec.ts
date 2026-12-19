import { expect, test } from '@playwright/test';
import type { AgentUsageGroup, ModelOption, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';
import { plugin, provider, providerId } from './agent-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';

const initialModels: ModelOption[] = [
  {
    id: 'gemini-4-neon',
    name: 'Gemini Neon',
    capabilities: null,
    cost_hint: null,
    reasoning_efforts: ['low', 'medium', 'high', 'xhigh'],
    default_reasoning_effort: 'high',
  },
];

const heliumModel: ModelOption = {
  id: 'gemini-helium',
  name: 'Gemini Helium',
  capabilities: null,
  cost_hint: null,
  reasoning_efforts: ['low', 'medium', 'high', 'xhigh'],
  default_reasoning_effort: 'high',
};

const sampleGroups: AgentUsageGroup[] = [
  {
    name: 'Gemini',
    models: ['Gemini Neon', 'Gemini Helium'],
    buckets: [
      { name: '5h', remaining_fraction: 0.94, reset_time: '2026-12-20T01:00:00Z' },
      { name: 'Weekly', remaining_fraction: 0.84, reset_time: '2026-12-23T00:00:00Z' },
    ],
  },
];

function agyProvider() {
  const item = provider(true);
  item.profile.default_model = 'gemini-4-neon';
  return item;
}

test('task model menu refreshes stale catalogs on open and immediately on manual refresh', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 780 });
  await page.clock.install({ time: new Date('2026-12-19T13:00:00Z') });

  let models: ModelOption[] = [...initialModels];
  let catalogCalls = 0;
  let usageCalls = 0;

  await openFixtureApp(page, {
    command(command) {
      switch (command.type) {
        case 'list_plugins':
          return { type: 'plugin_list', plugins: [plugin] };
        case 'list_providers':
          return { type: 'provider_list', pending_login: null, protocols: ['team'], providers: [agyProvider()] };
        case 'list_provider_models':
          catalogCalls += 1;
          return { type: 'provider_models', provider_id: providerId, models };
        case 'get_agent_usage':
          usageCalls += 1;
          return { type: 'agent_usage', provider_id: providerId, groups: sampleGroups };
      }
    },
  });

  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  await expect(trigger).toContainText('Gemini Neon');
  expect(catalogCalls).toBe(1);

  // Within TTL, opening the menu does not re-fetch models unnecessarily.
  await trigger.click();
  const popup = page.locator('.task-control-popup');
  await expect(popup.getByRole('button', { name: 'Gemini Neon' })).toBeVisible();
  await expect(popup.getByRole('button', { name: 'Gemini Helium' })).toHaveCount(0);
  expect(catalogCalls).toBe(1);

  // Manual refresh inside the popup refreshes both quota and model catalog immediately.
  models = [...initialModels, heliumModel];
  const popupRefresh = popup.getByRole('button', { name: 'Refresh subscription quota' });
  await expectUnobstructed(popupRefresh);
  await popupRefresh.click();
  await expect.poll(() => catalogCalls).toBe(2);
  await expect.poll(() => usageCalls).toBe(2);
  await expect(popup.getByRole('button', { name: 'Gemini Helium' })).toBeVisible();
  await page.keyboard.press('Escape');

  // After TTL expires, opening the menu silently refreshes in the background without dropping existing options.
  const thirdModel: ModelOption = {
    id: 'gemini-4-hydrogen',
    name: 'Gemini Hydrogen',
    capabilities: null,
    cost_hint: null,
    reasoning_efforts: ['low', 'medium', 'high'],
    default_reasoning_effort: 'medium',
  };
  models = [...initialModels, heliumModel, thirdModel];
  await page.clock.fastForward(65_000);
  await trigger.click();
  await expect.poll(() => catalogCalls).toBe(3);
  await expect(popup.getByRole('button', { name: 'Gemini Neon' })).toBeVisible();
  await expect(popup.getByRole('button', { name: 'Gemini Helium' })).toBeVisible();
  await expect(popup.getByRole('button', { name: 'Gemini Hydrogen' })).toBeVisible();
});

test('settings primary model supports manual refresh, preserves models on transient failure, and refreshes on server refresh_state', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 780 });
  await page.clock.install({ time: new Date('2026-12-19T13:00:00Z') });

  let push!: (event: ServerEvent) => void;
  let models: ModelOption[] = [...initialModels];
  let catalogCalls = 0;
  let failNextCatalog = false;

  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      push = (payload) => socket.send(JSON.stringify({ seq, correlation: null, payload }));
      switch (command.type) {
        case 'list_plugins':
          return { type: 'plugin_list', plugins: [plugin] };
        case 'list_providers':
          return { type: 'provider_list', pending_login: null, protocols: ['team'], providers: [agyProvider()] };
        case 'list_provider_models':
          catalogCalls += 1;
          if (failNextCatalog) {
            failNextCatalog = false;
            return { type: 'err', correlation: seq, message: 'Temporary ACP timeout' };
          }
          return { type: 'provider_models', provider_id: providerId, models };
        case 'get_agent_usage':
          return { type: 'agent_usage', provider_id: providerId, groups: sampleGroups };
      }
    },
  });

  await expect.poll(() => catalogCalls).toBe(1);

  // Open Settings -> Models.
  await page.getByRole('button', { name: 'Settings' }).click();
  const select = page.getByLabel('Primary Model');
  await expect(select).toBeVisible();
  await expect(select.locator('option')).toHaveText(['Gemini Neon']);

  const refreshBtn = page.getByRole('button', { name: 'Refresh model list' });
  await expect(refreshBtn).toBeVisible();
  await expectUnobstructed(refreshBtn);
  await expectNoHorizontalOverflow(page);

  // Transient failure during background refresh must preserve previously loaded models.
  failNextCatalog = true;
  await refreshBtn.click();
  await expect.poll(() => catalogCalls).toBe(2);
  await expect(select).toBeVisible();
  await expect(select.locator('option')).toHaveText(['Gemini Neon']);
  await expect(page.locator('.toast.error')).toHaveCount(0);

  // Subsequent manual refresh picks up the newly added model.
  models = [...initialModels, heliumModel];
  await refreshBtn.click();
  await expect.poll(() => catalogCalls).toBe(3);
  await expect(select.locator('option')).toHaveText(['Gemini Neon', 'Gemini Helium']);

  // Server refresh_state (e.g. after server restart/update) invalidates cached freshness and refreshes in background.
  const carbonModel: ModelOption = {
    id: 'gemini-4-carbon',
    name: 'Gemini Carbon',
    capabilities: null,
    cost_hint: null,
    reasoning_efforts: ['low', 'medium', 'high'],
    default_reasoning_effort: 'high',
  };
  models = [...initialModels, heliumModel, carbonModel];
  push({ type: 'refresh_state', updating: false });
  await expect.poll(() => catalogCalls).toBe(4);
  await expect(select.locator('option')).toHaveText(['Gemini Neon', 'Gemini Helium', 'Gemini Carbon']);
});
