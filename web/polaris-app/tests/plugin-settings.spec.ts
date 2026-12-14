import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import type { PluginManifest } from '../src/lib/protocol/generated';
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
        return { type: 'plugin_list', plugins: [{ manifest, config, enabled: true, error: null }] };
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
