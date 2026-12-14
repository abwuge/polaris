import { expect, test, type Page } from '@playwright/test';
import { DEFAULT_SETTINGS, FILE_LIMITS, TUNING_GROUPS, type AppSettings } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';

async function runtime(page: Page) {
  const saved: AppSettings[] = [];
  let settings = fixtureSettings();
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'save_settings') {
        const { type, ...next } = command;
        saved.push(next);
        settings = next;
        return { type: 'ok', correlation: seq };
      }
    },
  });
  await page.locator('.footer-settings-btn').click();
  await page.locator('[data-settings-tab="runtime"]').click();
  return saved;
}

test('runtime renders every declared limit with its effective default and constraints', async ({ page }) => {
  await runtime(page);
  const groups = page.locator('[data-runtime-group]');
  await expect(groups).toHaveCount(TUNING_GROUPS.length);
  for (const group of TUNING_GROUPS) {
    const section = page.locator(`[data-runtime-group="${group.key}"]`);
    if (await section.getAttribute('open') === null) await section.locator('summary').first().click();
    await expect(section.getByRole('spinbutton')).toHaveCount(group.fields.length);
    const actual = await section.locator('input[type=number]').evaluateAll((inputs: HTMLInputElement[]) =>
      inputs.map(({ id, min, max, value }) => [id, Number(min), Number(max), Number(value)]));
    expect(actual).toEqual(group.fields.map(({ key, min, max }) =>
      ['runtime-' + key, min, max, DEFAULT_SETTINGS.tuning[key]]));
  }
  await expect(page.locator('.settings-footer')).toHaveCount(0);
});

test('search, validate and save one shared draft with exact-model prompt overrides', async ({ page }) => {
  const saved = await runtime(page);
  const save = page.getByRole('button', { name: 'Save Settings' });
  await page.getByLabel('Default prompt profile', { exact: true }).selectOption('generic');
  await page.getByText('Per-model prompt profiles', { exact: true }).click();
  await page.getByLabel('Exact model ID').fill('  layout-model  ');
  await page.getByLabel('Profile for this model').selectOption('gemini');
  await page.getByRole('button', { name: 'Add model profile' }).click();
  await page.getByLabel('Exact model ID').fill('layout-model');
  await expect(page.getByRole('button', { name: 'Add model profile' })).toBeDisabled();
  const search = page.getByRole('searchbox', { name: 'Search by name or key' });
  await search.fill('MAX_RETRIES');
  const field = page.locator('#runtime-max_retries');
  await expect(page.getByRole('spinbutton')).toHaveCount(1);
  for (const invalid of ['', '-1', '2.5', '200']) {
    await field.fill(invalid);
    await expect(field).toHaveAttribute('aria-invalid', 'true');
    await expect(save).toBeDisabled();
  }
  await page.locator('[data-settings-tab="execution"]').click();
  await expect(save).toBeDisabled();
  await page.getByRole('button', { name: 'Check Runtime' }).click();
  await expect(field).toBeFocused();
  await field.fill('0');
  await save.click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0]).toEqual({
    ...fixtureSettings(), prompt_overrides: { 'layout-model': 'gemini' },
    tuning: { ...DEFAULT_SETTINGS.tuning, max_retries: 0, prompt_profile: 'generic' },
  });
  await page.getByRole('switch', { name: 'Changed only' }).check();
  await expect(page.getByRole('spinbutton')).toHaveCount(1);
  await page.getByRole('button', { name: /Reset Retries per model request/ }).click();
  await page.getByRole('button', { name: 'Remove profile for layout-model' }).click();
  await page.getByRole('button', { name: 'Discard' }).click();
  await expect(field).toHaveValue('0');
  await expect(page.getByLabel('layout-model', { exact: true })).toHaveValue('gemini');
});

test('file limits use the same bounds as the server and total size covers a single file', async ({ page }) => {
  await runtime(page);
  await page.locator('[data-settings-tab="execution"]').click();
  for (const [key, limit] of Object.entries(FILE_LIMITS)) {
    await expect(page.locator('#files-' + key.replaceAll('_', '-'))).toHaveAttribute('max', String(limit));
  }
  await page.locator('#files-max-file-mib').fill('35');
  await page.locator('#files-max-total-mib').fill('32');
  await expect(page.getByRole('button', { name: 'Save Settings' })).toBeDisabled();
  await page.locator('#files-max-total-mib').fill('36');
  await expect(page.getByRole('button', { name: 'Save Settings' })).toBeEnabled();
});

test('mobile navigation, notes and save controls stay reachable', async ({ page }) => {
  await runtime(page);
  await page.setViewportSize({ width: 390, height: 740 });
  await page.locator('[data-settings-tab="memory"]').click();
  const tab = page.locator('[data-settings-tab="runtime"]');
  await tab.click();
  await expectUnobstructed(tab, { scroll: false });
  const hint = page.locator('[data-runtime-group="tools"] .info-hint-trigger').last();
  await hint.focus();
  await expect(page.locator('[role="tooltip"]').filter({ hasText: 'replace_kib' })).toBeVisible();
  await page.locator('#runtime-replace_kib').fill('16');
  await expectUnobstructed(page.getByRole('button', { name: 'Save Settings' }));
  await expectNoHorizontalOverflow(page);
});
