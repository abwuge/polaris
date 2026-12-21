import { expect, test } from '@playwright/test';
import {
  filterHistoryTasks,
  filterPendingSigning,
  filterTriageItems,
  findLinkedPendingSigning,
  groupHistoryStatuses,
  groupHistoryWorkspaces,
  groupPendingSigningWorkspaces,
  groupTriageKinds,
} from '../src/lib/autonomous-triage';
import type {
  AutonomousItem,
  AutonomousLaunchpadStyle,
  AutonomousSnapshot,
  Command,
  PendingSigningIntegration,
  TaskRow,
} from '../src/lib/protocol/generated';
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

test('autonomous-triage pure helpers group, filter, and match linked pending signatures cleanly in Node', () => {
  const items: AutonomousItem[] = [
    makeItem({ id: 'i-done', kind: 'done', workspace: '/workspace/alpha', title: 'Done cleanup', summary: 'Removed unused helper', unread: false }),
    makeItem({ id: 'i-ask', kind: 'ask', workspace: '/workspace/beta', title: 'Approve deploy', summary: 'Needs 1Password unlock', unread: true }),
    makeItem({ id: 'i-prev', kind: 'preview', workspace: '/workspace/alpha', title: 'Preview drawer', summary: 'Compact filter bar', unread: true }),
    makeItem({ id: 'i-topic', kind: 'topic', workspace: '/workspace/alpha', title: 'Suggestion note', summary: 'Improve history panel', unread: false }),
  ];

  expect(groupTriageKinds(items)).toEqual([
    { kind: 'ask', count: 1 },
    { kind: 'preview', count: 1 },
    { kind: 'topic', count: 1 },
    { kind: 'done', count: 1 },
  ]);

  expect(filterTriageItems(items, '/workspace/alpha', false, 'preview', 'compact').map((i) => i.id)).toEqual(['i-prev']);
  expect(filterTriageItems(items, 'all', false, 'all', 'BETA').map((i) => i.id)).toEqual(['i-ask']);
  expect(filterTriageItems(items, 'all', true, 'all', '1password').map((i) => i.id)).toEqual(['i-ask']);

  const uuidA = '11111111-1111-4111-8111-111111111111';
  const uuidB = '22222222-2222-4222-8222-222222222222';
  const signing: PendingSigningIntegration[] = [
    {
      task_id: uuidA,
      title: 'Harden preview CSP',
      workspace: '/workspace/polaris',
      repo_root: '/workspace/polaris',
      target_branch: 'main',
      subject: 'fix: harden preview csp',
      detail: '1Password SSH agent is locked',
      autonomous: true,
      queued_at: '2026-12-21T07:30:00Z',
    },
    {
      task_id: uuidB,
      title: 'Tighten MCP retry policy',
      workspace: '/workspace/mcp-ops',
      repo_root: '/workspace/mcp-ops',
      target_branch: 'release/v2',
      subject: 'fix: tighten retry backoff',
      detail: 'rebase conflict on config.toml',
      autonomous: true,
      queued_at: '2026-12-21T07:35:00Z',
    },
  ];

  expect(groupPendingSigningWorkspaces(signing).map((g) => g.label)).toEqual(['mcp-ops', 'polaris']);
  expect(filterPendingSigning(signing, '/workspace/polaris', '1password').map((e) => e.task_id)).toEqual([uuidA]);
  expect(filterPendingSigning(signing, 'all', 'release/v2').map((e) => e.task_id)).toEqual([uuidB]);

  expect(
    findLinkedPendingSigning(makeItem({ task_id: uuidA, summary: 'No links' }), signing)?.task_id,
  ).toBe(uuidA);
  expect(
    findLinkedPendingSigning(
      makeItem({
        task_id: 'unrelated-patrol',
        summary: `Verified work waiting in [Tighten MCP](polaris://conversation/${uuidB}).`,
      }),
      signing,
    )?.task_id,
  ).toBe(uuidB);
  expect(
    findLinkedPendingSigning(
      makeItem({
        task_id: 'unrelated-patrol',
        summary: `Mentions polaris://conversation/${uuidA} and polaris://conversation/${uuidB}`,
      }),
      signing,
    ),
  ).toBeNull();

  const tasks: TaskRow[] = [
    { id: 't1', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Pending patrol', goal_text: '[AUTONOMOUS_CYCLE]', status: 'pending', workspace: '/workspace/polaris', updated_at: '2026-12-21T07:00:00Z' },
    { id: 't2', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Running patrol', goal_text: '[AUTONOMOUS_CYCLE]', status: 'running', workspace: '/workspace/polaris', updated_at: '2026-12-21T07:10:00Z' },
    { id: 't3', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Done patrol', goal_text: 'Check logs', status: 'succeeded', workspace: '/workspace/mcp-ops', updated_at: '2026-12-21T06:00:00Z' },
    { id: 't4', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Failed patrol', goal_text: 'Check lint', status: 'failed', workspace: '/workspace/mcp-ops', updated_at: '2026-12-21T05:00:00Z' },
    { id: 't5', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Paused patrol', goal_text: 'Waiting approval', status: 'halted', workspace: '/workspace/polaris', updated_at: '2026-12-21T04:00:00Z' },
  ];

  expect(groupHistoryStatuses(tasks)).toEqual([
    { status: 'running', count: 2 },
    { status: 'succeeded', count: 1 },
    { status: 'failed', count: 1 },
    { status: 'halted', count: 1 },
  ]);
  expect(groupHistoryWorkspaces(tasks).map((g) => `${g.label}:${g.count}`)).toEqual(['polaris:3', 'mcp-ops:2']);
  expect(filterHistoryTasks(tasks, 'running', '/workspace/polaris', 'pending').map((t) => t.id)).toEqual(['t1']);
  expect(filterHistoryTasks(tasks, 'all', 'all', 'autonomous_cycle')).toEqual([]);
});

test('supports pending-signing workspace filter, search, scoped signing, inline detail, and empty reset', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const retried: string[][] = [];
  let pendingSigning: PendingSigningIntegration[] = [
    {
      task_id: 'sign-p1',
      title: 'Polish launchpad drawer',
      workspace: '/workspace/polaris',
      repo_root: '/workspace/polaris',
      target_branch: 'main',
      subject: 'feat: polish launchpad drawer',
      detail: '1Password agent locked',
      autonomous: true,
      queued_at: '2026-12-21T07:30:00Z',
    },
    {
      task_id: 'sign-p2',
      title: 'Fix modal focus ring',
      workspace: '/workspace/polaris',
      repo_root: '/workspace/polaris',
      target_branch: 'main',
      subject: 'fix: tighten modal focus ring',
      detail: 'Waiting for hardware touch',
      autonomous: true,
      queued_at: '2026-12-21T07:32:00Z',
    },
    {
      task_id: 'sign-m1',
      title: 'Harden target health probe',
      workspace: '/workspace/mcp-ops',
      repo_root: '/workspace/mcp-ops',
      target_branch: 'release',
      subject: 'fix: harden probe timeout',
      detail: 'Rebase conflict in probe.rs',
      autonomous: true,
      queued_at: '2026-12-21T07:34:00Z',
    },
    {
      task_id: 'sign-m2',
      title: 'Rotate webhook secret check',
      workspace: '/workspace/mcp-ops',
      repo_root: '/workspace/mcp-ops',
      target_branch: 'main',
      subject: 'chore: rotate secret validator',
      detail: '1Password agent locked',
      autonomous: true,
      queued_at: '2026-12-21T07:36:00Z',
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

  await page.locator('[data-autonomous-signing-trigger]').click();
  const drawer = page.locator('[data-autonomous-signing-drawer]');
  await expect(drawer).toBeVisible();
  await expect(drawer.locator('[data-autonomous-signing-row]')).toHaveCount(4);

  // Inline detail is directly visible without hovering.
  await expect(
    drawer.locator('[data-autonomous-signing-row="sign-m1"] [data-autonomous-signing-detail]'),
  ).toHaveText('Rebase conflict in probe.rs');

  // Unfiltered primary button signs all.
  const signBtn = drawer.locator('[data-autonomous-sign-all]');
  await expect(signBtn).toContainText('Sign & land all (4)');

  // Filter by workspace mcp-ops -> shows 2 rows and updates primary button to scoped signing.
  await drawer.locator('[data-autonomous-signing-ws="/workspace/mcp-ops"]').click();
  await expect(drawer.locator('[data-autonomous-signing-row]')).toHaveCount(2);
  await expect(signBtn).toContainText('Sign filtered (2)');

  // Narrow further with keyword matching detail ("conflict") -> 1 row.
  const searchInput = drawer.locator('[data-autonomous-signing-search]');
  await expect(searchInput).toBeVisible();
  await searchInput.fill('conflict');
  await expect(drawer.locator('[data-autonomous-signing-row]')).toHaveCount(1);
  await expect(signBtn).toContainText('Sign filtered (1)');

  // Non-matching query shows empty state, disables primary button, and reset restores all.
  await searchInput.fill('does-not-exist');
  await expect(drawer.locator('[data-autonomous-signing-row]')).toHaveCount(0);
  await expect(signBtn).toBeDisabled();
  await drawer.locator('[data-autonomous-signing-reset]').click();
  await expect(drawer.locator('[data-autonomous-signing-row]')).toHaveCount(4);

  // Filter to mcp-ops and submit scoped signing -> exact task_ids sent, then workspace resets to All.
  await drawer.locator('[data-autonomous-signing-ws="/workspace/mcp-ops"]').click();
  await signBtn.click();
  await expect.poll(() => retried.length).toBe(1);
  expect(retried[0]).toEqual(['sign-m1', 'sign-m2']);

  // Remaining 2 polaris entries stay visible as workspace filter auto-falls back to All.
  await expect(drawer.locator('[data-autonomous-signing-row]')).toHaveCount(2);
  await expect(signBtn).toContainText('Sign & land all (2)');

  expect(pageErrors).toEqual([]);
});

test('supports triage kind chips, search, relative timestamps, scoped batch actions, and empty reset', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  let items: AutonomousItem[] = [
    makeItem({
      id: 't-ask-1',
      kind: 'ask',
      workspace: '/workspace/polaris',
      title: 'Unlock signing key',
      summary: 'Waiting on 1Password',
      preview_html: null,
      unread: true,
      created_at: '2026-12-21T07:00:00Z',
    }),
    makeItem({
      id: 't-prev-1',
      kind: 'preview',
      workspace: '/workspace/polaris',
      title: 'Preview drawer filter bar',
      summary: 'Adds kind chips and search',
      unread: true,
      created_at: '2026-12-21T06:30:00Z',
    }),
    makeItem({
      id: 't-topic-1',
      kind: 'topic',
      workspace: '/workspace/mcp-ops',
      title: 'Suggest cache compaction',
      summary: 'Trim old cache entries',
      preview_html: null,
      unread: false,
      created_at: '2026-12-21T05:00:00Z',
    }),
    makeItem({
      id: 't-done-1',
      kind: 'done',
      workspace: '/workspace/polaris',
      title: 'Cleaned stale lockfile',
      summary: 'Verified green',
      preview_html: null,
      unread: true,
      created_at: '2026-12-21T04:00:00Z',
    }),
    makeItem({
      id: 't-done-2',
      kind: 'done',
      workspace: '/workspace/mcp-ops',
      title: 'Pruned test fixture',
      summary: 'Verified green',
      preview_html: null,
      unread: false,
      created_at: '2026-12-20T04:00:00Z',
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
  await expect(drawer).toBeVisible();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(5);

  // Relative publish timestamp renders on rows.
  await expect(drawer.locator('[data-autonomous-tray-row="t-prev-1"] [data-autonomous-tray-time]')).toBeVisible();

  // Kind filter chips render in ask -> preview -> topic -> done order with counts.
  await expect(drawer.locator('[data-autonomous-filter-kind="ask"]')).toContainText('1');
  await expect(drawer.locator('[data-autonomous-filter-kind="preview"]')).toContainText('1');
  await expect(drawer.locator('[data-autonomous-filter-kind="topic"]')).toContainText('1');
  await expect(drawer.locator('[data-autonomous-filter-kind="done"]')).toContainText('2');

  // Filter by kind "done" + workspace polaris -> 1 row.
  await drawer.locator('[data-autonomous-filter-kind="done"]').click();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(2);
  await drawer.locator('[data-autonomous-filter-ws="/workspace/polaris"]').click();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(1);
  await expect(drawer.locator('[data-autonomous-tray-row="t-done-1"]')).toBeVisible();

  // Search box filters further -> 0 rows -> Reset filters restores all 5.
  const search = drawer.locator('[data-autonomous-tray-search]');
  await expect(search).toBeVisible();
  await search.fill('nonexistent-xyz');
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(0);
  await drawer.locator('[data-autonomous-tray-reset]').click();
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(5);

  // Combine kind "done" + search "lockfile" -> batch ack only affects t-done-1.
  await drawer.locator('[data-autonomous-filter-kind="done"]').click();
  await search.fill('lockfile');
  await expect(drawer.locator('[data-autonomous-tray-row]')).toHaveCount(1);
  await drawer.locator('[data-autonomous-batch-ack-done]').click();
  await expect(page.locator('[data-autonomous-undo-toast]')).toBeVisible();
  await page.locator('[data-autonomous-undo-commit]').click();
  await expect.poll(() => actions.length).toBe(1);
  expect(actions[0].id).toBe('t-done-1');
  expect(actions[0].action).toBe('accept');

  expect(pageErrors).toEqual([]);
});

test('supports patrol history status chips, workspace filter, search, and empty reset', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const historyTasks: TaskRow[] = [
    { id: 'h-1', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Live polaris patrol', goal_text: '[AUTONOMOUS_CYCLE]', status: 'running', workspace: '/workspace/polaris', updated_at: '2026-12-21T07:50:00Z' },
    { id: 'h-2', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Queued polaris patrol', goal_text: '[AUTONOMOUS_CYCLE]', status: 'pending', workspace: '/workspace/polaris', updated_at: '2026-12-21T07:45:00Z' },
    { id: 'h-3', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Completed mcp audit', goal_text: 'Audit hooks', status: 'succeeded', workspace: '/workspace/mcp-ops', updated_at: '2026-12-21T06:20:00Z' },
    { id: 'h-4', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Failed lint check', goal_text: 'Clippy failed', status: 'failed', workspace: '/workspace/mcp-ops', updated_at: '2026-12-21T05:10:00Z' },
    { id: 'h-5', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Paused release check', goal_text: 'Needs confirmation', status: 'halted', workspace: '/workspace/polaris', updated_at: '2026-12-21T04:05:00Z' },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: historyTasks };
      }
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot([], 'orbit') };
      }
    },
  });

  await page.locator('[data-autonomous-history-trigger]').click();
  const drawer = page.locator('[data-autonomous-history-drawer]');
  await expect(drawer).toBeVisible();
  await expect(drawer.locator('[data-autonomous-history-row]')).toHaveCount(5);

  // Running merges pending + running -> count 2.
  await expect(drawer.locator('[data-autonomous-history-status="running"]')).toContainText('2');
  await drawer.locator('[data-autonomous-history-status="running"]').click();
  await expect(drawer.locator('[data-autonomous-history-row]')).toHaveCount(2);

  // Switch to workspace mcp-ops while status is running -> 0 rows -> Reset restores all 5.
  await drawer.locator('[data-autonomous-history-ws="/workspace/mcp-ops"]').click();
  await expect(drawer.locator('[data-autonomous-history-row]')).toHaveCount(0);
  await drawer.locator('[data-autonomous-history-reset]').click();
  await expect(drawer.locator('[data-autonomous-history-row]')).toHaveCount(5);

  // Search box filters by title/goal.
  const search = drawer.locator('[data-autonomous-history-search]');
  await expect(search).toBeVisible();
  await search.fill('clippy');
  await expect(drawer.locator('[data-autonomous-history-row]')).toHaveCount(1);
  await expect(drawer.locator('[data-autonomous-history-row="h-4"]')).toBeVisible();
  await drawer.locator('[data-autonomous-history-search-clear]').click();
  await expect(drawer.locator('[data-autonomous-history-row]')).toHaveCount(5);

  expect(pageErrors).toEqual([]);
});

test('shows modal relative time, copies summary with feedback, and signs linked pending worktrees', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  await page.addInitScript(() => {
    (window as unknown as { __copiedTexts: string[] }).__copiedTexts = [];
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          (window as unknown as { __copiedTexts: string[] }).__copiedTexts.push(text);
        },
      },
    });
  });

  const linkedTaskId = '33333333-3333-4333-8333-333333333333';
  const retried: string[][] = [];
  let pendingSigning: PendingSigningIntegration[] = [
    {
      task_id: linkedTaskId,
      title: 'Harden markdown sanitizer',
      workspace: '/workspace/polaris',
      repo_root: '/workspace/polaris',
      target_branch: 'main',
      subject: 'fix: harden sanitizer',
      detail: '1Password locked',
      autonomous: true,
      queued_at: '2026-12-21T07:30:00Z',
    },
  ];

  const items: AutonomousItem[] = [
    makeItem({
      id: 'card-linked',
      kind: 'done',
      workspace: '/workspace/polaris',
      task_id: 'patrol-summary-1',
      title: 'Sanitizer verified and ready to sign',
      summary: `Verified fix in [Harden sanitizer](polaris://conversation/${linkedTaskId}).`,
      preview_html: null,
      unread: true,
      created_at: '2026-12-21T07:15:00Z',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return {
          type: 'autonomous_snapshot',
          snapshot: {
            ...makeSnapshot(items, 'tray'),
            pending_signing: pendingSigning,
          },
        };
      }
      if (command.type === 'act_on_autonomous_item') {
        return {
          type: 'autonomous_item_updated',
          item: { ...items[0], unread: false },
          started_task_id: null,
        };
      }
      if (command.type === 'retry_pending_integrations') {
        retried.push(command.task_ids);
        pendingSigning = pendingSigning.filter((e) => !command.task_ids.includes(e.task_id));
        return {
          type: 'pending_integrations_queued',
          task_ids: command.task_ids,
        };
      }
    },
  });

  await page.locator('[data-autonomous-tray-trigger]').click();
  await page.locator('[data-autonomous-tray-row="card-linked"] .tray-item').click();

  const dialog = page.locator('.auto-modal');
  await expect(dialog).toBeVisible();

  // Relative publish timestamp pill has tooltip with local datetime.
  const timePill = dialog.locator('[data-autonomous-modal-time]');
  await expect(timePill).toBeVisible();
  await expect(timePill).toHaveAttribute('title', /\d+/);

  // Copy summary button writes exact summary text and toggles copied feedback.
  const copyBtn = dialog.locator('[data-autonomous-copy-summary]');
  await expect(copyBtn).toHaveAttribute('aria-label', 'Copy summary');
  await copyBtn.click();
  await expect(copyBtn).toHaveAttribute('data-copied', '1');
  await expect(copyBtn).toHaveAttribute('aria-label', 'Summary copied');
  const copiedTexts = await page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts);
  expect(copiedTexts).toEqual([items[0].summary]);

  // Linked pending-signing entry renders in meta area and signs exact task_id.
  const signingMeta = dialog.locator(`[data-autonomous-modal-signing="${linkedTaskId}"]`);
  await expect(signingMeta).toBeVisible();
  await signingMeta.locator('[data-autonomous-modal-sign-btn]').click();
  await expect.poll(() => retried.length).toBe(1);
  expect(retried[0]).toEqual([linkedTaskId]);
  await expect(signingMeta).toHaveCount(0);

  expect(pageErrors).toEqual([]);
});

test('keeps Launchpad drawers and modal free of horizontal overflow on desktop (1280px) and narrow (390px) viewports', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const items: AutonomousItem[] = [
    makeItem({ id: 'o-1', kind: 'ask', workspace: '/workspace/polaris', title: 'Approve release signing', summary: 'Long summary text for layout verification', preview_html: null }),
    makeItem({ id: 'o-2', kind: 'preview', workspace: '/workspace/mcp-ops', title: 'Preview responsive drawer layout', summary: 'Layout verification summary' }),
    makeItem({ id: 'o-3', kind: 'topic', workspace: '/workspace/polaris', title: 'Suggestion on triage workflow', summary: 'Check narrow width', preview_html: null }),
    makeItem({ id: 'o-4', kind: 'done', workspace: '/workspace/mcp-ops', title: 'Completed workspace polish', summary: 'Verified cleanly', preview_html: null }),
  ];

  const pendingSigning: PendingSigningIntegration[] = [
    { task_id: 's-1', title: 'Land drawer improvements cleanly on main', workspace: '/workspace/polaris', repo_root: '/workspace/polaris', target_branch: 'main', subject: 'feat: drawer', detail: '1Password SSH agent is currently locked and awaiting unlock', autonomous: true, queued_at: '2026-12-21T07:30:00Z' },
    { task_id: 's-2', title: 'Land mcp probe fix', workspace: '/workspace/mcp-ops', repo_root: '/workspace/mcp-ops', target_branch: 'main', subject: 'fix: probe', detail: 'Waiting for commit signature', autonomous: true, queued_at: '2026-12-21T07:31:00Z' },
    { task_id: 's-3', title: 'Land locale updates', workspace: '/workspace/polaris', repo_root: '/workspace/polaris', target_branch: 'main', subject: 'chore: locale', detail: 'Waiting for commit signature', autonomous: true, queued_at: '2026-12-21T07:32:00Z' },
    { task_id: 's-4', title: 'Land history filters', workspace: '/workspace/mcp-ops', repo_root: '/workspace/mcp-ops', target_branch: 'main', subject: 'feat: history', detail: 'Waiting for commit signature', autonomous: true, queued_at: '2026-12-21T07:33:00Z' },
  ];

  const historyTasks: TaskRow[] = [
    { id: 'ht-1', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Running patrol 1', goal_text: '[AUTONOMOUS_CYCLE]', status: 'running', workspace: '/workspace/polaris', updated_at: '2026-12-21T07:50:00Z' },
    { id: 'ht-2', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Done patrol 2', goal_text: 'Done', status: 'succeeded', workspace: '/workspace/mcp-ops', updated_at: '2026-12-21T07:40:00Z' },
    { id: 'ht-3', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Failed patrol 3', goal_text: 'Failed', status: 'failed', workspace: '/workspace/polaris', updated_at: '2026-12-21T07:30:00Z' },
    { id: 'ht-4', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Halted patrol 4', goal_text: 'Halted', status: 'halted', workspace: '/workspace/mcp-ops', updated_at: '2026-12-21T07:20:00Z' },
    { id: 'ht-5', temporary: false, autonomous: true, autonomous_background: true, archived_at: null, unread: null, owner: null, title: 'Done patrol 5', goal_text: 'Done', status: 'succeeded', workspace: '/workspace/polaris', updated_at: '2026-12-21T07:10:00Z' },
  ];

  async function assertNoOverflow(selector: string, viewportWidth: number) {
    const metrics = await page.evaluate((sel) => {
      const el = document.querySelector(sel);
      const rect = el?.getBoundingClientRect();
      return {
        docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        left: rect ? Math.round(rect.left) : -1,
        right: rect ? Math.round(rect.right) : 9999,
      };
    }, selector);
    expect(metrics.docOverflow).toBeLessThanOrEqual(1);
    expect(metrics.left).toBeGreaterThanOrEqual(0);
    expect(metrics.right).toBeLessThanOrEqual(viewportWidth + 1);
  }

  for (const viewport of [
    { width: 1280, height: 800 },
    { width: 390, height: 844 },
  ]) {
    await page.setViewportSize(viewport);
    await openFixtureApp(page, {
      command(command) {
        if (command.type === 'list_tasks') {
          return { type: 'task_list', tasks: historyTasks };
        }
        if (command.type === 'get_autonomous_snapshot') {
          return {
            type: 'autonomous_snapshot',
            snapshot: {
              ...makeSnapshot(items, 'tray'),
              pending_signing: pendingSigning,
            },
          };
        }
        if (command.type === 'act_on_autonomous_item') {
          const item = items.find((i) => i.id === command.id) ?? items[0];
          return { type: 'autonomous_item_updated', item: { ...item, unread: false }, started_task_id: null };
        }
      },
    });

    await page.locator('[data-autonomous-tray-trigger]').click();
    await expect(page.locator('[data-autonomous-tray-drawer]')).toBeVisible();
    await assertNoOverflow('[data-autonomous-tray-drawer]', viewport.width);

    await page.locator('[data-autonomous-signing-trigger]').click();
    await expect(page.locator('[data-autonomous-signing-drawer]')).toBeVisible();
    await assertNoOverflow('[data-autonomous-signing-drawer]', viewport.width);

    await page.locator('[data-autonomous-history-trigger]').click();
    await expect(page.locator('[data-autonomous-history-drawer]')).toBeVisible();
    await assertNoOverflow('[data-autonomous-history-drawer]', viewport.width);

    // Open modal and check no horizontal overflow.
    await page.keyboard.press('Escape');
    await page.locator('[data-autonomous-tray-trigger]').click();
    await page.locator('[data-autonomous-tray-row="o-2"] .tray-item').click();
    await expect(page.locator('.auto-modal')).toBeVisible();
    await assertNoOverflow('.auto-modal', viewport.width);
    await page.keyboard.press('Escape');
  }

  expect(pageErrors).toEqual([]);
});
