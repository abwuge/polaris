import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import type { PluginInfo, PluginManifest } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

test('editing one resource limit preserves the whole plugin configuration', async ({ page }) => {
  const path = resolve(import.meta.dirname, '../../../plugins/local-memory-embeddings/plugin.json');
  const manifest = JSON.parse(readFileSync(path, 'utf8')) as PluginManifest;
  const defaults = Object.fromEntries(manifest.settings.map(({ id, default: value }) => [id, value]));
  const original = { ...defaults, 'model-dir': '/private/weights' };
  let config: Record<string, string> = original;
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'list_plugins') {
        return { type: 'plugin_list', plugins: [{ manifest, config, enabled: true, incompatible: false, error: null }] };
      }
      if (command.type === 'set_plugin_config') {
        config = command.config;
        return { type: 'ok', correlation: seq };
      }
    },
  });
  await page.locator('.footer-settings-btn').click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Plugins' }).click();
  const cpu = page.getByLabel('CPU Threads', { exact: true });
  await expect(cpu).toHaveCount(0);
  const toggle = page.getByText('Plugin settings', { exact: true });
  await toggle.click();
  const save = page.getByRole('button', { name: 'Save Settings' });
  await expect(save).toBeDisabled();
  await expect(page.locator('.plugin-fields input')).toHaveCount(manifest.settings.length);
  const [min, max] = manifest.settings.find(({ id }) => id === 'cpu-threads')!.range!;
  await expect(cpu).toHaveAttribute('type', 'number');
  await expect(cpu).toHaveAttribute('min', String(min));
  await expect(cpu).toHaveAttribute('max', String(max));
  await expect(page.locator('.plugin-fields input[type="text"]')).toHaveValue(original['model-dir']);
  for (const invalid of ['', String(min - 1), '1.5', String(max + 1), '2e1']) {
    await cpu.fill(invalid);
    await expect(cpu).toHaveAttribute('aria-invalid', 'true');
    await expect(page.getByText(`Enter a whole number from ${min} to ${max}.`)).toBeVisible();
    await expect(save).toBeDisabled();
  }
  await cpu.fill('5');
  await expect(cpu).toHaveAttribute('aria-invalid', 'false');
  await toggle.click();
  await toggle.click();
  await expect(cpu).toHaveValue('5');
  await save.click();
  await expect.poll(() => config).toEqual({ ...original, 'cpu-threads': '5' });
  await expect(save).toBeDisabled();
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('button', { name: /Reset CPU Threads/ }).click();
  await expect(cpu).toHaveValue(defaults['cpu-threads']);
  await save.click();
  await expect.poll(() => config).toEqual(original);
  expect(await page.locator('.plugin-fields').evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
});

test('incompatible plugins stay visible and isolated, support replace-upgrade and uninstall', async ({ page }) => {
  const compatibleManifest: PluginManifest = {
    version: 3,
    id: 'antigravity-agent',
    name: 'Antigravity',
    description: 'Google subscription agent',
    kind: 'agent',
    agent: {
      protocol: 'antigravity',
      name: 'Antigravity',
      cost_description: 'Antigravity quota',
      native_resume: true,
      native_fork: true,
      local_memory_isolated: true,
    },
    account: {
      protocol: 'antigravity',
      name: 'Antigravity',
      login: 'Connect Antigravity',
      pending: 'Connecting...',
      usage_url: null,
      cost_description: 'Antigravity quota',
    },
    embedding_space: null,
    preview: null,
    locale: null,
    tool: null,
    settings: [
      { id: 'cli-status-seconds', label: 'Status timeout (s)', placeholder: '', default: '15', range: [1, 86400] },
    ],
    browser_extension: false,
  };

  let plugins: PluginInfo[] = [
    {
      manifest: {
        version: 3,
        id: 'antigravity-agent',
        name: 'Antigravity',
        description: 'Legacy Antigravity agent plugin',
        kind: 'agent',
        agent: null,
        account: null,
        embedding_space: null,
        preview: null,
        locale: null,
        tool: null,
        settings: [
          { id: 'stale-setting', label: 'Stale', placeholder: '', default: 'x' },
        ],
        browser_extension: false,
      },
      enabled: false,
      incompatible: true,
      config: {},
      error: '插件清单与声明类型不匹配：agent 插件缺少 agent 声明',
    },
    {
      manifest: {
        version: 2,
        id: 'broken-locale',
        name: 'broken-locale',
        description: '',
        kind: 'locale',
        agent: null,
        account: null,
        embedding_space: null,
        preview: null,
        locale: null,
        tool: null,
        settings: [],
        browser_extension: true,
      },
      enabled: false,
      incompatible: true,
      config: {},
      error: '插件清单版本（v2）与当前 Polaris（v3）不兼容',
    },
  ];

  const webRequests: string[] = [];
  const enableRequests: string[] = [];
  const removedIds: string[] = [];
  let uploadedChunks = 0;

  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'list_plugins') {
        return { type: 'plugin_list', plugins };
      }
      if (command.type === 'get_plugin_web') {
        webRequests.push(command.id);
        return { type: 'err', correlation: seq, message: 'incompatible' };
      }
      if (command.type === 'set_plugin_enabled') {
        enableRequests.push(command.id);
        return { type: 'err', correlation: seq, message: 'incompatible' };
      }
      if (command.type === 'begin_plugin_install') {
        uploadedChunks = 0;
        return { type: 'ok', correlation: seq };
      }
      if (command.type === 'upload_plugin_chunk') {
        uploadedChunks++;
        return { type: 'ok', correlation: seq };
      }
      if (command.type === 'finish_plugin_install') {
        plugins = plugins.map((entry) =>
          entry.manifest.id === 'antigravity-agent'
            ? {
                manifest: compatibleManifest,
                enabled: true,
                incompatible: false,
                config: { 'cli-status-seconds': '42' },
                error: null,
              }
            : entry,
        );
        return { type: 'plugin_installed', manifest: compatibleManifest, source: null };
      }
      if (command.type === 'remove_plugin') {
        removedIds.push(command.id);
        plugins = plugins.filter((entry) => entry.manifest.id !== command.id);
        return { type: 'ok', correlation: seq };
      }
    },
  });

  // Incompatible locale plugin must not trigger browser bundle loading or switch language.
  await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  expect(webRequests).toEqual([]);

  await page.locator('.footer-settings-btn').click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Plugins' }).click();

  const agRow = page.locator('.plugin-row').filter({ hasText: 'Antigravity' });
  await expect(agRow).toBeVisible();
  await expect(agRow.locator('.plugin-badge.incompatible')).toHaveText('Incompatible');
  await expect(agRow.locator('.plugin-error')).toContainText('agent');
  await expect(agRow.locator('.plugin-fields')).toHaveCount(0);

  const agSwitch = agRow.getByRole('switch');
  await expect(agSwitch).toBeDisabled();
  await expect(agSwitch).not.toBeChecked();

  const replaceBtn = agRow.getByRole('button', { name: 'Replace Antigravity' });
  await expect(replaceBtn).toBeVisible();
  await expect(replaceBtn).toBeEnabled();

  // Clicking Replace triggers file chooser and uploads the replacement ZIP.
  const [chooser] = await Promise.all([
    page.waitForEvent('filechooser'),
    replaceBtn.click(),
  ]);
  await chooser.setFiles({
    name: 'antigravity-agent.zip',
    mimeType: 'application/zip',
    buffer: Buffer.from('PK\x03\x04dummy-zip-payload'),
  });

  await expect.poll(() => uploadedChunks).toBe(1);
  await expect(page.getByRole('status')).toContainText('Plugin updated');
  await expect(agRow.locator('.plugin-badge.incompatible')).toHaveCount(0);
  await expect(agRow.getByRole('button', { name: 'Replace Antigravity' })).toHaveCount(0);
  await expect(agRow.getByRole('switch')).toBeEnabled();
  await expect(agRow.getByRole('switch')).toBeChecked();
  await expect(agRow.locator('.plugin-fields')).toBeVisible();

  // Uninstall still works cleanly on the remaining incompatible plugin.
  const brokenRow = page.locator('.plugin-row').filter({ hasText: 'broken-locale' });
  await expect(brokenRow.locator('.plugin-badge.incompatible')).toHaveText('Incompatible');
  await brokenRow.getByRole('button', { name: 'Uninstall broken-locale' }).click();
  await expect.poll(() => removedIds).toEqual(['broken-locale']);
  await expect(brokenRow).toHaveCount(0);

  expect(enableRequests).toEqual([]);
  expect(webRequests).toEqual([]);
});
