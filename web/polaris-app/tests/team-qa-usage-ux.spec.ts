import { expect, test, type Page } from '@playwright/test';
import type { AgentNode, Event, ModelUsageReceipt, ProgressView, TaskRow } from '../src/lib/protocol/generated';
import { openFixtureApp, respond, runningTask } from './app-fixture';

const taskId = 'layout-task-0';

function mockClipboard(page: Page) {
  return page.addInitScript(() => {
    const writes: string[] = [];
    (window as unknown as { __copiedTexts: string[] }).__copiedTexts = writes;
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          writes.push(text);
        },
      },
    });
  });
}

async function copiedTexts(page: Page): Promise<string[]> {
  return page.evaluate(() => [...((window as unknown as { __copiedTexts?: string[] }).__copiedTexts ?? [])]);
}

function makeUsage(input: number, output: number, cached: number, unknown = 0, metered = 1) {
  return {
    metered_events: metered,
    input_tokens: input,
    output_tokens: output,
    cached_input_tokens: cached,
    input_tokens_without_cache_breakdown: unknown,
  };
}

test('role tree supports status filters, member search, subtree collapse/auto-expand, and role card cache/effort badges', async ({ page }) => {
  const agents: AgentNode[] = [
    {
      id: 'root',
      task_id: taskId,
      parent_id: null,
      role: 'assistant',
      model_binding: { profile_id: 'layout-provider', model_override: 'opus-lead', reasoning_effort: 'medium' },
      title: 'Lead Assistant',
      instruction: '',
      verification: null,
      status: 'waiting',
      wait_reason: 'subtasks',
      wait_target: 'Frontend Director',
      result: '',
    },
    {
      id: 'director',
      task_id: taskId,
      parent_id: 'root',
      role: 'tech_director',
      model_binding: { profile_id: 'layout-provider', model_override: 'opus-lead', reasoning_effort: 'high' },
      title: 'Frontend Director',
      instruction: 'Coordinate UI workers',
      verification: null,
      status: 'running',
      result: '',
    },
    {
      id: 'worker-ok',
      task_id: taskId,
      parent_id: 'director',
      role: 'executor',
      model_binding: { profile_id: 'layout-provider', model_override: 'sonnet-fast', reasoning_effort: 'high' },
      title: 'Style Worker',
      instruction: 'Polish badges',
      verification: null,
      status: 'succeeded',
      result: 'Finished badge layout',
    },
    {
      id: 'worker-fail',
      task_id: taskId,
      parent_id: 'director',
      role: 'executor',
      model_binding: { profile_id: 'layout-provider', model_override: 'gpt-debug' },
      title: 'API Worker',
      instruction: 'Wire endpoint',
      verification: null,
      status: 'failed',
      result: 'Connection refused on port 8080',
    },
    {
      id: 'qa',
      task_id: taskId,
      parent_id: 'root',
      role: 'quality_gate',
      model_binding: null,
      title: 'Independent QA',
      instruction: 'Audit changes',
      verification: null,
      status: 'succeeded',
      result: '',
    },
  ];

  const tasks: TaskRow[] = [
    {
      id: taskId,
      owner: null,
      title: runningTask,
      goal_text: runningTask,
      status: 'running',
      workspace: '/workspace/layout',
      temporary: false,
      autonomous: false,
      autonomous_background: false,
      archived_at: null,
      unread: null,
      updated_at: '2026-12-22T01:00:00Z',
    },
    {
      id: 'owned-sub-1',
      owner: { task_id: taskId, agent_id: 'director' },
      title: 'Nightly Benchmark',
      goal_text: 'Nightly Benchmark',
      status: 'succeeded',
      workspace: '/workspace/layout',
      temporary: false,
      autonomous: false,
      autonomous_background: false,
      archived_at: null,
      unread: null,
      updated_at: '2026-12-22T00:59:00Z',
    },
  ];

  const events: Event[] = [
    {
      seq: 1,
      task_id: taskId,
      agent_id: 'worker-ok',
      timestamp: '2026-12-22T00:01:00Z',
      executor_intent: null,
      kind: {
        type: 'role_activity',
        role: 'executor',
        status: 'completed',
        model: 'sonnet-fast',
        summary: 'Polished CSS tokens',
        input_tokens: 2000,
        output_tokens: 400,
        cached_input_tokens: 1500,
      },
    },
    {
      seq: 2,
      task_id: taskId,
      agent_id: 'worker-fail',
      timestamp: '2026-12-22T00:02:00Z',
      executor_intent: null,
      kind: {
        type: 'role_activity',
        role: 'executor',
        status: 'failed',
        model: 'gpt-debug',
        summary: 'Endpoint timeout',
        input_tokens: 1000,
        output_tokens: 100,
        cached_input_tokens: 0,
      },
    },
  ];

  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
      if (command.type === 'subscribe_task') {
        const snapshot = respond(command, seq);
        if (snapshot.type === 'task_snapshot') {
          return { ...snapshot, agents, recent_events: events };
        }
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const membersBtn = page.getByRole('button', { name: 'Members', exact: true });
  if ((await page.locator('.role-tree').count()) === 0) {
    await membersBtn.click();
  }

  const tree = page.locator('.role-tree');
  await expect(tree).toBeVisible();

  // Team overview displays total tokens and overall cache hit rate (1500 / 3000 = 50%)
  await expect(tree.locator('.team-metrics')).toContainText('3,500 tok');
  await expect(tree.locator('.team-metrics')).toContainText('50% cache');

  // RoleCard displays reasoning effort & cache hit rate badges where applicable
  const styleCard = tree.locator('.member-row').filter({ hasText: 'Style Worker' });
  await expect(styleCard.locator('.member-badge.effort')).toHaveText('High');
  await expect(styleCard.locator('.member-badge.cache')).toHaveText('75% cache');

  const apiCard = tree.locator('.member-row').filter({ hasText: 'API Worker' });
  await expect(apiCard.locator('.member-badge.cache')).toHaveCount(0);

  // Status filter keeps ancestor chain (Lead Assistant -> Frontend Director -> API Worker)
  const filterGroup = tree.getByRole('group', { name: 'Filter team members by status' });
  await filterGroup.getByRole('button', { name: /Failed/ }).click();
  await expect(apiCard).toBeVisible();
  await expect(
    tree.locator('.member-row').filter({ has: page.locator('.member-name', { hasText: 'Lead Assistant' }) }),
  ).toBeVisible();
  await expect(
    tree.locator('.member-row').filter({ has: page.locator('.member-name', { hasText: 'Frontend Director' }) }),
  ).toBeVisible();
  await expect(styleCard).toHaveCount(0);
  await expect(tree.locator('.child-task', { hasText: 'Nightly Benchmark' })).toHaveCount(0);

  // Return to All
  await filterGroup.getByRole('button', { name: /All/ }).click();
  await expect(styleCard).toBeVisible();
  await expect(tree.locator('.child-task', { hasText: 'Nightly Benchmark' })).toBeVisible();

  // Collapse Frontend Director subtree independently of selecting the row
  const collapseDirector = tree.getByRole('button', { name: 'Collapse subtasks of Frontend Director' });
  await expect(collapseDirector).toHaveAttribute('aria-expanded', 'true');
  await collapseDirector.click();
  const expandDirector = tree.getByRole('button', { name: 'Expand subtasks of Frontend Director' });
  await expect(expandDirector).toHaveAttribute('aria-expanded', 'false');
  await expect(expandDirector).toContainText('+3');
  await expect(styleCard).toHaveCount(0);

  // Searching auto-expands collapsed path to match hidden child task
  const searchBox = tree.getByRole('searchbox', { name: 'Search team members' });
  await searchBox.fill('nightly');
  await expect(tree.locator('.child-task', { hasText: 'Nightly Benchmark' })).toBeVisible();

  // No matches shows empty state and Reset filters restores full tree
  await searchBox.fill('nonexistent-xyz');
  await expect(tree.getByText('No matching members or subtasks')).toBeVisible();
  await tree.getByRole('button', { name: 'Reset filters' }).click();
  await expect(searchBox).toHaveValue('');

  // Search by model and clear with Escape key
  await searchBox.fill('SONNET-FAST');
  await expect(styleCard).toBeVisible();
  await expect(apiCard).toHaveCount(0);
  await searchBox.press('Escape');
  await expect(searchBox).toHaveValue('');
});

test('quality history supports verdict filters, expand/collapse all, report markdown copy, and check command copy', async ({ page }) => {
  await mockClipboard(page);

  const gate: AgentNode = {
    id: 'qa',
    task_id: taskId,
    parent_id: null,
    role: 'quality_gate',
    model_binding: null,
    title: 'Independent QA',
    instruction: 'Verify changes',
    verification: null,
    status: 'succeeded',
    result: '',
  };

  const events: Event[] = [
    {
      seq: 1,
      task_id: taskId,
      agent_id: 'qa',
      timestamp: '2026-12-22T01:00:01Z',
      executor_intent: null,
      kind: {
        type: 'quality_review',
        subject: 'worker',
        passed: false,
        reason: 'Missing empty input guard',
        criteria: ['Reject empty input'],
        checks: ['npm test (exit 1)'],
        evidence: ['modified: src/form.ts'],
      },
    },
    {
      seq: 2,
      task_id: taskId,
      agent_id: 'qa',
      timestamp: '2026-12-22T01:05:02Z',
      executor_intent: null,
      kind: {
        type: 'quality_review',
        subject: 'worker',
        passed: true,
        reason: 'Validation and unit tests verified',
        criteria: ['Reject empty input', 'Keep tests green'],
        checks: ['npm test (exit 0)', 'npm run check (exit 0)'],
        evidence: ['modified: src/form.ts', 'added: src/form.test.ts'],
      },
    },
  ];

  const zeroUsage = makeUsage(0, 0, 0, 0, 0);
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: null,
          task_id: taskId,
          recent_events: events,
          models: [],
          messages: [],
          agents: [
            { ...gate, id: 'root', role: 'assistant', title: 'Task Assistant' },
            { ...gate, id: 'worker', parent_id: 'root', role: 'executor', title: 'Form Executor' },
            gate,
          ],
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          status: 'running',
          goal_text: runningTask,
          progress: {
            steps: 3,
            tokens_used: 420,
            wall_clock_secs: 38,
            pct_used: 0,
            recorded_usage: zeroUsage,
            subtree_usage: zeroUsage,
          },
        };
      }
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: taskId, messages: [] };
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await page.getByRole('button', { name: 'Members', exact: true }).click();
  await page.getByRole('button', { name: /^Independent QA/ }).click();

  const report = page.getByRole('region', { name: 'QA Report' });
  await expect(report).toBeVisible();

  // Overview stats
  await expect(report.locator('.qa-stats')).toContainText('2 rounds');
  await expect(report.locator('.qa-stats')).toContainText('1 passed');
  await expect(report.locator('.qa-stats')).toContainText('1 rejected');

  // Expand all / Collapse all
  await expect(report.locator('> details[open]')).toHaveCount(1);
  await report.getByRole('button', { name: 'Expand all' }).click();
  await expect(report.locator('> details[open]')).toHaveCount(2);
  await report.getByRole('button', { name: 'Collapse all' }).click();
  await expect(report.locator('> details[open]')).toHaveCount(0);
  await report.getByRole('button', { name: 'Expand all' }).click();
  await expect(report.locator('> details[open]')).toHaveCount(2);

  // Copy report button inside summary does not collapse the details element
  const latestCard = report.locator('> details').first();
  const copyReportBtn = latestCard.getByRole('button', { name: 'Copy Round 2 QA report as Markdown' });
  await copyReportBtn.click();
  await expect(latestCard).toHaveAttribute('open', '');
  await expect(copyReportBtn).toContainText('Copied');

  const firstCopied = (await copiedTexts(page)).at(-1) ?? '';
  expect(firstCopied).toContain('## Round 2 · Passed');
  expect(firstCopied).toContain('Form Executor');
  expect(firstCopied).toContain('Validation and unit tests verified');
  expect(firstCopied).toContain('npm test (exit 0)');
  expect(firstCopied).toContain('modified: src/form.ts');

  // Click check command chip to copy stripped command
  const checkBtn = latestCard.locator('.check-chip.pass').first();
  await checkBtn.click();
  await expect(checkBtn).toHaveAttribute('aria-label', 'Copied check command');
  expect((await copiedTexts(page)).at(-1)).toBe('npm test');

  // Filter by Rejected / Passed
  const filterGroup = report.getByRole('group', { name: 'Filter QA rounds' });
  await filterGroup.getByRole('button', { name: 'Rejected (1)' }).click();
  await expect(report.locator('> details')).toHaveCount(1);
  await expect(report.locator('> details strong')).toHaveText('Rejected');

  await filterGroup.getByRole('button', { name: 'Passed (1)' }).click();
  await expect(report.locator('> details')).toHaveCount(1);
  await expect(report.locator('> details strong')).toHaveText('Passed');
});

test('model usage shows aggregate cache hit bar, multi-sort controls, share bars, and copies markdown table', async ({ page }) => {
  await mockClipboard(page);

  const makeReceipt = (seq: number, overrides: Partial<ModelUsageReceipt>): ModelUsageReceipt => ({
    seq,
    timestamp: `2026-12-22T01:00:0${seq}Z`,
    role: 'assistant',
    model: 'model-a',
    model_binding: { profile_id: 'layout-provider', model_override: 'model-a', reasoning_effort: 'high' },
    input_tokens: 1000,
    output_tokens: 100,
    cached_input_tokens: 500,
    ...overrides,
  });

  const makeEvent = (record: ModelUsageReceipt): Event => {
    const { seq, timestamp, ...usage } = record;
    return {
      seq,
      task_id: taskId,
      agent_id: 'root',
      timestamp,
      executor_intent: null,
      kind: { type: 'role_activity', summary: '', status: 'completed', ...usage },
    };
  };

  const events: Event[] = [
    // Group A (unknown cache, 3 calls, medium tokens)
    makeEvent(makeReceipt(1, { model: 'legacy-unknown', cached_input_tokens: null, input_tokens: 600, output_tokens: 100 })),
    makeEvent(makeReceipt(2, { model: 'legacy-unknown', cached_input_tokens: null, input_tokens: 600, output_tokens: 100 })),
    makeEvent(makeReceipt(3, { model: 'legacy-unknown', cached_input_tokens: null, input_tokens: 600, output_tokens: 100 })),
    // Group B (highest tokens + highest cache hit 90%, 2 calls)
    makeEvent(makeReceipt(4, { model: 'opus-heavy', role: 'tech_director', input_tokens: 5000, output_tokens: 500, cached_input_tokens: 4500 })),
    makeEvent(makeReceipt(5, { model: 'opus-heavy', role: 'tech_director', input_tokens: 5000, output_tokens: 500, cached_input_tokens: 4500 })),
    // Group C (most recent seq=6, lowest tokens, 20% cache hit, 1 call)
    makeEvent(makeReceipt(6, { model: 'mini-recent', role: 'executor', input_tokens: 1000, output_tokens: 100, cached_input_tokens: 200 })),
  ];

  const totalUsage = makeUsage(12_800, 1_400, 9_200, 1_800, 6);
  const progressView: ProgressView = {
    steps: 6,
    tokens_used: 14_200,
    wall_clock_secs: 45,
    pct_used: 0,
    recorded_usage: totalUsage,
    subtree_usage: totalUsage,
  };

  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'subscribe_task') {
        const snapshot = respond(command, seq);
        if (snapshot.type === 'task_snapshot') {
          return { ...snapshot, recent_events: events, progress: progressView };
        }
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await page.getByRole('button', { name: 'Run Details' }).click();

  const details = page.locator('.usage-details');
  const summary = details.locator('summary');
  await expect(summary).toHaveText('Task model usage');
  await summary.click();

  // Overview KPIs and visual cache hit bar (9200 / 11000 = 84%)
  const overview = details.locator('.usage-overview');
  await expect(overview).toContainText('In 12,800');
  await expect(overview).toContainText('Out 1,400');
  await expect(overview).toContainText('6 calls');
  await expect(overview).toContainText('Cache hit 84%');
  await expect(overview.locator('.cache-bar-wrap')).toHaveAttribute('aria-label', /84% cached/);

  const rows = details.locator('.usage-row');
  await expect(rows).toHaveCount(3);

  // Default order is Recent (seq 6 -> seq 5 -> seq 3)
  await expect(rows.nth(0)).toContainText('mini-recent');
  await expect(rows.nth(0).locator('.cache-rate-badge')).toHaveText('20% cache');
  await expect(rows.nth(1)).toContainText('opus-heavy');
  await expect(rows.nth(1).locator('.cache-rate-badge')).toHaveText('90% cache');
  await expect(rows.nth(2)).toContainText('legacy-unknown');
  await expect(rows.nth(2).locator('.cache-rate-badge')).toHaveCount(0);

  // Sort by Tokens (opus-heavy 11,000 > legacy-unknown 2,100 > mini-recent 1,100)
  const sortGroup = overview.getByRole('group', { name: 'Sort model usage' });
  await sortGroup.getByRole('button', { name: 'Tokens' }).click();
  await expect(rows.nth(0)).toContainText('opus-heavy');
  await expect(rows.nth(1)).toContainText('legacy-unknown');
  await expect(rows.nth(2)).toContainText('mini-recent');

  // Sort by Cache % (opus-heavy 90% > mini-recent 20% > legacy-unknown null)
  await sortGroup.getByRole('button', { name: 'Cache %' }).click();
  await expect(rows.nth(0)).toContainText('opus-heavy');
  await expect(rows.nth(1)).toContainText('mini-recent');
  await expect(rows.nth(2)).toContainText('legacy-unknown');

  // Sort by Calls (legacy-unknown 3 > opus-heavy 2 > mini-recent 1)
  await sortGroup.getByRole('button', { name: 'Calls' }).click();
  await expect(rows.nth(0)).toContainText('legacy-unknown');
  await expect(rows.nth(1)).toContainText('opus-heavy');
  await expect(rows.nth(2)).toContainText('mini-recent');

  // Copy Markdown usage table
  const copyBtn = overview.getByRole('button', { name: 'Copy model usage table as Markdown' });
  await copyBtn.click();
  await expect(copyBtn).toContainText('Copied');
  const mdTable = (await copiedTexts(page)).at(-1) ?? '';
  expect(mdTable).toContain('| Model | Role / Config | Calls | Input | Output | Cached | Cache Hit |');
  expect(mdTable).toContain('| opus-heavy |');
  expect(mdTable).toContain('| **Total** | — | **6** | **12,800** | **1,400** | **9,200** | **84%** |');

  // No horizontal overflow
  expect(await details.evaluate((el) => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
});
