import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { unzipSync } from 'fflate';
import {
  DEFAULT_SETTINGS,
  TUNING_GROUPS,
  type AppSettings,
  type PluginInfo,
  type PluginManifest,
} from '../src/lib/protocol/generated';
import {
  countDirtySettingsByTab,
  dirtySettingsTabs,
  discardSettingsTab,
  invalidSettingsTabs,
  searchSettingsIndex,
  SETTINGS_SEARCH_INDEX,
} from '../src/lib/settings-workbench';
import { fixtureSettings, openFixtureApp } from './app-fixture';
import { confirmCandidate } from './composition-events';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';

function loadBuiltChinesePlugin(): { manifest: PluginManifest; source: string } {
  const repoRoot = resolve(import.meta.dirname, '../../..');
  const zipPath = resolve(repoRoot, 'target/plugins/locale-zh-cn.zip');
  if (!existsSync(zipPath)) {
    execFileSync('bash', ['scripts/build-plugins.sh', 'locale-zh-cn'], {
      cwd: repoRoot,
      stdio: 'pipe',
    });
  }
  const files = unzipSync(new Uint8Array(readFileSync(zipPath)));
  const decoder = new TextDecoder();
  const manifest = JSON.parse(decoder.decode(files['plugin.json'])) as PluginManifest;
  const source = decoder.decode(files['client.js']);
  return { manifest, source };
}

async function openSettings(page: Page, options?: { plugins?: PluginInfo[]; pluginSources?: Record<string, string> }) {
  const saved: AppSettings[] = [];
  let settings = fixtureSettings();
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'save_settings') {
        const { type: _type, ...next } = command;
        saved.push(next);
        settings = next;
        return { type: 'ok', correlation: seq };
      }
      if (options?.plugins && command.type === 'list_plugins') {
        return { type: 'plugin_list', plugins: options.plugins };
      }
      if (options?.pluginSources && command.type === 'get_plugin_web') {
        const source = options.pluginSources[command.id];
        if (source) return { type: 'plugin_web', source };
      }
    },
  });
  await page.locator('.footer-settings-btn').click();
  await expect(page.locator('.settings-studio')).toBeVisible();
  return { saved, getSettings: () => settings };
}

test('settings-workbench pure logic tracks dirty counts, discards single tabs, and indexes all tuning groups', () => {
  const saved = fixtureSettings();
  const draft = structuredClone(saved);

  // Edit across all 5 editable tabs, including memory.reflection (belongs to models) vs memory.enabled (memory)
  draft.model_preference = 'Prefer low cost';
  draft.memory.reflection = { ...draft.memory.reflection, model_override: 'reflect-mini' };
  draft.default_workspace = '/tmp/polaris-workbench';
  draft.task_budget.max_steps = 40;
  draft.memory.enabled = false;
  draft.memory.reflection_timeout_secs = 0; // invalid
  draft.autonomous.collaboration_mode = 'balanced';
  draft.tuning.command_timeout_secs = 300;
  draft.execution_overrides = { 'custom-model': { format_repairs: 5 } };

  const counts = countDirtySettingsByTab(draft, saved);
  expect(counts).toEqual({
    models: 2,
    execution: 2,
    memory: 2,
    autonomous: 1,
    runtime: 2,
  });
  expect(dirtySettingsTabs(counts)).toEqual([
    'models',
    'execution',
    'memory',
    'autonomous',
    'runtime',
  ]);
  expect(invalidSettingsTabs(draft)).toEqual(['memory']);

  // Discarding models resets model_preference and memory.reflection while preserving memory.enabled
  const afterModelsDiscard = discardSettingsTab(draft, saved, 'models');
  expect(countDirtySettingsByTab(afterModelsDiscard, saved)).toEqual({
    models: 0,
    execution: 2,
    memory: 2,
    autonomous: 1,
    runtime: 2,
  });
  expect(afterModelsDiscard.memory.enabled).toBe(false);
  expect(afterModelsDiscard.memory.reflection).toEqual(saved.memory.reflection);

  // Discarding memory resets memory fields while preserving models' memory.reflection edit
  const afterMemoryDiscard = discardSettingsTab(draft, saved, 'memory');
  expect(countDirtySettingsByTab(afterMemoryDiscard, saved)).toEqual({
    models: 2,
    execution: 2,
    memory: 0,
    autonomous: 1,
    runtime: 2,
  });
  expect(afterMemoryDiscard.memory.reflection.model_override).toBe('reflect-mini');

  // Search index covers every TUNING_GROUPS group and field
  for (const group of TUNING_GROUPS) {
    expect(SETTINGS_SEARCH_INDEX.some((entry) => entry.id === `runtime.group.${group.key}`)).toBe(true);
    for (const field of group.fields) {
      expect(SETTINGS_SEARCH_INDEX.some((entry) => entry.id === `runtime.field.${field.key}`)).toBe(true);
    }
  }

  // Offline search restricts matches to connection & plugins tabs
  const onlineTheme = searchSettingsIndex('theme', { connected: true });
  expect(onlineTheme[0]?.entry.id).toBe('connection.theme');

  const offlineBudget = searchSettingsIndex('task_budget', { connected: false });
  expect(offlineBudget).toEqual([]);

  const offlineTheme = searchSettingsIndex('theme', { connected: false });
  expect(offlineTheme.length).toBeGreaterThan(0);
  expect(offlineTheme.every((m) => m.entry.tab === 'connection' || m.entry.tab === 'plugins')).toBe(true);
});

test('cross-tab search jumps via keyboard, auto-expands disclosures, highlights target, and protects IME composition', async ({ page }) => {
  await openSettings(page);

  const search = page.getByRole('combobox', { name: 'Search settings across all sections' });
  await expect(search).toBeVisible();

  // '/' shortcut focuses search when outside text inputs
  await page.locator('.settings-pane h1').click();
  await page.keyboard.press('/');
  await expect(search).toBeFocused();

  // IME confirming Enter does not trigger navigation prematurely
  await search.fill('theme');
  const listbox = page.locator('#settings-search-results');
  await expect(listbox).toBeVisible();
  await confirmCandidate(search);
  await expect(page.locator('[data-settings-tab="models"]')).toHaveAttribute('aria-current', 'page');

  // Arrow navigation + Enter selects Appearance -> jumps to connection tab and highlights theme card
  await search.press('ArrowDown');
  await search.press('ArrowUp');
  await search.press('Enter');
  await expect(page.locator('[data-settings-tab="connection"]')).toHaveAttribute('aria-current', 'page');
  const themeCard = page.locator('[data-settings-anchor="theme"]');
  await expect(themeCard).toBeVisible();
  await expect(themeCard).toHaveClass(/is-search-target/);
  await expect(search).toHaveValue('');

  // Cmd/Ctrl+F focuses search when outside text inputs; jump to collapsed Task Limits on execution tab
  await page.locator('.settings-pane h1').click();
  await page.keyboard.press('Control+f');
  await expect(search).toBeFocused();
  await search.fill('Task Limits');
  await expect(listbox.getByRole('option').first()).toContainText('Task Limits');
  await search.press('Enter');
  await expect(page.locator('[data-settings-tab="execution"]')).toHaveAttribute('aria-current', 'page');
  const taskLimits = page.locator('details[data-settings-anchor="task-limits"]');
  await expect(taskLimits).toHaveAttribute('open', '');
  await expect(taskLimits).toHaveClass(/is-search-target/);

  // Typing '/' inside a text field does NOT steal focus to settings search
  const workspaceInput = page.locator('#default-ws');
  await workspaceInput.focus();
  await page.keyboard.type('/repo');
  await expect(workspaceInput).toBeFocused();
  await expect(search).not.toBeFocused();

  // Jump to runtime tuning field auto-expands its collapsed group and focuses the input
  await search.focus();
  await search.fill('command_timeout_secs');
  await expect(listbox.getByRole('option').first()).toContainText('Command timeout');
  await search.press('Enter');
  await expect(page.locator('[data-settings-tab="runtime"]')).toHaveAttribute('aria-current', 'page');
  const commandsGroup = page.locator('details[data-runtime-group="commands"]');
  await expect(commandsGroup).toHaveAttribute('open', '');
  const cmdTimeoutInput = page.locator('#runtime-command_timeout_secs');
  await expect(cmdTimeoutInput).toBeVisible();
  await expect(cmdTimeoutInput).toBeFocused();

  // Jump to collapsed Memory Limits disclosure on memory tab
  await search.focus();
  await search.fill('reflection_timeout_secs');
  await search.press('Enter');
  await expect(page.locator('[data-settings-tab="memory"]')).toHaveAttribute('aria-current', 'page');
  const memoryLimits = page.locator('details[data-settings-anchor="memory-limits"]');
  await expect(memoryLimits).toHaveAttribute('open', '');
  await expect(page.locator('#mem-timeout')).toBeFocused();

  // Clear button & Escape close search without leaving Settings
  await search.focus();
  await search.fill('webhook');
  await expect(listbox).toBeVisible();
  await page.getByRole('button', { name: 'Clear settings search' }).click();
  await expect(search).toHaveValue('');
  await expect(listbox).toHaveCount(0);

  await search.fill('plugins');
  await expect(listbox).toBeVisible();
  await search.press('Escape');
  await expect(listbox).toHaveCount(0);
  await expect(search).toHaveValue('');
  await expect(page.locator('.settings-studio')).toBeVisible();
});

test('cross-tab search matches Simplified Chinese locale labels and keywords alongside English keys', async ({ page }) => {
  const { manifest, source } = loadBuiltChinesePlugin();
  const plugin: PluginInfo = {
    manifest,
    enabled: true,
    incompatible: false,
    config: {},
    error: null,
  };
  await openSettings(page, {
    plugins: [plugin],
    pluginSources: { [manifest.id]: source },
  });
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');

  const search = page.getByRole('combobox', { name: '跨页签搜索设置项' });
  await search.fill('任务预算');
  const listbox = page.locator('#settings-search-results');
  await expect(listbox.getByRole('option').first()).toContainText('任务限额');
  await search.press('Enter');
  await expect(page.locator('details[data-settings-anchor="task-limits"]')).toHaveAttribute('open', '');

  await search.focus();
  await search.fill('主题');
  await expect(listbox.getByRole('option').first()).toContainText('外观主题');
  await search.press('Enter');
  await expect(page.locator('[data-settings-anchor="theme"]')).toHaveClass(/is-search-target/);

  // English technical keys still work under zh-CN locale
  await search.focus();
  await search.fill('command_timeout_secs');
  await search.press('Enter');
  await expect(page.locator('details[data-runtime-group="commands"]')).toHaveAttribute('open', '');
});

test('per-tab dirty badges, persistent save footer across plugins/connection, single-tab revert, and discard all', async ({ page }) => {
  await openSettings(page);

  // Edit execution tab
  await page.locator('[data-settings-tab="execution"]').click();
  const wsInput = page.locator('#default-ws');
  const originalWs = await wsInput.inputValue();
  await wsInput.fill('/workspace/dirty-check');

  // Edit runtime tab
  await page.locator('[data-settings-tab="runtime"]').click();
  const replaceInput = page.locator('#runtime-replace_kib');
  await replaceInput.fill('96');

  // Sidebar displays amber dirty badges with counts on both tabs
  await expect(page.locator('[data-settings-tab="execution"] [data-dirty-count="1"]')).toBeVisible();
  await expect(page.locator('[data-settings-tab="runtime"] [data-dirty-count="1"]')).toBeVisible();

  // Save footer stays visible on Plugins and Connection tabs
  await page.locator('[data-settings-tab="plugins"]').click();
  const footer = page.locator('.settings-footer');
  await expect(footer).toBeVisible();
  await expect(footer.locator('[data-dirty-tab-jump="execution"]')).toBeVisible();
  await expect(footer.locator('[data-dirty-tab-jump="runtime"]')).toBeVisible();
  await expect(footer.getByRole('button', { name: 'Revert tab' })).toHaveCount(0);

  await page.locator('[data-settings-tab="connection"]').click();
  await expect(footer).toBeVisible();

  // Click dirty tab chip in footer to jump directly to execution tab
  await footer.locator('[data-dirty-tab-jump="execution"]').click();
  await expect(page.locator('[data-settings-tab="execution"]')).toHaveAttribute('aria-current', 'page');

  // Multi-tab dirty + current tab dirty -> Revert tab appears and reverts ONLY execution
  const revertTabBtn = footer.getByRole('button', { name: 'Revert tab' });
  await expect(revertTabBtn).toBeVisible();
  await revertTabBtn.click();

  await expect(wsInput).toHaveValue(originalWs);
  await expect(page.locator('[data-settings-tab="execution"] [data-dirty-count]')).toHaveCount(0);
  await expect(page.locator('[data-settings-tab="runtime"] [data-dirty-count="1"]')).toBeVisible();
  await expect(revertTabBtn).toHaveCount(0);

  // Validation error dot appears on runtime nav button when runtime field is invalid
  await page.locator('[data-settings-tab="runtime"]').click();
  await replaceInput.fill('999999');
  await expect(page.locator('[data-settings-tab="runtime"] [data-tab-invalid="runtime"]')).toBeVisible();
  await expect(footer.getByRole('button', { name: 'Save Settings' })).toBeDisabled();

  // Discard clears all remaining changes and hides save footer
  await footer.getByRole('button', { name: 'Discard' }).click();
  await expect(footer).toHaveCount(0);
  await expect(replaceInput).toHaveValue(String(DEFAULT_SETTINGS.tuning.replace_kib));
});

test('Cmd/Ctrl+S saves immediately and Back opens non-blocking inline exit confirmation', async ({ page }) => {
  const { saved } = await openSettings(page);

  let nativeDialogs = 0;
  page.on('dialog', async (dialog) => {
    nativeDialogs += 1;
    await dialog.dismiss();
  });

  await page.locator('[data-settings-tab="execution"]').click();
  const wsInput = page.locator('#default-ws');
  await wsInput.fill('/workspace/shortcut-saved');

  // Shortcut hint renders inside Save button without altering accessible name
  const saveBtn = page.getByRole('button', { name: 'Save Settings' });
  await expect(saveBtn.locator('.shortcut-kbd')).toBeVisible();

  // Ctrl+S saves immediately
  await page.keyboard.press('Control+s');
  await expect.poll(() => saved.length).toBe(1);
  expect(saved[0].default_workspace).toBe('/workspace/shortcut-saved');
  await expect(page.locator('.settings-footer')).toHaveCount(0);

  // Make unsaved edit and click Back -> inline confirmation without native dialog
  await wsInput.fill('/workspace/pending-exit');
  await expect(page.locator('.settings-footer')).toBeVisible();
  await page.getByRole('button', { name: 'Back', exact: true }).click();

  const confirmFooter = page.locator('.settings-footer[data-exit-confirm="true"]');
  await expect(confirmFooter).toBeVisible();
  await expect(page.locator('.settings-studio')).toBeVisible();
  expect(nativeDialogs).toBe(0);

  // Escape cancels exit confirmation and keeps user in Settings with edits intact
  await page.keyboard.press('Escape');
  await expect(confirmFooter).toHaveCount(0);
  await expect(page.locator('.settings-studio')).toBeVisible();
  await expect(wsInput).toHaveValue('/workspace/pending-exit');

  // Keep Editing also cancels confirmation
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(confirmFooter).toBeVisible();
  await confirmFooter.getByRole('button', { name: 'Keep Editing' }).click();
  await expect(confirmFooter).toHaveCount(0);
  await expect(page.locator('.settings-studio')).toBeVisible();

  // Discard & Exit leaves Settings without saving
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await confirmFooter.getByRole('button', { name: 'Discard & Exit' }).click();
  await expect(page.locator('.settings-studio')).toHaveCount(0);
  expect(saved.length).toBe(1);

  // Reopen Settings -> original saved value is intact; edit & Save & Exit persists and closes
  await page.locator('.footer-settings-btn').click();
  await page.locator('[data-settings-tab="execution"]').click();
  await expect(page.locator('#default-ws')).toHaveValue('/workspace/shortcut-saved');
  await page.locator('#default-ws').fill('/workspace/save-and-exit');
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await page.locator('.settings-footer[data-exit-confirm="true"]').getByRole('button', { name: 'Save & Exit' }).click();
  await expect.poll(() => saved.length).toBe(2);
  expect(saved[1].default_workspace).toBe('/workspace/save-and-exit');
  await expect(page.locator('.settings-studio')).toHaveCount(0);
  expect(nativeDialogs).toBe(0);
});

test('mobile viewport keeps search, dirty badges, persistent footer, and exit confirmation unobstructed without overflow', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 740 });
  await openFixtureApp(page);
  await page.getByRole('button', { name: 'Open sidebar' }).click();
  await expect.poll(() => page.locator('.sidebar').evaluate((el) => el.getBoundingClientRect().left)).toBe(0);
  await page.locator('.footer-settings-btn').click();
  await expect(page.locator('.settings-studio')).toBeVisible();

  const search = page.getByRole('combobox', { name: 'Search settings across all sections' });
  await expectUnobstructed(search);
  await search.fill('workspace');
  await expect(page.locator('#settings-search-results')).toBeVisible();
  await expectNoHorizontalOverflow(page);

  await search.press('Enter');
  await page.locator('#default-ws').fill('/workspace/mobile-edit');
  await page.locator('[data-settings-tab="connection"]').click();
  await expectUnobstructed(page.getByRole('button', { name: 'Save Settings' }));
  await expectNoHorizontalOverflow(page);

  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(page.locator('.settings-footer[data-exit-confirm="true"]')).toBeVisible();
  await expectUnobstructed(page.getByRole('button', { name: 'Save & Exit' }));
  await expectNoHorizontalOverflow(page);
});
