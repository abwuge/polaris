import { expect, test, type Page } from '@playwright/test';
import { DEFAULT_SETTINGS, FILE_LIMITS, TUNING_GROUPS, type AppSettings } from '../src/lib/protocol/generated';
import { reconnectDelayMs, requestTimeoutMs } from '../src/lib/runtime-settings';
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

test('runtime reflection pages and per-request timeout share one validated draft', async ({ page }) => {
  const saved = await runtime(page);
  const save = page.getByRole('button', { name: 'Save Settings' });
  await page.getByRole('searchbox').fill('reflection_page_kib');
  const budget = page.locator('#runtime-reflection_page_kib');
  await expect(budget).toHaveValue('32');
  await budget.fill('65537');
  await expect(save).toBeDisabled();
  await budget.fill('0');
  await expect(save).toBeEnabled();
  await budget.fill('16');
  await page.getByRole('searchbox').fill('reflection_recovery_pct');
  const recovery = page.locator('#runtime-reflection_recovery_pct');
  await expect(recovery).toHaveValue('50');
  await recovery.fill('101');
  await expect(save).toBeDisabled();
  await recovery.fill('0');
  await expect(save).toBeEnabled();
  await recovery.fill('60');
  await page.locator('[data-settings-tab="memory"]').click();
  await page.getByText('Recall & Reflection Limits', { exact: true }).click();
  const timeout = page.locator('#mem-timeout');
  await expect(timeout).toHaveValue(String(fixtureSettings().memory.reflection_timeout_secs));
  for (const invalid of ['', '0', '2.5']) {
    await timeout.fill(invalid);
    await expect(timeout).toHaveAttribute('aria-invalid', 'true');
    await expect(save).toBeDisabled();
  }
  await page.locator('[data-settings-tab="runtime"]').click();
  await page.getByRole('button', { name: 'Check Memory' }).click();
  await expect(timeout).toBeFocused();
  await timeout.fill('45');
  await save.click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].tuning.reflection_page_kib).toBe(16);
  expect(saved[0].tuning.reflection_recovery_pct).toBe(60);
  expect(saved[0].memory.reflection_timeout_secs).toBe(45);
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

test('runtime delegates request deadlines and retry backoff to the active policy', () => {
  const tuning = { ...fixtureSettings().tuning,
    client_request_secs: 2, client_provider_secs: 3, client_upload_secs: 4,
    reconnect_attempts: 3, reconnect_delay_ms: 100, reconnect_cap_ms: 150,
  };
  expect(requestTimeoutMs('get_settings', tuning)).toBe(2_000);
  expect(requestTimeoutMs('get_agent_usage', tuning)).toBe(3_000);
  expect(requestTimeoutMs('upload_plugin_chunk', tuning)).toBe(4_000);
  expect(requestTimeoutMs('finish_plugin_install', tuning)).toBe(4_000);
  expect([0, 1, 2, 3].map((i) => reconnectDelayMs(i, tuning))).toEqual([100, 150, 150, null]);
  expect(reconnectDelayMs(0, { ...tuning, reconnect_attempts: 0 })).toBeNull();
});

test('runtime reconnects retain the last settings through failed handshakes', async ({ page }) => {
  let disconnect!: () => Promise<void>;
  let attempts = 0;
  const settings = fixtureSettings();
  Object.assign(settings.tuning, { reconnect_attempts: 2, reconnect_delay_ms: 25, reconnect_cap_ms: 50 });
  await page.clock.install();
  await openFixtureApp(page, {
    connect(socket, attempt) {
      attempts = attempt;
      if (attempt === 1) disconnect = () => socket.close();
    },
    command(command, attempt, socket) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'hello' && attempt > 1) {
        void socket.close();
        return false;
      }
    },
  });
  await page.locator('.footer-settings-btn').click();
  await page.locator('[data-settings-tab="runtime"]').click();
  await page.getByRole('searchbox', { name: 'Search by name or key' }).fill('reconnect_attempts');
  await expect(page.locator('#runtime-reconnect_attempts')).toHaveValue('2');
  await disconnect();
  // 1 initial + 2 fast retries (25ms, 50ms) = 3 attempts quickly.
  await expect.poll(() => attempts, { timeout: 2_500 }).toBe(3);
  // After fast retries are exhausted, transitions to low-frequency background polling (20s),
  // so advancing 30s triggers 1 background probe instead of stopping forever or spinning rapidly.
  await page.clock.fastForward(30_000);
  await expect.poll(() => attempts, { timeout: 2_500 }).toBe(4);
});

test('autonomous collaboration style defaults to auto and persists selection', async ({ page }) => {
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
  await page.locator('[data-settings-tab="autonomous"]').click();

  const group = page.getByRole('radiogroup', { name: 'Collaboration style' });
  await expect(group.getByRole('radio', { name: 'Auto' })).toHaveAttribute('aria-checked', 'true');
  await expect(group.getByRole('radio', { name: 'Balanced' })).toHaveAttribute('aria-checked', 'false');
  await expect(group.getByRole('radio', { name: 'Preview' })).toHaveAttribute('aria-checked', 'false');

  await group.getByRole('radio', { name: 'Balanced' }).click();
  await expect(group.getByRole('radio', { name: 'Balanced' })).toHaveAttribute('aria-checked', 'true');

  await page.getByRole('button', { name: 'Save Settings' }).click();
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].autonomous.collaboration_mode).toBe('balanced');
});

