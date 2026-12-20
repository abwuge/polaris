import { expect, test } from '@playwright/test';
import type { Command, MemoryRecord, MemoryUsage, ServerEvent } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';

function record(id: string, version = 2, overrides: Partial<MemoryRecord> = {}): MemoryRecord {
  return {
    id, version, scope: 'global', title: id, content: `${id} v${version}`,
    status: 'active', confidence: 1, source_ids: [], inference: false, scope_reason: '',
    valid_from: null, valid_until: null, supersedes: [], roles: [],
    created_at: '2026-11-01', updated_at: '2026-11-01', paths: [], related_ids: [],
    ...overrides,
  };
}

function snapshot(
  records: MemoryRecord[],
  overrides: Partial<Extract<ServerEvent, { type: 'memory_snapshot' }>['snapshot']> = {},
): ServerEvent {
  return { type: 'memory_snapshot', snapshot: {
    records, revisions: [], changes: [], usages: [], evidence: [], jobs: [], index_status: 'disabled',
    ...overrides,
  }};
}

test('memory history belongs to the selected row even when an earlier request finishes last', async ({ page }) => {
  let respondA!: () => void;
  let snapshots = 0;
  const details: string[] = [];
  const restores: string[] = [];
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'get_memories') {
      snapshots++;
      return snapshot([record('Alpha'), record('Beta')]);
    }
    if (command.type === 'get_memory_history') {
      const id = command.memory_id;
      details.push(id);
      const payload: ServerEvent = { type: 'memory_history', memory_id: id, evidence: [], revisions: [{
        memory_id: id, version: 1, record: record(id, 1), actor: 'user', reason: '', created_at: '2026-11-01',
      }]};
      if (id === 'Alpha') {
        respondA = () => socket.send(JSON.stringify({ seq, correlation: seq, payload }));
        return false;
      }
      return payload;
    }
    if (command.type === 'restore_memory') {
      restores.push(command.memory_id);
      return { type: 'memory_saved', record: record(command.memory_id, 3) };
    }
  }});
  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();
  await page.locator('.mem-card').filter({ hasText: 'Alpha' }).click();
  expect(details).toEqual([]);
  await page.getByText('Source Evidence & Revision History').click();
  await expect.poll(() => details).toEqual(['Alpha']);
  await page.locator('.mem-card').filter({ hasText: 'Beta' }).click();
  await expect(page.locator('.rev-content')).toHaveText('Beta v1');
  respondA();
  await page.getByRole('button', { name: 'Restore' }).click();
  await expect(page.getByRole('textbox', { name: 'Content' })).toHaveValue('Beta v3');
  expect(restores).toEqual(['Beta']);
  expect(snapshots).toBe(1);
});

test('memory stability is computed on demand and shown separately from confidence', async ({ page }) => {
  const entry = record('Standing rule');
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_memories') return snapshot([entry]);
    if (command.type === 'get_memory_history') return {
      type: 'memory_history', memory_id: entry.id, evidence: [], revisions: [{
        memory_id: entry.id, version: 2, record: entry, actor: 'user', reason: '', created_at: entry.created_at,
        stability: {
          resistance: 2.477,
          half_life_days: 180,
          half_life_tasks: 45,
          independent_tasks: 1,
          subsequent_tasks: 0,
          inapplicable_tasks: 0,
          activity_weight_pct: 70,
          dormant_protected: true,
          last_supported_at: entry.created_at,
        },
      }],
    };
  }});
  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();
  await page.locator('.mem-card').filter({ hasText: entry.title }).click();
  await expect(page.getByText('Revision stability')).toHaveCount(0);
  await page.getByText('Source Evidence & Revision History').click();
  await expect(page.getByText('Strength 2.48 · Half-life 45 tasks / 180 days')).toBeVisible();
  await expect(page.getByText('Activity clock 70% · Subsequent tasks: 0 · Inapplicable: 0')).toBeVisible();
  await expect(page.getByText(/Independent tasks: 1/)).toBeVisible();
  await expect(page.getByText(/Dormancy floor active/)).toBeVisible();
  await expect(page.getByText(/Recall alone does not renew it/)).toBeVisible();
});

test('a new memory version invalidates edges even when its title and position are unchanged', async ({ page }) => {
  let refresh!: () => void;
  let initial = true;
  await openFixtureApp(page, { command(command, _, socket) {
    if (command.type !== 'get_memories') return;
    refresh = () => socket.send(JSON.stringify({ seq: 40, correlation: null, payload: { type: 'memory_changed' } }));
    const a = initial ? record('Alpha') : { ...record('Alpha', 3), supersedes: ['Beta'] };
    initial = false;
    return snapshot([a, record('Beta')]);
  }});
  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();
  await page.getByRole('tab', { name: 'Graph' }).click();
  await expect(page.locator('[data-graph-node]')).toHaveCount(2);
  await expect(page.locator('.edge-group.supersedes')).toHaveCount(0);
  refresh();
  await expect(page.locator('.edge-group.supersedes')).toHaveCount(1);
});

test('memory panel uses compact icon chrome, health dot vs warning pills, card badges, and editable memories', async ({ page }) => {
  const saved: MemoryRecord[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_memories') {
      return snapshot(
        [
          record('DirectPreference', 2, { status: 'active', confidence: 0.85 }),
          record('TentativeRule', 1, { status: 'tentative', confidence: 0.6 }),
        ],
        { index_status: 'ready · indexed 2/2 · retries 0' },
      );
    }
    if (command.type === 'save_memory') {
      saved.push(command.record);
      return { type: 'memory_saved', record: { ...command.record, version: command.record.version + 1 } };
    }
  }});

  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();

  // Single exit icon button in header; no duplicate rail back button
  await expect(page.locator('.rail-back-btn')).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Back to tasks/ })).toHaveCount(0);
  const closeBtn = page.getByRole('button', { name: 'Back', exact: true });
  await expect(closeBtn).toHaveCount(1);
  await expect(closeBtn).toHaveText('');
  await expect(closeBtn).toHaveAttribute('title', 'Close Memory Library (Esc)');

  // Compact header & view toggle controls
  await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toHaveText('');
  await expect(page.getByRole('button', { name: 'New Memory', exact: true })).toHaveText('New');
  await expect(page.getByRole('tab', { name: 'List', exact: true })).toHaveText('');
  await expect(page.getByRole('tab', { name: 'Graph', exact: true })).toHaveText('');

  // Healthy state merges index + maintenance into a green status dot button
  const healthDot = page.locator('.mem-badges .health-dot-btn');
  await expect(healthDot).toBeVisible();
  await expect(healthDot.locator('.status-dot.online')).toBeVisible();
  await expect(healthDot).toHaveAttribute('aria-label', /Auto-maintenance active.*ready · indexed 2\/2/);
  await expect(page.locator('.mem-badges .pill')).toHaveCount(0);

  // Active card omits 'Active' pill, shows icon+number stats
  const activeCard = page.locator('.mem-card').filter({ hasText: 'DirectPreference' });
  await expect(activeCard.locator('.pill')).toHaveCount(0);
  await expect(activeCard.locator('.mem-lock-icon')).toHaveCount(0);
  await expect(activeCard.locator('.mem-card-meta')).not.toContainText('Locked');
  await expect(activeCard.locator('.mem-card-meta')).not.toContainText('Active');
  await expect(activeCard).not.toContainText('Confidence');
  await expect(activeCard.locator('.meta-stat[title="Confidence"]')).toContainText('85%');

  // Non-active card still shows its status pill
  const tentativeCard = page.locator('.mem-card').filter({ hasText: 'TentativeRule' });
  await expect(tentativeCard.locator('.pill')).toHaveText('Tentative');

  await activeCard.click();
  await expect(page.getByRole('button', { name: /Lock memory|Locked/ })).toHaveCount(0);
  await page.locator('#mem-content').fill('New evidence and a revised preference.');
  await page.getByRole('button', { name: 'Save Memory', exact: true }).click();
  await expect.poll(() => saved.at(-1)?.content).toBe('New evidence and a revised preference.');
  expect(saved.at(-1)).not.toHaveProperty('locked');

  // Clicking the health dot opens settings memory tab
  await healthDot.click();
  await expect(page.getByRole('navigation', { name: 'Settings sections' })).toBeVisible();
});

test('memory header expands warning pills on paused maintenance, index error, or conflicts', async ({ page }) => {
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_settings') {
      const settings = fixtureSettings();
      settings.memory.maintenance_paused = true;
      return { type: 'settings', settings };
    }
    if (command.type === 'get_memories') {
      return snapshot(
        [record('ConflictingFact', 1, { status: 'conflict' })],
        { index_status: 'Embedding provider error' },
      );
    }
  }});

  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();
  await expect(page.locator('.mem-badges .health-dot-btn')).toHaveCount(0);
  await expect(page.locator('.mem-badges').getByRole('button', { name: 'Paused', exact: true })).toBeVisible();
  await expect(page.locator('.mem-badges').getByRole('button', { name: 'Index Issue', exact: true })).toBeVisible();
  const conflictPill = page.locator('.mem-badges').getByRole('button', { name: '1 conflicts', exact: true });
  await expect(conflictPill).toBeVisible();
  await conflictPill.click();
  await expect(page.locator('.mem-card')).toHaveCount(1);
});

test('recall tab replaces persistent feedback box with icon micro-buttons and inline L2 note composer', async ({ page }) => {
  const feedbackCommands: Extract<Command, { type: 'memory_feedback' }>[] = [];
  const usages: MemoryUsage[] = [{
    id: 'usage-1', task_id: 'layout-task-0', embedding_tokens: 12,
    created_at: '2026-12-01T10:00:00Z', excluded: {},
    packet: {
      scope: '/workspace/layout', role: 'executor', estimated_chars: 120,
      items: [
        {
          memory_id: 'mem-active', version: 2, title: 'Active recall item',
          content: 'Always verify changes.', content_start: 0, content_total: 22,
          confidence: 0.9, status: 'active', source_ids: [],
          purpose: 'causal_lesson', reason: 'matched scope',
        },
        {
          memory_id: 'mem-tentative', version: 1, title: 'Tentative recall item',
          content: 'Maybe prefer compact output.', content_start: 0, content_total: 28,
          confidence: 0.5, status: 'tentative', source_ids: [],
          purpose: 'causal_lesson', reason: 'semantic hit',
        },
      ],
    },
  }];

  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_memories') return snapshot([], { usages });
    if (command.type === 'memory_feedback') {
      feedbackCommands.push(command);
      return { type: 'ok', correlation: 0 };
    }
  }});

  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();
  await page.getByRole('navigation', { name: 'Memory sections' }).getByRole('button', { name: /Recalls/ }).click();

  await expect(page.locator('.feedback-bar')).toHaveCount(0);
  await expect(page.getByRole('textbox', { name: 'Feedback note' })).toHaveCount(0);

  const firstItem = page.locator('.recall-item').nth(0);
  const secondItem = page.locator('.recall-item').nth(1);
  await expect(firstItem.locator('.pill', { hasText: 'Active' })).toHaveCount(0);
  await expect(secondItem.locator('.pill.warn')).toHaveText('Tentative');

  const correctBtn = firstItem.getByRole('button', { name: 'Accurate', exact: true });
  const inapplicableBtn = firstItem.getByRole('button', { name: 'Not applicable', exact: true });
  const errorBtn = firstItem.getByRole('button', { name: 'Inaccurate', exact: true });
  await expect(correctBtn).toHaveText('');
  await expect(inapplicableBtn).toHaveText('');
  await expect(errorBtn).toHaveText('');

  await correctBtn.click();
  await expect.poll(() => feedbackCommands.length).toBe(1);
  expect(feedbackCommands[0]).toMatchObject({ usage_id: 'usage-1', memory_id: 'mem-active', kind: 'correct', note: '' });
  await expect(firstItem.locator('.recall-note-form')).toHaveCount(0);

  await inapplicableBtn.click();
  const noteInput = firstItem.getByRole('textbox', { name: 'Feedback note' });
  await expect(noteInput).toBeFocused();
  await noteInput.press('Escape');
  await expect(firstItem.locator('.recall-note-form')).toHaveCount(0);
  await expect(page.getByRole('navigation', { name: 'Memory sections' })).toBeVisible();

  await errorBtn.click();
  await noteInput.fill('Rule is outdated');
  await noteInput.press('Enter');
  await expect.poll(() => feedbackCommands.length).toBe(2);
  expect(feedbackCommands[1]).toMatchObject({ usage_id: 'usage-1', memory_id: 'mem-active', kind: 'error', note: 'Rule is outdated' });
  await expect(firstItem.locator('.recall-note-form')).toHaveCount(0);

  await inapplicableBtn.click();
  await expect(firstItem.getByRole('textbox', { name: 'Feedback note' })).toHaveValue('');
});
