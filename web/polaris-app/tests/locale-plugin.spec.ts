import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import { unzipSync } from 'fflate';
import type { PluginInfo, PluginManifest } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

function loadBuiltChinesePlugin(): { manifest: PluginManifest; source: string; entries: string[] } {
  const repoRoot = resolve(import.meta.dirname, '../../..');
  const zipPath = resolve(repoRoot, 'target/plugins/locale-zh-cn.zip');
  if (!existsSync(zipPath)) {
    execFileSync('bash', ['scripts/build-plugins.sh', 'locale-zh-cn'], { cwd: repoRoot, stdio: 'pipe' });
  }
  const files = unzipSync(new Uint8Array(readFileSync(zipPath)));
  const decoder = new TextDecoder();
  const manifest = JSON.parse(decoder.decode(files['plugin.json'])) as PluginManifest;
  const source = decoder.decode(files['client.js']);
  return { manifest, source, entries: Object.keys(files).sort() };
}

test('core UI defaults to pure English without any locale plugin installed', async ({ page }) => {
  await openFixtureApp(page);

  await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  const nav = page.getByRole('navigation', { name: 'Main navigation' });
  await expect(nav.getByRole('button', { name: 'Tasks', exact: true })).toBeVisible();
  await expect(nav.getByRole('button', { name: 'Todos', exact: true })).toBeVisible();
  await expect(page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true })).toBeVisible();
  await expect(page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true })).toBeVisible();
  await expect(page.locator('[data-section="recent"] .major-header')).toHaveText('Recent');
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Start Task' })).toBeVisible();

  await page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Connection & Appearance' }).click();
  const select = page.locator('#ui-language');
  await expect(select).toHaveValue('en');
  await expect(select.locator('option')).toHaveText(['English']);
});

test('built Chinese locale plugin translates UI, persists language switching, and falls back to English when disabled', async ({ page }) => {
  const { manifest, source, entries } = loadBuiltChinesePlugin();
  expect(manifest.id).toBe('locale-zh-cn');
  expect(manifest.kind).toBe('locale');
  expect(manifest.browser_extension).toBe(true);
  expect(manifest.locale).toEqual({ locale: 'zh-CN', native_name: '简体中文' });
  expect(entries).toEqual(['client.js', 'plugin.json']);

  let enabled = true;
  const makePlugin = (): PluginInfo => ({
    manifest,
    enabled,
    config: {},
    error: null,
  });

  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'list_plugins') {
        return { type: 'plugin_list', plugins: [makePlugin()] };
      }
      if (command.type === 'get_plugin_web' && command.id === manifest.id) {
        return { type: 'plugin_web', source };
      }
      if (command.type === 'set_plugin_enabled' && command.id === manifest.id) {
        enabled = command.enabled;
        return { type: 'ok', correlation: seq };
      }
    },
  });

  // Single enabled server locale plugin auto-activates Simplified Chinese
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
  const zhNav = page.getByRole('navigation', { name: '主导航' });
  await expect(zhNav.getByRole('button', { name: '任务', exact: true })).toBeVisible();
  await expect(zhNav.getByRole('button', { name: '待办', exact: true })).toBeVisible();
  await expect(page.locator('.sidebar').getByRole('button', { name: '记忆', exact: true })).toBeVisible();
  await expect(page.locator('.sidebar').getByRole('button', { name: '设置', exact: true })).toBeVisible();
  await expect(page.locator('[data-section="recent"] .major-header')).toHaveText('最近');
  await expect(page.getByRole('textbox', { name: '任务目标' })).toBeVisible();
  await expect(page.getByRole('button', { name: '开始任务' })).toBeVisible();

  // Switch back to English in Connection & Appearance and verify persistence across reload
  await page.locator('.sidebar').getByRole('button', { name: '设置', exact: true }).click();
  await page.getByRole('navigation', { name: '设置分类' }).getByRole('button', { name: '运行参数' }).click();
  await expect(page.getByLabel('默认提示词策略', { exact: true })).toHaveValue('auto');
  await page.getByRole('searchbox', { name: '按名称或参数名搜索' }).fill('查询向量');
  await expect(page.getByRole('spinbutton', { name: '查询向量缓存条数' })).toBeVisible();
  await page.getByRole('navigation', { name: '设置分类' }).getByRole('button', { name: '连接与外观' }).click();
  const select = page.locator('#ui-language');
  await expect(select).toHaveValue('zh-CN');
  await expect(select.locator('option')).toHaveText(['English', '简体中文']);

  await select.selectOption('en');
  await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  await expect(page.getByRole('navigation', { name: 'Settings sections' })).toBeVisible();

  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  await expect(page.getByRole('button', { name: 'Start Task' })).toBeVisible();

  // Switch back to Chinese and verify persistence across reload
  await page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Connection & Appearance' }).click();
  await page.locator('#ui-language').selectOption('zh-CN');
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
  await expect(page.getByRole('navigation', { name: '设置分类' })).toBeVisible();

  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
  await expect(page.getByRole('button', { name: '开始任务' })).toBeVisible();

  // Disabling the locale plugin immediately falls back to English
  await page.locator('.sidebar').getByRole('button', { name: '设置', exact: true }).click();
  await page.getByRole('navigation', { name: '设置分类' }).getByRole('button', { name: '插件' }).click();
  const disableToggle = page.getByRole('switch', { name: /简体中文/ });
  await expect(disableToggle).toBeChecked();
  await disableToggle.click();

  await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  await expect(page.getByRole('navigation', { name: 'Settings sections' })).toBeVisible();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Connection & Appearance' }).click();
  await expect(page.locator('#ui-language')).toHaveValue('en');
  await expect(page.locator('#ui-language option')).toHaveText(['English']);

  // Re-enabling the locale plugin re-activates Simplified Chinese
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Plugins' }).click();
  const enableToggle = page.getByRole('switch', { name: /Simplified Chinese/ });
  await expect(enableToggle).not.toBeChecked();
  await enableToggle.click();
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
  await expect(page.getByRole('navigation', { name: '设置分类' })).toBeVisible();
  await expect(page.getByRole('switch', { name: /简体中文/ })).toBeChecked();
});

test('same-ID locale updates replace stale translations without refetching unchanged bundles', async ({ page }) => {
  const { manifest, source } = loadBuiltChinesePlugin();
  const current = '反思页恢复阈值';
  const previous = '旧版反思页阈值';
  let active = source.replace(current, previous);
  expect(active).not.toBe(source);
  let downloads = 0;
  let lists = 0;
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') {
        lists++;
        const web_sha256 = createHash('sha256').update(active).digest('hex');
        const info = { manifest, enabled: true, config: {}, error: null, web_sha256 };
        return { type: 'plugin_list', plugins: [info] };
      }
      if (command.type === 'get_plugin_web' && command.id === manifest.id) {
        downloads++;
        return { type: 'plugin_web', source: active };
      }
    },
  });
  async function checkLabel(label: string) {
    await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
    await page.locator('.footer-settings-btn').click();
    await page.locator('[data-settings-tab="runtime"]').click();
    await page.getByRole('searchbox').fill('reflection_recovery_pct');
    await expect(page.getByRole('spinbutton', { name: label, exact: true })).toHaveValue('50');
  }
  await checkLabel(previous);
  expect(downloads).toBe(1);
  active = source;
  await page.reload();
  await checkLabel(current);
  expect(downloads).toBe(2);
  const before = lists;
  await page.reload();
  await expect.poll(() => lists).toBeGreaterThan(before);
  await checkLabel(current);
  expect(downloads).toBe(2);
});
