import { expect, test } from '@playwright/test';
import type { AutonomousItem, AutonomousSnapshot, Command } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';

test.use({ reducedMotion: 'reduce' });

function makeItem(overrides: Partial<AutonomousItem> = {}): AutonomousItem {
  return {
    id: overrides.id ?? 'item-1',
    kind: overrides.kind ?? 'done',
    status: overrides.status ?? 'active',
    workspace: overrides.workspace ?? '/workspace/polaris',
    task_id: overrides.task_id === undefined ? 'patrol-task-1' : overrides.task_id,
    title: overrides.title ?? 'Cleaned stale cache key',
    summary: overrides.summary ?? 'Verified with unit tests.',
    cost_summary: overrides.cost_summary ?? null,
    preview_artifact_id: overrides.preview_artifact_id ?? null,
    preview_html: overrides.preview_html ?? null,
    quick_replies: overrides.quick_replies ?? [],
    commit_sha: overrides.commit_sha ?? null,
    unread: overrides.unread ?? true,
    created_at: '2026-12-19T04:00:00Z',
    updated_at: '2026-12-19T04:00:00Z',
  };
}

function makeSnapshot(items: AutonomousItem[]): AutonomousSnapshot {
  return {
    settings: {
      ...fixtureSettings().autonomous,
      enabled: true,
      onboarding_dismissed: true,
      launchpad_style: 'orbit',
    },
    items,
    needs_onboarding: false,
    onboarding_task_id: null,
    host: null,
    providers: [],
    today_autonomous_tokens: 0,
  };
}

test('marks unread cards read on direct click and renders done items as a quiet strip with neutral Mark read', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  let items: AutonomousItem[] = [
    makeItem({
      id: 'preview-1',
      kind: 'preview',
      title: 'Sidebar grouping preview',
      summary: 'Review proposed layout.',
      preview_html: '<p>Preview</p>',
      unread: true,
    }),
    makeItem({
      id: 'done-1',
      kind: 'done',
      title: 'Fixed flaky reconnect test',
      summary: 'Landed in background and passed cargo test.',
      commit_sha: 'abcdef123456',
      unread: true,
    }),
    makeItem({
      id: 'done-2',
      kind: 'done',
      title: 'Trimmed unused locale key',
      summary: 'Clean hygiene commit.',
      unread: true,
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items) };
      }
      if (command.type === 'act_on_autonomous_item') {
        actions.push(command);
        if (command.action === 'open') {
          items = items.map((item) =>
            item.id === command.id ? { ...item, unread: false } : item,
          );
          const updated = items.find((item) => item.id === command.id)!;
          return { type: 'autonomous_item_updated', item: updated, started_task_id: null };
        }
        if (command.action === 'accept' || command.action === 'dismiss' || command.action === 'revert') {
          const target = items.find((item) => item.id === command.id)!;
          const updated: AutonomousItem = {
            ...target,
            status: command.action === 'accept' ? 'accepted' : command.action === 'revert' ? 'reverted' : 'dismissed',
            unread: false,
          };
          items = items.filter((item) => item.id !== command.id);
          return { type: 'autonomous_item_updated', item: updated, started_task_id: null };
        }
      }
    },
  });

  // Unread badge counts all 3 active unread items initially.
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('3');

  // Only preview/topic cards float in Orbit; done items stay in the quiet strip below composer.
  await expect(page.locator('.orbit-bubble')).toHaveCount(1);
  await expect(page.locator('.orbit-bubble')).toContainText('Sidebar grouping preview');
  await expect(page.locator('[data-autonomous-done-strip] [data-autonomous-done-item]')).toHaveCount(2);

  // Clicking an unread Orbit bubble directly marks it read immediately.
  await page.locator('.orbit-bubble').first().click();
  await expect(page.getByRole('dialog', { name: 'Sidebar grouping preview' })).toBeVisible();
  await expect.poll(() => actions.some((a) => a.id === 'preview-1' && a.action === 'open')).toBe(true);
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('2');
  await page.keyboard.press('Escape');

  // Clicking a done item in the quiet strip marks it read and opens the modal with Mark read (no Dismiss).
  await page.locator('[data-autonomous-done-item="done-1"] .done-chip-main').click();
  const doneDialog = page.getByRole('dialog', { name: 'Fixed flaky reconnect test' });
  await expect(doneDialog).toBeVisible();
  await expect.poll(() => actions.some((a) => a.id === 'done-1' && a.action === 'open')).toBe(true);
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('1');

  await expect(doneDialog.getByRole('button', { name: 'Mark read' })).toBeVisible();
  await expect(doneDialog.getByRole('button', { name: 'Open', exact: true })).toBeVisible();
  await expect(doneDialog.getByRole('button', { name: 'Revert' })).toBeVisible();
  await expect(doneDialog.getByRole('button', { name: 'Dismiss' })).toHaveCount(0);

  // Clicking Mark read archives done-1 with action="accept" (never negative "dismiss").
  await doneDialog.getByRole('button', { name: 'Mark read' }).click();
  await expect(doneDialog).toHaveCount(0);
  await expect(page.locator('[data-autonomous-done-item="done-1"]')).toHaveCount(0);
  expect(actions).toContainEqual(expect.objectContaining({ id: 'done-1', action: 'accept' }));
  expect(actions.some((a) => a.action === 'dismiss')).toBe(false);

  // Clicking the inline quick-ack check button on done-2 clears it directly without opening a modal.
  await page.locator('[data-autonomous-done-ack="done-2"]').click();
  await expect(page.locator('[data-autonomous-done-strip]')).toHaveCount(0);
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveCount(0);
  expect(actions).toContainEqual(expect.objectContaining({ id: 'done-2', action: 'accept' }));

  expect(pageErrors).toEqual([]);
});
