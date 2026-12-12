import { expect, test, type Page } from '@playwright/test';
import type { PluginInfo, ProviderListItem, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';

const providerId = 'layout-provider';
const plugin: PluginInfo = {
  enabled: true, config: {}, error: null,
  manifest: {
    id: 'team', name: 'Team', description: 'Agent fixture', version: 3, kind: 'agent',
    embedding_space: null, settings: [], browser_extension: false,
    account: {
      protocol: 'team', name: 'Team', login: '连接本机账号', pending: '正在连接本机账号',
      usage_url: null, cost_description: 'subscription',
    },
  },
};

function provider(ready: boolean): ProviderListItem {
  return {
    profile: { id: providerId, name: 'Team profile', protocol: 'team', endpoint: '', default_model: 'suite' },
    ready, has_key: false,
    account: { email: 'team-account@example.invalid', client_id: 'fixture', signed_in: ready, authorized: ready },
  };
}

async function openModels(page: Page) {
  if (await page.getByRole('button', { name: '打开侧边栏' }).isVisible()) {
    await page.getByRole('button', { name: '打开侧边栏' }).click();
  }
  await page.locator('.sidebar').getByRole('button', { name: '设置', exact: true }).click();
  await page.getByRole('button', { name: '模型与账号', exact: true }).click();
}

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
        case 'get_agent_usage':
          expect(command.provider_id).toBe(providerId);
          if (++usageCalls === 2) return { type: 'err', correlation: seq, message: '读取额度失败' };
          return { type: 'agent_usage', provider_id: providerId, groups: [{
            name: 'Team models', buckets: [
              { name: '每周', remaining_fraction: 0.9742, reset_time: '2026-12-20T00:00:00Z' },
              { name: '五小时', remaining_fraction: 0, reset_time: null },
              { name: '每日', remaining_fraction: null, reset_time: null },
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
  await expect(page.getByRole('button', { name: '打开登录页' })).toHaveCount(0);
  expect(await page.evaluate(() => sessionStorage.getItem('external'))).toBeNull();

  ready = true;
  push({ type: 'providers_changed' });
  push({ type: 'account_login_finished', provider_id: providerId, error: null });
  await page.getByRole('button', { name: /Team profile.*已连接/ }).click();
  const disclosure = page.getByText('订阅余量', { exact: true });
  await expect(disclosure).toBeVisible();
  expect(usageCalls).toBe(0);
  await disclosure.click();
  const weekly = page.getByRole('meter', { name: 'Team models 每周' });
  await expect(weekly).toHaveAttribute('aria-valuetext', '97.4%');
  await expect(page.getByRole('meter', { name: 'Team models 五小时' })).toHaveAttribute('aria-valuetext', '0%');
  await expect(page.getByText('未知', { exact: true })).toBeVisible();
  await expect(page.locator('time[datetime="2026-12-20T00:00:00Z"]')).toContainText('重置');
  const refresh = page.getByRole('button', { name: '刷新订阅余量' });
  await expectUnobstructed(refresh);
  await expectNoHorizontalOverflow(page);
  await refresh.click();
  await expect(page.getByText('读取额度失败')).toBeVisible();
  await expect(weekly).toHaveCount(0);
  await refresh.click();
  await expect(weekly).toBeVisible();
  expect(usageCalls).toBe(3);

  const disconnect = page.getByRole('button', { name: '断开连接', exact: true });
  await expectUnobstructed(disconnect);
  await disconnect.click();
  await expect(page.getByText('Polaris 已断开连接，本机账号仍保持登录。')).toBeVisible();
  await expect(disclosure).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Team profile.*已断开/ })).toBeVisible();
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
  await expect(page.getByRole('button', { name: '打开登录页' })).toBeVisible();
  expect(await page.evaluate(() => sessionStorage.getItem('external'))).toBe(loginUrl);
  await page.getByRole('button', { name: '取消登录' }).click();
  await expect(page.getByRole('button', { name: '打开登录页' })).toHaveCount(0);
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
          return { type: 'provider_models', provider_id: providerId, models: [{
            id: 'suite', name: 'Team Suite', capabilities: null, cost_hint: null,
            reasoning_efforts: ['fast', 'careful'], default_reasoning_effort: 'fast',
          }] };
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
  const trigger = page.getByRole('button', { name: /切换主模型/ });
  const pin = page.getByRole('switch', { name: '所有角色使用此模型和强度' });
  await trigger.click();
  await expect(pin).not.toBeChecked();
  await pin.check();
  await expect(pin).toBeChecked();
  await page.keyboard.press('Escape');
  await expect(trigger).toContainText('全员');
  await trigger.hover();
  await page.getByRole('slider', { name: '思考强度', exact: true }).press('End');
  await expect(trigger).toContainText('careful');
  const submit = async () => {
    await page.getByRole('textbox', { name: '任务目标' }).fill('model assignment');
    await page.getByRole('button', { name: '开始任务' }).click();
    await expect(page.getByRole('button', { name: '运行详情' })).toBeVisible();
  };
  await submit();
  await page.getByRole('button', { name: /^新建任务/ }).click();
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
