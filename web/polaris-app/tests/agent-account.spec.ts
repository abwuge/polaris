import { expect, test } from '@playwright/test';
import type { ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';
import { agentModels, openModels, plugin, provider, providerId } from './agent-fixture';

for (const width of [1280, 390]) test(`local sign-in shows quota on demand and disconnects only Polaris at ${width}px`, async ({ page }) => {
  await page.setViewportSize({ width, height: 780 });
  await page.addInitScript(() => {
    window.__POLARIS_OPEN_EXTERNAL__ = (url: string) => { sessionStorage.setItem('external', String(url)); };
  });
  let ready: boolean | undefined;
  let push!: (event: ServerEvent) => void;
  let usageCalls = 0;
  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      push = (payload) => socket.send(JSON.stringify({ seq, correlation: null, payload }));
      switch (command.type) {
        case 'list_plugins':
          return { type: 'plugin_list', plugins: [plugin] };
        case 'list_providers':
          return { type: 'provider_list', pending_login: null, protocols: ['team'],
            providers: ready === undefined ? [] : [provider(ready)] };
        case 'begin_account_login':
          expect(command.protocol).toBe('team');
          return { type: 'account_login_started', url: null };
        case 'list_provider_models':
          return { type: 'provider_models', provider_id: providerId, models: agentModels };
        case 'get_agent_usage':
          expect(command.provider_id).toBe(providerId);
          if (++usageCalls === 2) return { type: 'err', correlation: seq, message: 'Failed to load quota' };
          return { type: 'agent_usage', provider_id: providerId, groups: [{
            name: 'Team models', buckets: [
              { name: 'Weekly', remaining_fraction: 0.9742, reset_time: '2026-12-20T00:00:00Z' },
              { name: '5-hour', remaining_fraction: 0, reset_time: null },
              { name: 'Daily', remaining_fraction: null, reset_time: null },
            ],
          }] };
        case 'sign_out_account':
          expect(command.provider_id).toBe(providerId);
          ready = false;
          queueMicrotask(() => push({ type: 'providers_changed' }));
          return { type: 'account_signed_out', revocation_confirmed: false };
      }
    },
  });
  await openModels(page);
  await page.getByRole('button', { name: '连接本机账号' }).click();
  await expect(page.getByText('正在连接本机账号')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Open Login Page' })).toHaveCount(0);
  expect(await page.evaluate(() => sessionStorage.getItem('external'))).toBeNull();

  ready = true;
  push({ type: 'providers_changed' });
  push({ type: 'account_login_finished', provider_id: providerId, error: null });
  const card = page.getByRole('button', { name: /Team profile.*Connected/ });
  await expect(card.getByText('Team profile', { exact: true })).toHaveCount(1);
  await expect(card).toContainText('Team Suite');
  await card.click();
  const disclosure = page.getByText('Subscription Quota', { exact: true });
  await expect(disclosure).toBeVisible();
  expect(usageCalls).toBe(0);
  await disclosure.click();
  const weekly = page.getByRole('meter', { name: 'Team models Weekly' });
  await expect(weekly).toHaveAttribute('aria-valuetext', '97.4%');
  await expect(page.getByRole('meter', { name: 'Team models 5-hour' })).toHaveAttribute('aria-valuetext', '0%');
  await expect(page.getByText('Unknown', { exact: true })).toBeVisible();
  await expect(page.locator('time[datetime="2026-12-20T00:00:00Z"]')).toContainText('Resets');
  const refresh = page.getByRole('button', { name: 'Refresh subscription quota' });
  await expectUnobstructed(refresh);
  await expectNoHorizontalOverflow(page);
  await refresh.click();
  await expect(page.getByText('Failed to load quota')).toBeVisible();
  await expect(weekly).toHaveCount(0);
  await refresh.click();
  await expect(weekly).toBeVisible();
  expect(usageCalls).toBe(3);

  const disconnect = page.getByRole('button', { name: 'Disconnect', exact: true });
  await expectUnobstructed(disconnect);
  await disconnect.click();
  await expect(page.getByText('Polaris disconnected; local account remains signed in.')).toBeVisible();
  await expect(disclosure).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Team profile.*Disconnected/ })).toBeVisible();
});

test('account plugins with a browser login retain the external authorization link', async ({ page }) => {
  const loginUrl = 'https://account.invalid/authorize';
  await page.addInitScript(() => {
    window.__POLARIS_OPEN_EXTERNAL__ = (url: string) => { sessionStorage.setItem('external', url); };
  });
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      switch (command.type) {
        case 'list_plugins':
          return { type: 'plugin_list', plugins: [{ ...plugin, manifest: { ...plugin.manifest, kind: 'account' } }] };
        case 'list_providers':
          return { type: 'provider_list', pending_login: null, protocols: ['team'], providers: [] };
        case 'begin_account_login':
          return { type: 'account_login_started', url: loginUrl };
        case 'cancel_account_login':
          return { type: 'ok', correlation: seq };
      }
    },
  });
  await openModels(page);
  await page.getByRole('button', { name: '连接本机账号' }).click();
  await expect(page.getByRole('button', { name: 'Open Login Page' })).toBeVisible();
  expect(await page.evaluate(() => sessionStorage.getItem('external'))).toBe(loginUrl);
  await page.getByRole('button', { name: 'Cancel Login' }).click();
  await expect(page.getByRole('button', { name: 'Open Login Page' })).toHaveCount(0);
});

test('pinning all roles preserves the selected model and effort for just this task', async ({ page }) => {
  const submitted: unknown[] = [];
  const writes: string[] = [];
  await openFixtureApp(page, {
    command(command) {
      switch (command.type) {
        case 'list_plugins':
          return { type: 'plugin_list', plugins: [plugin] };
        case 'list_providers':
          return { type: 'provider_list', pending_login: null, protocols: ['team'], providers: [provider(true)] };
        case 'list_provider_models':
          return { type: 'provider_models', provider_id: providerId, models: agentModels };
        case 'set_primary_model':
        case 'save_settings':
          writes.push(command.type);
          break;
        case 'start_task':
          submitted.push(command.reasoning);
          return { type: 'task_started', task_id: 'layout-task-0' };
      }
    },
  });
  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  const pin = page.getByRole('switch', { name: 'Apply to all roles' });
  await trigger.click();
  await expect(pin).not.toBeChecked();
  await pin.check();
  await expect(pin).toBeChecked();
  await page.keyboard.press('Escape');
  await expect(trigger.locator('[data-all-roles="true"]')).toBeVisible();
  await expect(trigger).toHaveAccessibleName(/all roles/);
  await trigger.hover();
  await page.getByRole('slider', { name: 'Reasoning effort', exact: true }).press('End');
  await expect(trigger).toHaveAttribute('data-effort', 'careful');
  const submit = async () => {
    await page.getByRole('textbox', { name: 'Task goal' }).fill('model assignment');
    await page.getByRole('button', { name: 'Start Task' }).click();
    await expect(page.getByRole('button', { name: 'Run Details' })).toBeVisible();
  };
  await submit();
  await page.getByRole('button', { name: /^New Task/ }).click();
  await trigger.click();
  await expect(pin).not.toBeChecked();
  await page.keyboard.press('Escape');
  await submit();
  expect(submitted).toEqual([
    { provider_id: providerId, model: 'suite', effort: 'careful', all_roles: true },
    { provider_id: providerId, model: 'suite', effort: 'careful' },
  ]);
  expect(writes).toEqual([]);
});
