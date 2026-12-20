import { confirmCandidate } from './composition-events';
import { expect, test, type Page } from '@playwright/test';
import type { AutonomousItem, AutonomousSnapshot, Command, ServerEvent } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';

test.use({ reducedMotion: 'reduce' });

function makeItem(overrides: Partial<AutonomousItem> = {}): AutonomousItem {
  return {
    id: overrides.id ?? 'preview-item-1',
    kind: overrides.kind ?? 'preview',
    status: overrides.status ?? 'active',
    workspace: overrides.workspace ?? '/workspace/polaris',
    task_id: overrides.task_id === undefined ? 'patrol-task-1' : overrides.task_id,
    title: overrides.title ?? 'Reconnect recovery options',
    summary: overrides.summary ?? 'Pick a strategy to land.',
    cost_summary: overrides.cost_summary ?? null,
    preview_artifact_id: overrides.preview_artifact_id ?? null,
    preview_html: overrides.preview_html ?? null,
    quick_replies: overrides.quick_replies ?? [],
    commit_sha: overrides.commit_sha ?? null,
    unread: overrides.unread ?? true,
    created_at: '2026-12-18T02:00:00Z',
    updated_at: '2026-12-18T02:00:00Z',
  };
}

function makeSnapshot(items: AutonomousItem[]): AutonomousSnapshot {
  return {
    settings: {
      ...fixtureSettings().autonomous,
      enabled: true,
      onboarding_dismissed: true,
    },
    items,
    needs_onboarding: false,
    onboarding_task_id: null,
    host: null,
    providers: [],
    today_autonomous_tokens: 0,
  };
}

function makeTaskSnapshot(taskId: string, title: string): ServerEvent {
  return {
    type: 'task_snapshot',
    title,
    task_id: taskId,
    recent_events: [],
    models: [],
    agents: [],
    messages: [],
    use_memory: true,
    initial_images: [],
    can_resume: false,
    decisions: [],
    status: 'running',
    goal_text: '',
    progress: {
      steps: 0,
      tokens_used: 0,
      wall_clock_secs: 0,
      pct_used: 0,
      recorded_usage: {
        metered_events: 0,
        input_tokens: 0,
        output_tokens: 0,
        cached_input_tokens: 0,
        input_tokens_without_cache_breakdown: 0,
      },
      subtree_usage: {
        metered_events: 0,
        input_tokens: 0,
        output_tokens: 0,
        cached_input_tokens: 0,
        input_tokens_without_cache_breakdown: 0,
      },
    },
  };
}

async function openPreview(page: Page, item: AutonomousItem, failures = 0) {
  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot([item]) };
      }
      if (command.type === 'act_on_autonomous_item') {
        if (command.action === 'open') {
          return { type: 'autonomous_item_updated', item: { ...item, unread: false }, started_task_id: null };
        }
        actions.push(command);
        if (actions.length <= failures) {
          return { type: 'err', correlation: seq, message: 'The project is unavailable. Try again.' };
        }
        return { type: 'task_started', task_id: 'patrol-task-1' };
      }
      if (command.type === 'subscribe_task' && command.task_id === 'patrol-task-1') {
        return makeTaskSnapshot('patrol-task-1', item.title);
      }
    },
  });

  await page.locator('.orbit-bubble').first().click();
  const dialog = page.getByRole('dialog', { name: item.title });
  await expect(dialog).toBeVisible();
  return { dialog, actions };
}

test('keeps failed decisions editable and reuses a request only for an unchanged retry', async ({ page }) => {
  const item = makeItem({ quick_replies: ['Keep the draft', 'Publish'] });
  const { dialog, actions } = await openPreview(page, item, 2);
  const choice = dialog.getByRole('button', { name: 'Keep the draft' });
  const input = dialog.locator('.decision-note-input');
  const submit = dialog.getByRole('button', { name: 'Accept selected' });
  await choice.click();
  await input.fill('Keep my edits');
  await confirmCandidate(input);
  await expect(input).toHaveValue('Keep my edits');
  expect(actions).toHaveLength(0);
  await submit.click();
  await expect(dialog.getByRole('alert')).toContainText('project is unavailable');
  await expect(input).toHaveValue('Keep my edits');
  await expect(choice).toHaveAttribute('aria-pressed', 'true');
  await submit.click();
  await expect.poll(() => actions.length).toBe(2);
  expect(actions[0].request_id).toBeTruthy();
  expect(actions[1]).toEqual(actions[0]);
  await input.fill('Keep my edits and verify');
  await input.press('Enter');
  await expect(dialog).toHaveCount(0);
  expect(actions).toHaveLength(3);
  expect(actions[2].request_id).not.toBe(actions[0].request_id);
  expect(actions[2].note).toBe('Keep the draft\nKeep my edits and verify');
});

test('keeps a failed topic reply in the dialog without navigating away', async ({ page }) => {
  const { dialog, actions } = await openPreview(page, makeItem({ kind: 'topic' }), 1);
  const input = dialog.locator('.decision-note-input');
  await input.fill('Check the first failure');
  await input.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('project is unavailable');
  await expect(input).toHaveValue('Check the first failure');
  await input.press('Enter');
  await expect(dialog).toHaveCount(0);
  expect(actions[1]).toEqual(actions[0]);
});

test('keeps the note available to copy when another window handles this card', async ({ page }) => {
  const item = makeItem({ unread: false, quick_replies: ['Proceed'] });
  let withdraw!: () => void;
  let actions = 0;
  await openFixtureApp(page, {
    connect(socket) {
      withdraw = () => socket.send(JSON.stringify({
        seq: 1024, correlation: null,
        payload: { type: 'autonomous_snapshot', snapshot: makeSnapshot([]) },
      }));
    },
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot([item]) };
      }
      if (command.type === 'act_on_autonomous_item') actions++;
    },
  });
  await page.locator('.orbit-bubble').first().click();
  const dialog = page.getByRole('dialog', { name: item.title });
  const input = dialog.locator('.decision-note-input');
  await dialog.getByRole('button', { name: 'Proceed' }).click();
  await input.fill('Keep this note');
  withdraw();
  await expect(dialog.getByRole('status')).toContainText('no longer active');
  await expect(input).toHaveValue('Keep this note');
  await expect(input).not.toBeEditable();
  await expect(dialog.getByRole('button', { name: 'Accept selected' })).toBeDisabled();
  await input.press('Enter');
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  expect(actions).toBe(0);
});

test('recovers an acknowledged decision after its connection drops before the reply', async ({ page }) => {
  const item = makeItem({ task_id: 'layout-task-0', quick_replies: ['Use the smaller patch'] });
  const attempts: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  let received = false;
  await openFixtureApp(page, {
    command(command, _attempt, socket) {
      if (command.type === 'get_settings') {
        const settings = fixtureSettings();
        settings.tuning.reconnect_delay_ms = 80;
        settings.tuning.reconnect_cap_ms = 120;
        return { type: 'settings', settings };
      }
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(received ? [] : [item]) };
      }
      if (command.type === 'act_on_autonomous_item') {
        if (command.action === 'open') {
          return { type: 'autonomous_item_updated', item: { ...item, unread: false } };
        }
        attempts.push(command);
        if (!received) {
          received = true;
          socket.close({ code: 1012 });
          return false;
        }
        return { type: 'task_started', task_id: item.task_id! };
      }
    },
  });

  await page.locator('.orbit-bubble').first().click();
  const dialog = page.getByRole('dialog', { name: item.title });
  await dialog.getByRole('button', { name: 'Use the smaller patch' }).click();
  await dialog.getByRole('button', { name: 'Accept selected' }).click();
  await expect.poll(() => attempts.length).toBe(2);
  expect(attempts[0].request_id).toBeTruthy();
  expect(attempts[1]).toEqual(attempts[0]);
  await expect(dialog).toHaveCount(0);
  await expect(page.locator('#chat-message-goal')).toBeVisible();
});

for (const close of [false, true]) {
  test(`a late quick reply respects a newer ${close ? 'closed' : 'open'} preview`, async ({ page }) => {
    const question = makeItem({
      id: 'question', kind: 'ask', title: 'Verify results?', quick_replies: ['Verify'],
    });
    const preview = makeItem({ id: 'proposal', title: 'New proposal' });
    let finish: (() => void) | undefined;
    let refreshed = false;
    let received = false;
    await openFixtureApp(page, {
      command(command, _attempt, socket, seq) {
        if (command.type === 'get_autonomous_snapshot') {
          if (received) refreshed = true;
          return { type: 'autonomous_snapshot', snapshot: makeSnapshot(received ? [preview] : [question, preview]) };
        }
        if (command.type === 'act_on_autonomous_item') {
          if (command.action === 'open') {
            return { type: 'autonomous_item_updated', item: { ...preview, unread: false } };
          }
          finish = () => {
            received = true;
            socket.send(JSON.stringify({ seq, correlation: seq, payload: { type: 'task_started', task_id: 'layout-task-0' } }));
          };
          return false;
        }
      },
    });
    await page.getByRole('button', { name: 'Verify', exact: true }).click();
    await expect.poll(() => !!finish).toBe(true);
    await page.locator('.orbit-bubble', { hasText: preview.title }).click();
    const dialog = page.getByRole('dialog', { name: preview.title });
    const input = dialog.locator('.decision-note-input');
    await input.fill('Keep this draft');
    if (close) await page.keyboard.press('Escape');
    finish!();
    await expect.poll(() => refreshed).toBe(true);
    await expect(page.getByRole('dialog', { name: question.title })).toHaveCount(0);
    if (close) await expect(page.getByRole('dialog')).toHaveCount(0);
    else await expect(input).toHaveValue('Keep this draft');
  });
}

test('syncs explicit iframe option selection with quick-reply chips and forwards choice + note on Accept', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const item = makeItem({
    id: 'preview-bridge-1',
    title: 'Reconnect self-healing',
    quick_replies: ['Plan A: Minimal patch', 'Plan B: Full self-healing'],
    preview_html: `<!doctype html>
      <html><body>
        <div class="plans">
          <button type="button" id="opt-a" data-polaris-choice="Plan A: Minimal patch"
            onclick="window.polarisPreview && window.polarisPreview.select('Plan A: Minimal patch', 'Small reconnect tweak')">
            Plan A
          </button>
          <button type="button" id="opt-b" data-polaris-choice="Plan B: Full self-healing"
            onclick="window.polarisPreview && window.polarisPreview.select('Plan B: Full self-healing', 'Heartbeat + backoff reconnect')">
            Plan B
          </button>
        </div>
      </body></html>`,
  });

  const { dialog, actions } = await openPreview(page, item);
  // Select Plan B inside the sandboxed preview iframe.
  const frame = dialog.frameLocator('iframe.preview-frame');
  await frame.locator('#opt-b').click();

  const planBChip = dialog.getByRole('button', { name: 'Plan B: Full self-healing' });
  await expect(planBChip).toHaveAttribute('aria-pressed', 'true');

  const acceptBtn = dialog.getByRole('button', { name: 'Accept selected' });
  await expect(acceptBtn).toBeVisible();

  // Add an optional inline note and confirm without entering chat.
  await dialog.locator('.decision-note-input').fill('Keep commits small');
  await acceptBtn.click();

  await expect.poll(() => actions.length).toBe(1);
  expect(actions[0]).toMatchObject({
    type: 'act_on_autonomous_item',
    id: 'preview-bridge-1',
    action: 'accept',
    note: 'Plan B: Full self-healing — Heartbeat + backoff reconnect\nKeep commits small',
  });
  expect(pageErrors).toEqual([]);
});

test('keeps preview state out of the user reply and honors the last option across selection methods', async ({ page }) => {
  const item = makeItem({
    quick_replies: ['方案 A：小修', '方案 B：完整改版'],
    preview_html: `<button id="first" data-polaris-choice="ignored"
        onclick="window.polarisPreview.select('方案 A', { selected: 'A' })">A</button>
      <button id="second" data-polaris-choice="方案 B：完整改版" data-polaris-detail="分组与置顶">B</button>
      <button id="invalid" data-polaris-choice="自定义"
        onclick="window.polarisPreview.select({ id: 'opaque' }, ['internal'])">Custom</button>
      <button id="confirm" onclick="window.polarisPreview.confirm('方案 B',
        { plan: 'B', previewState: { mode: 'test' } })">Confirm B</button>`,
  });

  const { dialog, actions } = await openPreview(page, item);
  const frame = dialog.frameLocator('iframe.preview-frame');
  const accept = dialog.getByRole('button', { name: 'Accept selected' });
  await frame.locator('#first').click();
  await expect(accept).toHaveAttribute('title', '方案 A：小修');
  await frame.locator('#second').click();
  await expect(accept).toHaveAttribute('title', '方案 B：完整改版 — 分组与置顶');
  await frame.locator('#invalid').click();
  await expect(accept).toHaveAttribute('title', '自定义');
  await frame.locator('#confirm').click();
  await expect(accept).toHaveAttribute('title', '方案 B：完整改版');

  await dialog.locator('.decision-note-input').fill('用线条图标');
  await accept.click();
  await expect.poll(() => actions.length).toBe(1);
  expect(actions[0]).toMatchObject({
    action: 'accept',
    note: '方案 B：完整改版\n用线条图标',
  });
});

test('auto-detects plain HTML radio selections and lets the user clear or switch options without Polaris JS', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const item = makeItem({
    id: 'preview-radio-1',
    title: 'Cache eviction policy',
    quick_replies: [],
    preview_html: `<!doctype html>
      <html><body>
        <form>
          <label class="card">
            <input type="radio" name="policy" value="a" checked />
            <h3>Plan A: LRU cap</h3>
            <p>Bounded memory</p>
          </label>
          <label class="card">
            <input type="radio" name="policy" value="b" />
            <h3>Plan B: TTL + LRU</h3>
            <p>Expires stale keys</p>
          </label>
        </form>
      </body></html>`,
  });

  const { dialog, actions } = await openPreview(page, item);
  // Initial checked radio is automatically detected and reflected in the selected pill.
  const selectedPill = dialog.locator('[data-selected-choice]');
  await expect(selectedPill).toHaveAttribute('data-selected-choice', 'Plan A: LRU cap');

  // Switching to Plan B updates the reflected selection.
  const frame = dialog.frameLocator('iframe.preview-frame');
  await frame.locator('input[value="b"]').check();
  await expect(selectedPill).toHaveAttribute('data-selected-choice', 'Plan B: TTL + LRU');

  // Clearing removes the selection and restores plain Accept; clicking Plan B again restores it.
  await dialog.getByRole('button', { name: 'Clear selection' }).click();
  await expect(selectedPill).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Accept', exact: true })).toBeVisible();

  await frame.locator('label', { hasText: 'Plan B: TTL + LRU' }).click();
  await expect(selectedPill).toHaveAttribute('data-selected-choice', 'Plan B: TTL + LRU');

  await dialog.getByRole('button', { name: 'Accept selected' }).click();
  await expect.poll(() => actions.length).toBe(1);
  expect(actions[0]).toMatchObject({
    action: 'accept',
    note: 'Plan B: TTL + LRU — Expires stale keys',
  });
  expect(pageErrors).toEqual([]);
});

test('auto-detects clickable option cards toggling .active class without radio inputs', async ({ page }) => {
  const item = makeItem({
    id: 'preview-cards-1',
    title: 'Reload strategy',
    quick_replies: [],
    preview_html: `<!doctype html>
      <html><body>
        <div class="cards">
          <div class="card active" id="c1" onclick="pick(this)"><h3>Option A: Restart on idle</h3></div>
          <div class="card" id="c2" onclick="pick(this)"><h3>Option B: Zero-downtime handoff</h3></div>
        </div>
        <script>
          function pick(el) {
            document.querySelectorAll('.card').forEach(c => c.classList.remove('active'));
            el.classList.add('active');
          }
        </script>
      </body></html>`,
  });

  const { dialog, actions } = await openPreview(page, item);
  const frame = dialog.frameLocator('iframe.preview-frame');
  const pill = dialog.locator('[data-selected-choice]');
  await expect(pill).toHaveAttribute('data-selected-choice', 'Option A: Restart on idle');

  await frame.locator('#c2').click();
  await expect(pill).toHaveAttribute('data-selected-choice', 'Option B: Zero-downtime handoff');

  await dialog.getByRole('button', { name: 'Accept selected' }).click();
  await expect.poll(() => actions.length).toBe(1);
  expect(actions[0]).toMatchObject({
    action: 'accept',
    note: 'Option B: Zero-downtime handoff',
  });
});

test('supports direct inline reply on preview cards and quick-reply choices on topic cards', async ({ page }) => {
  const actions: Array<Extract<Command, { type: 'act_on_autonomous_item' }>> = [];
  const previewItem = makeItem({
    id: 'preview-reply-1',
    title: 'Refactor logging',
    preview_html: '<div><p>Static preview</p></div>',
    quick_replies: [],
  });
  const topicItem = makeItem({
    id: 'topic-choice-1',
    kind: 'topic',
    task_id: null,
    title: 'Improve retry test coverage',
    summary: 'Several offline paths are untested.',
    quick_replies: ['Add unit tests', 'Save as todo'],
  });

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot([previewItem, topicItem]) };
      }
      if (command.type === 'act_on_autonomous_item') {
        if (command.action === 'open') {
          const matched = [previewItem, topicItem].find((it) => it.id === command.id) ?? previewItem;
          return { type: 'autonomous_item_updated', item: { ...matched, unread: false }, started_task_id: null };
        }
        actions.push(command);
        return { type: 'task_started', task_id: 'started-task-1' };
      }
      if (command.type === 'subscribe_task') {
        return makeTaskSnapshot('started-task-1', 'Follow-up');
      }
    },
  });

  // 1. Typing a custom reply on a Preview without choosing an option sends action="reply".
  await page.locator('.orbit-bubble', { hasText: 'Refactor logging' }).click();
  const previewDialog = page.getByRole('dialog', { name: 'Refactor logging' });
  const previewInput = previewDialog.locator('.decision-note-input');
  await previewInput.fill('Only update the structured error fields');
  await expect(previewDialog.getByRole('button', { name: 'Send' })).toBeVisible();
  await previewInput.press('Enter');

  await expect.poll(() => actions.length).toBe(1);
  expect(actions[0]).toMatchObject({
    id: 'preview-reply-1',
    action: 'reply',
    note: 'Only update the structured error fields',
  });

  // Navigate back to Launchpad and test the Topic card with quick_replies.
  await page.locator('.new-task-cta').click();
  await page.locator('.orbit-bubble', { hasText: 'Improve retry test coverage' }).click();
  const topicDialog = page.getByRole('dialog', { name: 'Improve retry test coverage' });
  await expect(topicDialog.getByRole('button', { name: 'Open', exact: true })).toBeVisible();

  await topicDialog.getByRole('button', { name: 'Add unit tests' }).click();
  await expect(topicDialog.getByRole('button', { name: 'Add unit tests' })).toHaveAttribute('aria-pressed', 'true');
  await topicDialog.getByRole('button', { name: 'Send' }).click();

  await expect.poll(() => actions.length).toBe(2);
  expect(actions[1]).toMatchObject({
    id: 'topic-choice-1',
    action: 'reply',
    note: 'Add unit tests',
  });
});

test('Launchpad preview iframe enforces offline CSP, no-referrer, and choice bridge on DOCTYPE-only HTML', async ({ page }) => {
  const rawPreviewHtml = [
    '<!DOCTYPE html>',
    '<main>',
    '  <button type="button" id="pick-safe" data-polaris-choice="Plan $& Safe">Pick Plan $& Safe</button>',
    '  <div id="fetch-status">pending</div>',
    '</main>',
    '<script>',
    '  fetch("https://example.invalid/ping").then(',
    '    function () { document.getElementById("fetch-status").textContent = "allowed"; },',
    '    function () { document.getElementById("fetch-status").textContent = "blocked"; }',
    '  );',
    '</script>',
  ].join('\n');

  const item = makeItem({
    id: 'preview-csp-1',
    title: 'Offline CSP Preview',
    preview_html: rawPreviewHtml,
    quick_replies: [],
  });
  const { dialog, actions } = await openPreview(page, item);

  const iframe = dialog.locator('iframe.preview-frame');
  await expect(iframe).toBeVisible();
  await expect(iframe).toHaveAttribute('sandbox', 'allow-scripts');
  await expect(iframe).toHaveAttribute('referrerpolicy', 'no-referrer');

  const srcdoc = await iframe.getAttribute('srcdoc');
  expect(srcdoc).toBeTruthy();
  expect(srcdoc).toContain('http-equiv="Content-Security-Policy"');
  expect(srcdoc).toContain("connect-src 'none'");
  expect(srcdoc).toContain("frame-src 'none'");
  expect(srcdoc).toContain("object-src 'none'");
  expect(srcdoc).toContain("base-uri 'none'");
  expect(srcdoc).toContain("form-action 'none'");
  expect(srcdoc!.indexOf('http-equiv="Content-Security-Policy"')).toBeGreaterThan(
    srcdoc!.indexOf('<!DOCTYPE html>'),
  );

  const frame = dialog.frameLocator('iframe.preview-frame');
  await expect(frame.locator('#fetch-status')).toHaveText('blocked');
  await expect(frame.locator('#pick-safe')).toHaveText('Pick Plan $& Safe');

  await frame.locator('#pick-safe').click();
  await expect(dialog.locator('.selected-choice-pill')).toContainText('Plan $& Safe');
  await dialog.getByRole('button', { name: 'Accept selected' }).click();

  await expect.poll(() => actions.length).toBe(1);
  expect(actions[0].note).toBe('Plan $& Safe');
});

