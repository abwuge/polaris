import { expect, test } from '@playwright/test';
import type { AutonomousItem, AutonomousLaunchpadStyle, AutonomousSnapshot, Command } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';

test.use({ reducedMotion: 'reduce' });

function makeItem(overrides: Partial<AutonomousItem> = {}): AutonomousItem {
  return {
    id: overrides.id ?? 'item-1',
    kind: overrides.kind ?? 'preview',
    status: overrides.status ?? 'active',
    workspace: overrides.workspace === undefined ? '/workspace/polaris' : overrides.workspace,
    task_id: overrides.task_id === undefined ? 'patrol-task-1' : overrides.task_id,
    title: overrides.title ?? 'Preview card',
    summary: overrides.summary ?? 'Summary for preview card.',
    cost_summary: overrides.cost_summary ?? null,
    preview_artifact_id: overrides.preview_artifact_id ?? null,
    preview_html: overrides.preview_html ?? '<!doctype html><body><p>Preview</p></body>',
    quick_replies: overrides.quick_replies ?? [],
    commit_sha: overrides.commit_sha ?? null,
    unread: overrides.unread ?? true,
    created_at: overrides.created_at ?? '2026-12-20T01:00:00Z',
    updated_at: overrides.updated_at ?? '2026-12-20T01:00:00Z',
  };
}

function makeSnapshot(
  items: AutonomousItem[],
  launchpadStyle: AutonomousLaunchpadStyle = 'orbit',
): AutonomousSnapshot {
  return {
    settings: {
      ...fixtureSettings().autonomous,
      enabled: true,
      onboarding_dismissed: true,
      launchpad_style: launchpadStyle,
    },
    items,
    needs_onboarding: false,
    onboarding_task_id: null,
    host: null,
    providers: [],
    today_autonomous_tokens: 0,
  };
}

test('switches between multiple ask cards, pins asks in tray, and supports undoable ask dismiss', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  let items: AutonomousItem[] = [
    makeItem({
      id: 'ask-1',
      kind: 'ask',
      workspace: '/workspace/mcp-target-ops',
      title: 'Unlock 1Password for security fixes',
      summary: '4 fixes ready to sign.',
      quick_replies: ['Sign now', 'Later'],
      preview_html: null,
    }),
    makeItem({
      id: 'ask-2',
      kind: 'ask',
      workspace: '/workspace/polaris',
      title: 'Confirm draft persistence rollout',
      summary: 'Ready to commit draft persistence.',
      quick_replies: ['Proceed'],
      preview_html: null,
    }),
    makeItem({
      id: 'preview-1',
      kind: 'preview',
      workspace: '/workspace/polaris',
      title: 'Launchpad triage preview',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items, 'tray') };
      }
      if (command.type === 'act_on_autonomous_item') {
        actions.push(command);
        const target = items.find((item) => item.id === command.id)!;
        items = items.filter((item) => item.id !== command.id);
        return {
          type: 'autonomous_item_updated',
          item: { ...target, status: command.action === 'accept' ? 'accepted' : 'dismissed', unread: false },
          started_task_id: null,
        };
      }
    },
  });

  // Speech bubble shows 1/2 counter and switches cleanly to the second ask.
  const bubble = page.locator('.speech-bubble');
  await expect(bubble.locator('[data-autonomous-ask-counter]')).toHaveText('1/2');
  await expect(bubble).toContainText('Unlock 1Password for security fixes');
  await expect(bubble).toContainText('mcp-target-ops');

  await bubble.locator('[data-autonomous-ask-next]').click();
  await expect(bubble.locator('[data-autonomous-ask-counter]')).toHaveText('2/2');
  await expect(bubble).toContainText('Confirm draft persistence rollout');
  await expect(bubble).toContainText('polaris');

  await bubble.locator('[data-autonomous-ask-prev]').click();
  await expect(bubble.locator('[data-autonomous-ask-counter]')).toHaveText('1/2');

  // Tray includes both asks pinned at the top ahead of preview cards.
  await page.locator('[data-autonomous-tray-trigger]').click();
  const drawer = page.locator('[data-autonomous-tray-drawer]');
  await expect(drawer).toBeVisible();
  const rows = drawer.locator('[data-autonomous-tray-row]');
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toHaveAttribute('data-autonomous-tray-row', 'ask-1');
  await expect(rows.nth(1)).toHaveAttribute('data-autonomous-tray-row', 'ask-2');
  await expect(rows.nth(2)).toHaveAttribute('data-autonomous-tray-row', 'preview-1');
  await drawer.getByRole('button', { name: 'Close' }).click();

  // Dismissing ask-1 advances immediately to ask-2 and offers Undo before committing.
  await bubble.locator('.speech-tools button').nth(1).click();
  await expect(bubble).toContainText('Confirm draft persistence rollout');
  await expect(bubble.locator('[data-autonomous-ask-counter]')).toHaveCount(0);
  await expect(page.locator('[data-autonomous-undo-toast]')).toBeVisible();
  expect(actions).toHaveLength(0);

  // Clicking Undo restores ask-1 without sending any backend dismissal.
  await page.locator('[data-autonomous-undo-btn]').click();
  await expect(bubble.locator('[data-autonomous-ask-counter]')).toHaveText('1/2');
  await expect(bubble).toContainText('Unlock 1Password for security fixes');
  expect(actions).toHaveLength(0);

  // Dismissing again and closing the toast commits immediately.
  await bubble.locator('.speech-tools button').nth(1).click();
  await page.locator('[data-autonomous-undo-commit]').click();
  await expect.poll(() => actions.some((a) => a.id === 'ask-1' && a.action === 'dismiss')).toBe(true);
  await expect(bubble).toContainText('Confirm draft persistence rollout');

  expect(pageErrors).toEqual([]);
});

test('caps Orbit bubbles adaptively by viewport and opens full triage drawer from overflow capsule', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const items: AutonomousItem[] = Array.from({ length: 12 }, (_, idx) =>
    makeItem({
      id: `p-${idx + 1}`,
      kind: idx % 3 === 0 ? 'topic' : 'preview',
      workspace: idx < 6 ? '/workspace/polaris' : idx < 9 ? '/workspace/mcp-target-ops' : '/workspace/minecraft-server',
      title: `Card #${idx + 1}`,
      unread: idx < 4,
    }),
  );

  await page.setViewportSize({ width: 1280, height: 800 });
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items, 'orbit') };
      }
    },
  });

  // Desktop viewport caps Orbit bubbles to 6–8 (7 or 8 depending on sidebar width) with overflow pill.
  const overflowBtn = page.locator('[data-autonomous-orbit-overflow]');
  await expect(overflowBtn).toBeVisible();
  const desktopCount = await page.locator('.orbit-bubble').count();
  expect(desktopCount).toBeGreaterThanOrEqual(6);
  expect(desktopCount).toBeLessThanOrEqual(8);
  await expect(overflowBtn).toContainText(`+${12 - desktopCount}`);

  // Clicking overflow capsule opens the triage drawer directly inside Orbit mode.
  await overflowBtn.click();
  const drawer = page.locator('[data-autonomous-tray-drawer]');
  await expect(drawer).toBeVisible();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(12);
  await drawer.getByRole('button', { name: 'Close' }).click();

  // Narrow viewport tightens Orbit cap to 3–4 bubbles and updates overflow count.
  await page.setViewportSize({ width: 700, height: 680 });
  await expect.poll(async () => page.locator('.orbit-bubble').count()).toBeLessThanOrEqual(4);
  const narrowCount = await page.locator('.orbit-bubble').count();
  expect(narrowCount).toBeGreaterThanOrEqual(3);
  await expect(overflowBtn).toContainText(`+${12 - narrowCount}`);

  expect(pageErrors).toEqual([]);
});

test('filters tray by workspace and unread, supports inline dismiss, batch cleanup preserving asks, and undo', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  let items: AutonomousItem[] = [
    makeItem({
      id: 'ask-polaris',
      kind: 'ask',
      workspace: '/workspace/polaris',
      title: 'Ask in polaris',
      unread: true,
      preview_html: null,
    }),
    makeItem({
      id: 'p-polaris-1',
      kind: 'preview',
      workspace: '/workspace/polaris',
      title: 'Polaris unread preview',
      unread: true,
    }),
    makeItem({
      id: 'p-polaris-2',
      kind: 'topic',
      workspace: '/workspace/polaris',
      title: 'Polaris read topic',
      unread: false,
      preview_html: null,
    }),
    makeItem({
      id: 'p-mc-1',
      kind: 'preview',
      workspace: '/workspace/minecraft-server',
      title: 'Minecraft whitelist audit',
      unread: true,
    }),
    makeItem({
      id: 'done-mc-1',
      kind: 'done',
      workspace: '/workspace/minecraft-server',
      title: 'Minecraft backup verified',
      unread: false,
      preview_html: null,
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items, 'tray') };
      }
      if (command.type === 'act_on_autonomous_item') {
        actions.push(command);
        const target = items.find((item) => item.id === command.id)!;
        items = items.filter((item) => item.id !== command.id);
        return {
          type: 'autonomous_item_updated',
          item: { ...target, status: command.action === 'accept' ? 'accepted' : 'dismissed', unread: false },
          started_task_id: null,
        };
      }
    },
  });

  await page.locator('[data-autonomous-tray-trigger]').click();
  const drawer = page.locator('[data-autonomous-tray-drawer]');
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(5);

  // Filter by polaris workspace -> 3 items (1 ask, 1 preview, 1 topic).
  await drawer.locator('[data-autonomous-filter-ws="/workspace/polaris"]').click();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(3);

  // Toggle unread filter -> 2 items (ask-polaris, p-polaris-1).
  await drawer.locator('[data-autonomous-filter-unread]').click();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(2);

  // Turn off unread filter so both polaris non-ask items are shown, then batch dismiss.
  await drawer.locator('[data-autonomous-filter-unread]').click();
  await expect(drawer.locator('[data-autonomous-batch-dismiss]')).toContainText('Dismiss 2');
  await drawer.locator('[data-autonomous-batch-dismiss]').click();

  // Ask in polaris is preserved; the 2 non-ask polaris items vanish with Undo toast.
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(1);
  await expect(drawer.locator('[data-autonomous-tray-row="ask-polaris"]')).toBeVisible();
  await expect(page.locator('[data-autonomous-undo-toast]')).toBeVisible();
  expect(actions).toHaveLength(0);

  // Clicking Undo keeps the drawer open and restores the 2 items.
  await page.locator('[data-autonomous-undo-btn]').click();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(3);
  expect(actions).toHaveLength(0);

  // Batch dismiss again and commit immediately -> only the 2 polaris non-ask items are dismissed.
  await drawer.locator('[data-autonomous-batch-dismiss]').click();
  await page.locator('[data-autonomous-undo-commit]').click();
  await expect.poll(() => actions.length).toBe(2);
  expect(actions.map((a) => a.id).sort()).toEqual(['p-polaris-1', 'p-polaris-2']);
  expect(actions.every((a) => a.action === 'dismiss')).toBe(true);

  // Switch back to All -> ask-polaris + 2 minecraft items remain; inline dismiss p-mc-1 works.
  await drawer.locator('[data-autonomous-filter-ws="all"]').click();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(3);
  await drawer.locator('[data-autonomous-tray-dismiss="p-mc-1"]').click();
  await expect(drawer.locator('[data-autonomous-tray-row="p-mc-1"]')).toHaveCount(0);
  await page.locator('[data-autonomous-undo-commit]').click();
  await expect.poll(() => actions.some((a) => a.id === 'p-mc-1' && a.action === 'dismiss')).toBe(true);

  expect(pageErrors).toEqual([]);
});

test('supports continuous modal triage with Prev/Next, arrow keys, input focus guard, and auto-advance after dismiss', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  let items: AutonomousItem[] = [
    makeItem({
      id: 'card-1',
      kind: 'preview',
      workspace: '/workspace/polaris',
      title: 'First triage card',
      preview_html: '<!doctype html><body><p>Preview 1</p></body>',
      unread: true,
    }),
    makeItem({
      id: 'card-2',
      kind: 'preview',
      workspace: '/workspace/mcp-target-ops',
      title: 'Second triage card',
      preview_html: '<!doctype html><body><p>Preview 2</p></body>',
      unread: true,
    }),
    makeItem({
      id: 'card-3',
      kind: 'topic',
      workspace: '/workspace/minecraft-server',
      title: 'Third triage card',
      summary: 'Topic suggestion body.',
      preview_html: null,
      unread: true,
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items, 'orbit') };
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
        const target = items.find((item) => item.id === command.id)!;
        items = items.filter((item) => item.id !== command.id);
        return {
          type: 'autonomous_item_updated',
          item: { ...target, status: 'dismissed', unread: false },
          started_task_id: null,
        };
      }
    },
  });

  // Open first card from Orbit.
  await page.locator('.orbit-bubble', { hasText: 'First triage card' }).click();
  const dialog = page.locator('.auto-modal');
  await expect(dialog).toBeVisible();
  await expect(dialog.locator('[data-autonomous-modal-counter]')).toHaveText('1/3');
  await expect(dialog.locator('h2')).toHaveText('First triage card');

  // ArrowRight steps to card-2 and marks it read.
  await page.keyboard.press('ArrowRight');
  await expect(dialog.locator('[data-autonomous-modal-counter]')).toHaveText('2/3');
  await expect(dialog.locator('h2')).toHaveText('Second triage card');
  await expect.poll(() => actions.some((a) => a.id === 'card-2' && a.action === 'open')).toBe(true);

  // Focusing note input prevents ArrowLeft/ArrowRight from switching cards.
  const noteInput = dialog.locator('.decision-note-input');
  await noteInput.focus();
  await noteInput.fill('abc');
  await page.keyboard.press('ArrowLeft');
  await expect(dialog.locator('h2')).toHaveText('Second triage card');

  // Header Prev button steps back to card-1.
  await dialog.locator('[data-autonomous-modal-prev]').click();
  await expect(dialog.locator('h2')).toHaveText('First triage card');
  await expect(dialog.locator('[data-autonomous-modal-counter]')).toHaveText('1/3');

  // Dismissing card-1 automatically advances to card-2 (now 1/2).
  await dialog.getByRole('button', { name: 'Dismiss' }).click();
  await expect.poll(() => actions.some((a) => a.id === 'card-1' && a.action === 'dismiss')).toBe(true);
  await expect(dialog.locator('h2')).toHaveText('Second triage card');
  await expect(dialog.locator('[data-autonomous-modal-counter]')).toHaveText('1/2');

  // Dismissing card-2 advances to card-3 (last card -> counter hides).
  await dialog.getByRole('button', { name: 'Dismiss' }).click();
  await expect.poll(() => actions.some((a) => a.id === 'card-2' && a.action === 'dismiss')).toBe(true);
  await expect(dialog.locator('h2')).toHaveText('Third triage card');
  await expect(dialog.locator('[data-autonomous-modal-counter]')).toHaveCount(0);

  // Dismissing the last card closes the modal.
  await dialog.getByRole('button', { name: 'Dismiss' }).click();
  await expect.poll(() => actions.some((a) => a.id === 'card-3' && a.action === 'dismiss')).toBe(true);
  await expect(dialog).toHaveCount(0);

  expect(pageErrors).toEqual([]);
});

test('supports inline quick-dismiss and expanded workspace filtering in Dock mode', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  let items: AutonomousItem[] = [
    makeItem({ id: 'd-1', workspace: '/workspace/polaris', title: 'Dock polaris 1' }),
    makeItem({ id: 'd-2', workspace: '/workspace/polaris', title: 'Dock polaris 2' }),
    makeItem({ id: 'd-3', workspace: '/workspace/mcp-target-ops', title: 'Dock mcp 1' }),
    makeItem({ id: 'd-4', workspace: '/workspace/mcp-target-ops', title: 'Dock mcp 2' }),
    makeItem({ id: 'd-5', workspace: '/workspace/polaris', title: 'Dock polaris 3' }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items, 'dock') };
      }
      if (command.type === 'act_on_autonomous_item') {
        actions.push(command);
        const target = items.find((item) => item.id === command.id)!;
        items = items.filter((item) => item.id !== command.id);
        return {
          type: 'autonomous_item_updated',
          item: { ...target, status: 'dismissed', unread: false },
          started_task_id: null,
        };
      }
    },
  });

  await expect(page.locator('[data-autonomous-dock-item]')).toHaveCount(4);
  await page.locator('.dock-more').click();
  await expect(page.locator('[data-autonomous-dock-item]')).toHaveCount(5);

  // Filter expanded dock to mcp-target-ops -> 2 chips.
  await page.locator('.dock-filters button', { hasText: 'mcp-target-ops' }).click();
  await expect(page.locator('[data-autonomous-dock-item]')).toHaveCount(2);

  // Inline quick-dismiss on Dock chip with Undo commit.
  await page.locator('[data-autonomous-dock-dismiss="d-3"]').click();
  await expect(page.locator('[data-autonomous-dock-item]')).toHaveCount(1);
  await page.locator('[data-autonomous-undo-commit]').click();
  await expect.poll(() => actions.some((a) => a.id === 'd-3' && a.action === 'dismiss')).toBe(true);

  expect(pageErrors).toEqual([]);
});

test('surfaces verified pending-signing worktrees and triggers one-click batch signing', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const retried: string[][] = [];
  let pendingSigning = [
    {
      task_id: 'task-sign-1',
      title: 'Harden artifact-preview CSP',
      workspace: '/workspace/polaris',
      repo_root: '/workspace/polaris',
      target_branch: 'main',
      subject: 'fix(preview): harden CSP',
      detail: 'waiting for commit signature',
      autonomous: true,
      queued_at: '2026-12-21T07:30:00Z',
    },
    {
      task_id: 'task-sign-2',
      title: 'Fix SSE line buffer limit',
      workspace: '/workspace/polaris',
      repo_root: '/workspace/polaris',
      target_branch: 'main',
      subject: 'fix(responses): bound SSE line buffer',
      detail: 'waiting for commit signature',
      autonomous: true,
      queued_at: '2026-12-21T07:35:00Z',
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return {
          type: 'autonomous_snapshot',
          snapshot: {
            ...makeSnapshot([], 'orbit'),
            pending_signing: pendingSigning,
          },
        };
      }
      if (command.type === 'retry_pending_integrations') {
        retried.push(command.task_ids);
        const queuedIds = command.task_ids.length
          ? command.task_ids
          : pendingSigning.map((item) => item.task_id);
        pendingSigning = pendingSigning.filter((item) => !queuedIds.includes(item.task_id));
        return {
          type: 'pending_integrations_queued',
          task_ids: queuedIds,
        };
      }
    },
  });

  const trigger = page.locator('[data-autonomous-signing-trigger]');
  await expect(trigger).toBeVisible();
  await expect(trigger).toContainText('2');
  await trigger.click();

  const drawer = page.locator('[data-autonomous-signing-drawer]');
  await expect(drawer).toBeVisible();
  await expect(drawer.locator('[data-autonomous-signing-row]')).toHaveCount(2);

  await drawer.locator('[data-autonomous-sign-all]').click();
  await expect.poll(() => retried.length).toBe(1);
  expect(retried[0]).toEqual([]);
  await expect(trigger).toHaveCount(0);
  expect(pageErrors).toEqual([]);
});
