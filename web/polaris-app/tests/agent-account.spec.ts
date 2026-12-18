import { expect, test } from '@playwright/test';
import type { AccountLoginMode, AgentUsageGroup, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';
import { agentModels, openModels, plugin, provider, providerId } from './agent-fixture';

const sampleGroups: AgentUsageGroup[] = [
  {
    name: 'Gemini',
    models: ['Team Suite (High)', 'Team Suite (Low)'],
    buckets: [
      { name: '5-hour', remaining_fraction: 0.964, reset_time: '2026-12-20T00:00:00Z' },
      { name: 'Weekly', remaining_fraction: 0.9742, reset_time: '2026-12-24T00:00:00Z' },
    ],
  },
  {
    name: 'Claude',
    models: ['Specialized model'],
    buckets: [
      { name: '每周', remaining_fraction: 0.82, reset_time: '2026-12-24T01:00:00Z' },
      { name: '5 小时', remaining_fraction: 0, reset_time: '2026-12-20T01:00:00Z' },
      { name: '每日', remaining_fraction: null, reset_time: null },
    ],
  },
];

for (const width of [1280, 390]) test(`auto-loaded quota renders across settings, model menu and sidebar at ${width}px`, async ({ page }) => {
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
          return { type: 'agent_usage', provider_id: providerId, groups: sampleGroups };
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
  // Quota loads automatically and shows compact inline summary on the provider card.
  await expect.poll(() => usageCalls).toBe(1);
  const inlineQuota = page.locator('.provider-quota-inline');
  await expect(inlineQuota).toBeVisible();
  await expect(inlineQuota).toContainText('96%');
  await expect(inlineQuota).toContainText('0%');

  // Detail panel opens with Subscription Quota already expanded (no disclosure click needed).
  await card.click();
  await expect(page.getByRole('heading', { name: 'Subscription Quota' })).toBeVisible();
  const weekly = page.getByRole('meter', { name: 'Gemini Weekly' });
  await expect(weekly).toHaveAttribute('aria-valuetext', '97.4%');
  await expect(page.getByRole('meter', { name: 'Gemini 5-hour' })).toHaveAttribute('aria-valuetext', '96.4%');
  await expect(page.getByRole('meter', { name: 'Claude 5 小时' })).toHaveAttribute('aria-valuetext', '0%');
  await expect(page.getByRole('meter', { name: 'Claude 每周' })).toHaveAttribute('aria-valuetext', '82%');
  await expect(page.getByText('Unknown', { exact: true })).toBeVisible();
  await expect(page.locator('time[datetime="2026-12-20T00:00:00Z"]')).toContainText('Resets');

  const refresh = page.getByRole('button', { name: 'Refresh subscription quota' });
  await expectUnobstructed(refresh);
  await expectNoHorizontalOverflow(page);

  // Refresh failure stays isolated to usage panel & card without polluting global error toast.
  await refresh.click();
  await expect(page.getByText('Failed to load quota')).toBeVisible();
  await expect(page.locator('.toast.error')).toHaveCount(0);
  await expect(weekly).toHaveCount(0);
  await expect(page.locator('.usage-error').getByRole('button', { name: 'Re-authorize' })).toBeVisible();
  await expect(page.locator('.provider-quota-inline.is-error')).toContainText('Quota unavailable');

  // Retry recovers quota cleanly.
  await page.locator('.usage-error').getByRole('button', { name: 'Retry' }).click();
  await expect(weekly).toBeVisible();
  expect(usageCalls).toBe(3);

  // Return to workbench: verify TaskModelMenu trigger & popup and sidebar quota strip.
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  await expect(trigger).toContainText('Team Suite');
  await expect(trigger.locator('.trigger-quota-pct')).toHaveText('96%');
  await expectUnobstructed(trigger);
  await expectNoHorizontalOverflow(page);

  await trigger.click();
  const popup = page.locator('.task-control-popup');
  await expect(popup.locator('.menu-quota-summary')).toContainText('5h 96%');
  await expect(popup.locator('.menu-quota-summary')).toContainText('Wk 97%');
  await expect(popup.locator('.menu-quota-summary')).toContainText('Wk 82%');
  await expect(popup.locator('.menu-quota-bucket.depleted')).toContainText('5h 0%');
  const popupRefresh = popup.getByRole('button', { name: 'Refresh subscription quota' });
  await expectUnobstructed(popupRefresh);
  await popupRefresh.click();
  await expect.poll(() => usageCalls).toBe(4);
  await page.keyboard.press('Escape');

  // Sidebar quota strip navigates straight to Models settings.
  if (await page.getByRole('button', { name: 'Open sidebar' }).isVisible()) {
    await page.getByRole('button', { name: 'Open sidebar' }).click();
  }
  const sidebarQuota = page.locator('.sidebar-quota');
  await expect(sidebarQuota).toBeVisible();
  await expect(sidebarQuota).toContainText('Team profile');
  await expect(sidebarQuota).toContainText('96%');
  await expectUnobstructed(sidebarQuota);
  await expectNoHorizontalOverflow(page);
  await sidebarQuota.click();
  await expect(page.getByRole('button', { name: /Team profile.*Connected/ })).toBeVisible();

  // Disconnect unbinds only Polaris and removes quota surfaces.
  await page.getByRole('button', { name: /Team profile.*Connected/ }).click();
  const disconnect = page.getByRole('button', { name: 'Disconnect', exact: true });
  await expectUnobstructed(disconnect);
  await disconnect.click();
  await expect(page.getByText('Polaris disconnected; local account remains signed in.')).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Subscription Quota' })).toHaveCount(0);
  await expect(page.locator('.provider-quota-inline')).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Team profile.*Disconnected/ })).toBeVisible();
});

for (const width of [1280, 390]) test(`in-app login supports browser/code mode switching, code submission and account switching at ${width}px`, async ({ page }) => {
  await page.setViewportSize({ width, height: 780 });
  const openedUrls: string[] = [];
  await page.addInitScript(() => {
    const opened: string[] = [];
    (window as unknown as { __openedUrls?: string[] }).__openedUrls = opened;
    window.__POLARIS_OPEN_EXTERNAL__ = (url: string) => { opened.push(url); };
  });
  const loginCalls: Array<{ provider_id: string | null; mode?: AccountLoginMode }> = [];
  const submittedCodes: string[] = [];
  let ready = false;
  let email = 'first@example.invalid';
  let usageCalls = 0;
  let push!: (event: ServerEvent) => void;
  const browserUrl = 'https://auth.example.invalid/oauth?mode=browser&state=abc1234567890';
  const codeUrl = 'https://auth.example.invalid/oauth?mode=code&state=xyz9876543210';

  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      push = (payload) => socket.send(JSON.stringify({ seq, correlation: null, payload }));
      switch (command.type) {
        case 'list_plugins':
          return { type: 'plugin_list', plugins: [plugin] };
        case 'list_providers':
          return {
            type: 'provider_list',
            pending_login: null,
            protocols: ['team'],
            providers: ready
              ? [{
                  ...provider(true),
                  account: { email, client_id: 'fixture', signed_in: true, authorized: true },
                }]
              : [],
          };
        case 'begin_account_login':
          loginCalls.push({ provider_id: command.provider_id, mode: command.mode });
          if (command.mode === 'code') {
            return { type: 'account_login_started', url: codeUrl, needs_code: true };
          }
          return {
            type: 'account_login_started',
            url: browserUrl,
            needs_code: false,
            detected_email: 'local@example.invalid',
          };
        case 'submit_account_login_code':
          submittedCodes.push(command.code);
          ready = true;
          email = 'remote@example.invalid';
          queueMicrotask(() => {
            push({ type: 'providers_changed' });
            push({ type: 'account_login_finished', provider_id: providerId, error: null });
          });
          return { type: 'ok', correlation: seq };
        case 'list_provider_models':
          return { type: 'provider_models', provider_id: providerId, models: agentModels };
        case 'get_agent_usage':
          usageCalls++;
          return { type: 'agent_usage', provider_id: providerId, groups: sampleGroups };
        case 'cancel_account_login':
          return { type: 'ok', correlation: seq };
      }
    },
  });

  await openModels(page);
  await page.getByRole('button', { name: '连接本机账号' }).click();

  // Browser mode displays detected email, URL box, copy icon, Open Login Page, and auto-opens URL.
  await expect(page.getByText('Connecting local@example.invalid')).toBeVisible();
  await expect(page.locator('.login-url')).toHaveText(browserUrl);
  const copyBtn = page.getByRole('button', { name: 'Copy login URL' });
  const openBtn = page.getByRole('button', { name: 'Open Login Page' });
  await expectUnobstructed(copyBtn);
  await expectUnobstructed(openBtn);
  await expectNoHorizontalOverflow(page);
  openedUrls.push(...await page.evaluate(() => (window as unknown as { __openedUrls: string[] }).__openedUrls));
  expect(openedUrls).toEqual([browserUrl]);

  // Switch to Auth Code mode: does NOT auto-open external browser, shows code form.
  const codeTab = page.getByRole('button', { name: 'Auth Code', exact: true });
  await expectUnobstructed(codeTab);
  await codeTab.click();
  await expect.poll(() => loginCalls.length).toBe(2);
  expect(loginCalls[1]).toEqual({ provider_id: null, mode: 'code' });
  await expect(page.locator('.login-url')).toHaveText(codeUrl);
  expect(await page.evaluate(() => (window as unknown as { __openedUrls: string[] }).__openedUrls)).toEqual([browserUrl]);

  // Empty submit shows inline validation error without sending command.
  const codeInput = page.getByRole('textbox', { name: 'Authorization code or callback URL' });
  const verifyBtn = page.getByRole('button', { name: 'Verify', exact: true });
  await expectUnobstructed(verifyBtn);
  await expectNoHorizontalOverflow(page);
  await verifyBtn.click();
  await expect(page.getByText('Enter an authorization code or callback URL.')).toBeVisible();
  expect(submittedCodes).toEqual([]);

  // Submitting code via Enter completes login and triggers usage refresh.
  await codeInput.fill('  http://localhost:8080/callback?code=auth-42  ');
  await codeInput.press('Enter');
  await expect.poll(() => submittedCodes.length).toBe(1);
  expect(submittedCodes).toEqual(['http://localhost:8080/callback?code=auth-42']);

  const card = page.getByRole('button', { name: /Team profile.*Connected/ });
  await expect(card).toContainText('remote@example.invalid');
  await expect.poll(() => usageCalls).toBe(1);

  // Switch Account button on connected agent starts browser login flow.
  await card.click();
  const switchBtn = page.getByRole('button', { name: 'Switch Account', exact: true });
  await expectUnobstructed(switchBtn);
  await switchBtn.click();
  await expect.poll(() => loginCalls.length).toBe(3);
  expect(loginCalls[2]).toEqual({ provider_id: null, mode: 'browser' });
  await expect(page.getByText('Connecting local@example.invalid')).toBeVisible();
  await expectNoHorizontalOverflow(page);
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
  await expect(page.getByRole('button', { name: 'Auth Code' })).toHaveCount(0);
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

test('quota auto-refreshes after task completion, retains sidebar quota on transient error, and refreshes when stale', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 780 });
  await page.clock.install({ time: new Date('2026-12-19T23:00:00Z') });
  let push!: (event: ServerEvent) => void;
  let usageCalls = 0;
  let nextGroups: AgentUsageGroup[] = sampleGroups;
  let failNext = false;

  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      push = (payload) => socket.send(JSON.stringify({ seq, correlation: null, payload }));
      switch (command.type) {
        case 'list_plugins':
          return { type: 'plugin_list', plugins: [plugin] };
        case 'list_providers':
          return { type: 'provider_list', pending_login: null, protocols: ['team'], providers: [provider(true)] };
        case 'list_provider_models':
          return { type: 'provider_models', provider_id: providerId, models: agentModels };
        case 'get_agent_usage':
          usageCalls += 1;
          if (failNext) {
            failNext = false;
            return { type: 'err', correlation: seq, message: 'Temporary CLI hiccup' };
          }
          return { type: 'agent_usage', provider_id: providerId, groups: nextGroups };
      }
    },
  });

  const sidebarQuota = page.locator('.sidebar-quota');
  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  await expect(sidebarQuota).toContainText('96%');
  await expect(trigger.locator('.trigger-quota-pct')).toHaveText('96%');
  expect(usageCalls).toBe(1);

  // Task completion pushes both task_status_changed and alert; frontend debounces into one refresh.
  nextGroups = [
    {
      name: 'Gemini',
      models: ['Team Suite (High)', 'Team Suite (Low)'],
      buckets: [
        { name: '5-hour', remaining_fraction: 0.72, reset_time: '2026-12-20T00:00:00Z' },
        { name: 'Weekly', remaining_fraction: 0.91, reset_time: '2026-12-24T00:00:00Z' },
      ],
    },
  ];
  push({ type: 'task_status_changed', task_id: 'layout-task-0', status: 'succeeded' });
  push({
    type: 'alert',
    alert_id: 'alert-quota-refresh',
    kind: 'task_completed',
    payload: { task_id: 'layout-task-0', status: 'succeeded' },
  });
  await page.clock.runFor(400);
  await expect.poll(() => usageCalls).toBe(2);
  await expect(sidebarQuota).toContainText('72%');
  await expect(trigger.locator('.trigger-quota-pct')).toHaveText('72%');

  // Opening menu while fresh (<60s) does not trigger redundant fetch.
  await trigger.click();
  await expect(page.locator('.task-control-popup')).toBeVisible();
  expect(usageCalls).toBe(2);
  await page.keyboard.press('Escape');

  // Advancing past 60s TTL triggers automatic refresh when opening model menu.
  nextGroups = [
    {
      name: 'Gemini',
      models: ['Team Suite (High)', 'Team Suite (Low)'],
      buckets: [
        { name: '5-hour', remaining_fraction: 0.65, reset_time: '2026-12-20T00:00:00Z' },
      ],
    },
  ];
  await page.clock.fastForward(65_000);
  await trigger.click();
  await expect.poll(() => usageCalls).toBe(3);
  await expect(sidebarQuota).toContainText('65%');
  await page.keyboard.press('Escape');

  // Transient refresh failure preserves the last valid sidebar quota instead of wiping it out.
  failNext = true;
  push({ type: 'task_status_changed', task_id: 'layout-task-1', status: 'failed' });
  await page.clock.runFor(400);
  await expect.poll(() => usageCalls).toBe(4);
  await expect(sidebarQuota).toBeVisible();
  await expect(sidebarQuota).toContainText('65%');
});
