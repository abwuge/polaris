import { expect, test } from '@playwright/test';
import type {
  MemoryChange,
  MemoryJob,
  MemoryRecord,
  MemoryUsage,
  ServerEvent,
} from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

type MemoryRecordWithLock = MemoryRecord & { locked?: boolean };

function makeRecord(
  id: string,
  overrides: Partial<MemoryRecordWithLock> = {},
): MemoryRecordWithLock {
  return {
    id,
    version: 1,
    scope: 'global',
    title: id,
    content: `Body for ${id}`,
    status: 'active',
    confidence: 0.9,
    source_ids: [],
    inference: false,
    scope_reason: '',
    valid_from: null,
    valid_until: null,
    supersedes: [],
    roles: [],
    created_at: '2026-12-01T10:00:00Z',
    updated_at: '2026-12-01T10:00:00Z',
    paths: [],
    related_ids: [],
    ...overrides,
  };
}

function makeSnapshot(
  records: MemoryRecordWithLock[],
  overrides: Partial<
    Extract<ServerEvent, { type: 'memory_snapshot' }>['snapshot']
  > = {},
): ServerEvent {
  return {
    type: 'memory_snapshot',
    snapshot: {
      records: records as MemoryRecord[],
      revisions: [],
      changes: [],
      usages: [],
      evidence: [],
      jobs: [],
      index_status: 'ready · indexed 4/4 · retries 0',
      ...overrides,
    },
  };
}

test('multi-dimensional filters show scoped counts, badges, lock icons, search highlights, and reset', async ({
  page,
}) => {
  const records: MemoryRecordWithLock[] = [
    makeRecord('pref-locked', {
      scope: 'global',
      status: 'active',
      purpose: 'user_preference',
      locked: true,
      title: 'Monochrome Icon Style',
      content: 'Always prefer clean monochrome Lucide icons without emoji.',
      updated_at: '2026-12-05T10:00:00Z',
    }),
    makeRecord('lesson-tentative', {
      scope: '/workspace/polaris',
      status: 'tentative',
      purpose: 'causal_lesson',
      title: 'Playwright BaseURL Lesson',
      content: 'Run Playwright tests from web/polaris-app to resolve relative baseURL.',
      updated_at: '2026-12-04T10:00:00Z',
    }),
    makeRecord('decision-conflict', {
      scope: '/workspace/polaris',
      status: 'conflict',
      purpose: 'design_decision',
      title: 'KaTeX MathML Rendering',
      content: 'Render KaTeX equations with MathML output for offline reliability.',
      updated_at: '2026-12-06T10:00:00Z',
    }),
    makeRecord('nav-archived', {
      scope: '/workspace/polaris',
      status: 'archived',
      purpose: 'source_navigation',
      title: 'Legacy Router Map',
      content: 'Old routing table before refactor.',
      updated_at: '2026-12-01T10:00:00Z',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_memories') return makeSnapshot(records);
    },
  });

  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();

  const statusGroup = page.getByRole('group', { name: 'Filter by status' });
  await expect(statusGroup.getByRole('button', { name: /All\s*3/ })).toBeVisible();
  await expect(statusGroup.getByRole('button', { name: /Conflict\s*1/ })).toBeVisible();
  await expect(statusGroup.getByRole('button', { name: /Active\s*1/ })).toBeVisible();
  await expect(statusGroup.getByRole('button', { name: /Tentative\s*1/ })).toBeVisible();
  await expect(statusGroup.getByRole('button', { name: /Archived & Deleted\s*1/ })).toBeVisible();

  // Scope changes update status chip counts accurately
  await page.locator('.scope-rail').getByRole('button', { name: /polaris/ }).click();
  await expect(statusGroup.getByRole('button', { name: /All\s*2/ })).toBeVisible();
  await expect(statusGroup.getByRole('button', { name: /Active\s*0/ })).toBeVisible();
  await expect(statusGroup.getByRole('button', { name: /Tentative\s*1/ })).toBeVisible();

  // Reset filters restores all scopes
  await page.getByRole('button', { name: 'Reset filters' }).click();
  await expect(page.locator('.mem-card')).toHaveCount(3);

  // Purpose badge and lock icon visible on cards
  const lockedCard = page.locator('[data-memory-card-id="pref-locked"]');
  await expect(lockedCard.locator('.purpose-badge')).toHaveText('Preference');
  await expect(lockedCard.locator('.mem-lock-icon')).toBeVisible();

  // Purpose filter narrows to causal_lesson
  const purposeGroup = page.getByRole('group', { name: 'Filter by purpose' });
  await purposeGroup.getByRole('button', { name: /Lesson\s*1/ }).click();
  await expect(page.locator('.mem-card')).toHaveCount(1);
  await expect(page.locator('[data-memory-card-id="lesson-tentative"]')).toBeVisible();
  await page.getByRole('button', { name: 'Reset filters' }).click();

  // Locked-only toggle filters locked records
  const lockedToggle = page.getByRole('checkbox', { name: /Locked only/ });
  await lockedToggle.check();
  await expect(page.locator('.mem-card')).toHaveCount(1);
  await expect(lockedCard).toBeVisible();
  await lockedToggle.uncheck();

  // Search highlights matched title/excerpt fragments and supports clear button
  const searchInput = page.getByRole('textbox', { name: 'Search memories' });
  await searchInput.fill('monochrome');
  await expect(page.locator('.mem-card')).toHaveCount(1);
  await expect(lockedCard.locator('mark.search-hit')).toHaveCount(2);
  await page.getByRole('button', { name: 'Clear search' }).click();
  await expect(searchInput).toHaveValue('');
  await expect(page.locator('.mem-card')).toHaveCount(3);
});

test('continuous review supports keyboard navigation, prev/next counter, copy content, Escape close, and tentative quick actions', async ({
  page,
}) => {
  const savedRecords: MemoryRecord[] = [];
  let records: MemoryRecordWithLock[] = [
    makeRecord('m-1', {
      title: 'First Active Rule',
      content: 'Copyable first memory body',
      status: 'active',
      updated_at: '2026-12-06T10:00:00Z',
    }),
    makeRecord('m-2', {
      title: 'Second Tentative Rule',
      content: 'Verify tentative workflow quickly',
      status: 'tentative',
      updated_at: '2026-12-05T10:00:00Z',
    }),
    makeRecord('m-3', {
      title: 'Third Tentative Rule',
      content: 'Can be archived in one click',
      status: 'tentative',
      updated_at: '2026-12-04T10:00:00Z',
    }),
  ];

  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'clipboard', {
      value: {
        writeText: async (text: string) => {
          (window as unknown as { __copied?: string }).__copied = text;
        },
      },
      configurable: true,
    });
  });

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_memories') return makeSnapshot(records);
      if (command.type === 'save_memory') {
        const updated = { ...command.record, version: command.record.version + 1 };
        savedRecords.push(updated);
        records = records.map((r) => (r.id === updated.id ? updated : r));
        return { type: 'memory_saved', record: updated };
      }
    },
  });

  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();

  // Select first card and verify inspector counter + prev/next buttons
  await page.locator('[data-memory-card-id="m-1"]').click();
  const pos = page.locator('[data-inspector-position]');
  await expect(pos).toHaveText('1 / 3');
  await expect(page.getByRole('button', { name: 'Previous memory' })).toBeDisabled();

  // Copy content button provides copied feedback
  await page.getByRole('button', { name: 'Copy content' }).click();
  await expect(page.getByRole('button', { name: 'Copied' })).toBeVisible();

  // Next button moves to m-2 (tentative)
  await page.getByRole('button', { name: 'Next memory' }).click();
  await expect(pos).toHaveText('2 / 3');
  await expect(page.locator('.editor-title-input')).toHaveValue('Second Tentative Rule');

  // Tentative review banner confirms active in one click
  const tentativeBanner = page.locator('.tentative-banner');
  await expect(tentativeBanner).toBeVisible();
  await tentativeBanner.getByRole('button', { name: 'Confirm Active' }).click();
  await expect.poll(() => savedRecords.at(-1)?.status).toBe('active');
  await expect(tentativeBanner).toHaveCount(0);

  // Keyboard navigation with j / ArrowUp / ArrowDown
  await page.locator('.lib-list-scroll').click({ position: { x: 10, y: 10 } });
  await page.keyboard.press('j');
  await expect(pos).toHaveText('3 / 3');
  await expect(page.locator('.editor-title-input')).toHaveValue('Third Tentative Rule');

  await page.keyboard.press('ArrowUp');
  await expect(pos).toHaveText('2 / 3');

  // Escape closes detail drawer without closing Memory Library
  await page.keyboard.press('Escape');
  await expect(page.locator('.lib-editor-pane')).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Memory Library' })).toBeVisible();
});

test('changes diff highlights lines, supports keyword search and cross-tab jump with filter relaxation, plus recalls search and jobs status filters', async ({
  page,
}) => {
  const recA = makeRecord('mem-alpha', {
    scope: '/workspace/alpha',
    status: 'tentative',
    purpose: 'causal_lesson',
    title: 'Alpha Build Note',
    content: 'line one\nnew build command\nline three',
    version: 2,
    updated_at: '2026-12-06T10:00:00Z',
  });
  const recB = makeRecord('mem-beta', {
    scope: 'global',
    status: 'active',
    purpose: 'user_preference',
    title: 'Beta Preference',
    content: 'Keep responses concise',
    version: 1,
    updated_at: '2026-12-05T10:00:00Z',
  });

  const changes: MemoryChange[] = [
    {
      id: 'chg-1',
      memory_id: recA.id,
      before: { ...recA, version: 1, content: 'line one\nold build command\nline three' },
      after: recA,
      actor: 'reflector',
      reason: 'Updated build command',
      created_at: '2026-12-06T10:00:00Z',
    },
    {
      id: 'chg-2',
      memory_id: recB.id,
      before: null,
      after: recB,
      actor: 'user',
      reason: 'User specified',
      created_at: '2026-12-05T10:00:00Z',
    },
  ];

  const usages: MemoryUsage[] = [
    {
      id: 'u-1',
      task_id: 'task-alpha',
      tree_path: [],
      candidates: [],
      dynamic_additions: [],
      embedding_tokens: 10,
      excluded: {},
      created_at: '2026-12-06T10:05:00Z',
      packet: {
        role: 'assistant',
        scope: '/workspace/alpha',
        estimated_chars: 140,
        items: [
          {
            memory_id: recA.id,
            version: 2,
            title: recA.title,
            content: recA.content,
            content_start: 0,
            content_total: recA.content.length,
            confidence: 0.9,
            status: 'tentative',
            source_ids: [],
            purpose: 'causal_lesson',
            reason: 'workspace match',
          },
        ],
      },
    },
    {
      id: 'u-2',
      task_id: 'task-beta',
      tree_path: [],
      candidates: [],
      dynamic_additions: [],
      embedding_tokens: 8,
      excluded: {},
      created_at: '2026-12-06T09:00:00Z',
      packet: {
        role: 'executor',
        scope: 'global',
        estimated_chars: 90,
        items: [
          {
            memory_id: recB.id,
            version: 1,
            title: recB.title,
            content: recB.content,
            content_start: 0,
            content_total: recB.content.length,
            confidence: 0.95,
            status: 'active',
            source_ids: [],
            purpose: 'user_preference',
            reason: 'global rule',
          },
        ],
      },
    },
  ];

  const jobs: MemoryJob[] = [
    {
      id: 'job-failed',
      task_id: 'task-alpha',
      status: 'failed',
      attempts: 3,
      message: 'Provider timeout during reflection',
      tokens_used: 0,
      input_tokens: null,
      output_tokens: null,
      cached_input_tokens: null,
      unconfirmed_tokens: 0,
    },
    {
      id: 'job-running',
      task_id: 'task-beta',
      status: 'running',
      attempts: 1,
      message: '',
      tokens_used: 0,
      input_tokens: null,
      output_tokens: null,
      cached_input_tokens: null,
      unconfirmed_tokens: 0,
    },
    {
      id: 'job-ok',
      task_id: null,
      status: 'succeeded',
      attempts: 1,
      message: '',
      tokens_used: 200,
      input_tokens: 150,
      output_tokens: 50,
      cached_input_tokens: 20,
      unconfirmed_tokens: 0,
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_memories') {
        return makeSnapshot([recA, recB], { changes, usages, jobs });
      }
    },
  });

  await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();

  // Restrict Library filter so mem-alpha (tentative, /workspace/alpha) is hidden
  await page.getByRole('group', { name: 'Filter by status' }).getByRole('button', { name: /Active/ }).click();
  await expect(page.locator('[data-memory-card-id="mem-alpha"]')).toHaveCount(0);

  // Changes tab: line-level diff + search + jump back to Library
  const nav = page.getByRole('navigation', { name: 'Memory sections' });
  await nav.getByRole('button', { name: /Changes/ }).click();

  const firstChange = page.locator('.change-card').first();
  await expect(firstChange.locator('.diff-pane.before .diff-line.removed')).toContainText('old build command');
  await expect(firstChange.locator('.diff-pane.after .diff-line.added')).toContainText('new build command');
  await expect(firstChange.locator('.diff-pane.after .diff-line.unchanged')).toHaveCount(2);
  await expect(firstChange.getByRole('button', { name: 'Undo', exact: true })).toBeVisible();

  await page.getByRole('textbox', { name: 'Filter changes' }).fill('old build');
  await expect(page.locator('.change-card')).toHaveCount(1);

  // Clicking change title jumps to Library, relaxes conflicting filter, and opens detail
  await firstChange.getByRole('button', { name: 'Alpha Build Note' }).click();
  await expect(page.locator('.lib-editor-pane')).toBeVisible();
  await expect(page.locator('.editor-title-input')).toHaveValue('Alpha Build Note');
  await expect(page.locator('[data-memory-card-id="mem-alpha"].selected')).toBeVisible();

  // Recalls tab: keyword filter and cross-tab jump
  await nav.getByRole('button', { name: /Recalls/ }).click();
  await page.getByRole('textbox', { name: 'Filter recalls' }).fill('executor');
  await expect(page.locator('.recall-card')).toHaveCount(1);
  await page.locator('.recall-card').getByRole('button', { name: 'Beta Preference' }).click();
  await expect(page.locator('.editor-title-input')).toHaveValue('Beta Preference');

  // Jobs tab: status filter chips with counts
  await nav.getByRole('button', { name: /Background Jobs/ }).click();
  const jobsFilter = page.getByRole('group', { name: 'Filter jobs by status' });
  await expect(jobsFilter.getByRole('button', { name: /All\s*3/ })).toBeVisible();
  await expect(jobsFilter.getByRole('button', { name: /Failed\s*1/ })).toBeVisible();
  await expect(jobsFilter.getByRole('button', { name: /Running\s*1/ })).toBeVisible();
  await expect(jobsFilter.getByRole('button', { name: /Succeeded\s*1/ })).toBeVisible();

  await jobsFilter.getByRole('button', { name: /Failed\s*1/ }).click();
  await expect(page.locator('.job-card')).toHaveCount(1);
  await expect(page.locator('.job-card')).toContainText('Provider timeout during reflection');
  await expect(page.getByRole('button', { name: 'Retry', exact: true })).toBeVisible();
});
