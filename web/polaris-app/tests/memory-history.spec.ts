import { expect, test } from '@playwright/test';
import type { AppSettings, Command, MemoryRecord, MemoryUsage, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

function record(id: string, version = 2, overrides: Partial<MemoryRecord> = {}): MemoryRecord {
  return {
    id, version, scope: 'global', title: id, content: `${id} v${version}`,
    status: 'active', confidence: 1, source_ids: [], inference: false, scope_reason: '',
    valid_from: null, valid_until: null, supersedes: [], roles: [], locked: false,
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
  await page.locator('.sidebar').getByRole('button', { name: '记忆', exact: true }).click();
  await page.locator('.mem-card').filter({ hasText: 'Alpha' }).click();
  expect(details).toEqual([]);
  await page.getByText('来源证据与版本历史').click();
  await expect.poll(() => details).toEqual(['Alpha']);
  await page.locator('.mem-card').filter({ hasText: 'Beta' }).click();
  await expect(page.locator('.rev-content')).toHaveText('Beta v1');
  respondA();
  await page.getByRole('button', { name: '恢复此版本' }).click();
  await expect(page.getByRole('textbox', { name: '正文内容' })).toHaveValue('Beta v3');
  expect(restores).toEqual(['Beta']);
  expect(snapshots).toBe(1);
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
  await page.locator('.sidebar').getByRole('button', { name: '记忆', exact: true }).click();
  await page.getByRole('tab', { name: '图谱' }).click();
  await expect(page.locator('[data-graph-node]')).toHaveCount(2);
  await expect(page.locator('.edge-group.supersedes')).toHaveCount(0);
  refresh();
  await expect(page.locator('.edge-group.supersedes')).toHaveCount(1);
});

test('memory panel uses compact icon chrome, health dot vs warning pills, card badges, and header lock toggle', async ({ page }) => {
  const saved: MemoryRecord[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_memories') {
      return snapshot(
        [
          record('LockedActive', 2, { status: 'active', locked: true, confidence: 0.85 }),
          record('TentativeRule', 1, { status: 'tentative', locked: false, confidence: 0.6 }),
        ],
        { index_status: 'ready · 已索引 2/2 · 重试 0' },
      );
    }
    if (command.type === 'save_memory') {
      saved.push(command.record);
      return { type: 'memory_saved', record: { ...command.record, version: command.record.version + 1 } };
    }
  }});

  await page.locator('.sidebar').getByRole('button', { name: '记忆', exact: true }).click();

  // Single exit icon button in header; no duplicate rail back button
  await expect(page.locator('.rail-back-btn')).toHaveCount(0);
  await expect(page.getByRole('button', { name: /返回任务/ })).toHaveCount(0);
  const closeBtn = page.getByRole('button', { name: '返回', exact: true });
  await expect(closeBtn).toHaveCount(1);
  await expect(closeBtn).toHaveText('');
  await expect(closeBtn).toHaveAttribute('title', '关闭记忆库 (Esc)');

  // Compact header & view toggle controls
  await expect(page.getByRole('button', { name: '刷新', exact: true })).toHaveText('');
  await expect(page.getByRole('button', { name: '新增记忆', exact: true })).toHaveText('新增');
  await expect(page.getByRole('tab', { name: '列表', exact: true })).toHaveText('');
  await expect(page.getByRole('tab', { name: '图谱', exact: true })).toHaveText('');

  // Healthy state merges index + maintenance into a green status dot button
  const healthDot = page.locator('.mem-badges .health-dot-btn');
  await expect(healthDot).toBeVisible();
  await expect(healthDot.locator('.status-dot.online')).toBeVisible();
  await expect(healthDot).toHaveAttribute('aria-label', /自动维护运行中.*ready · 已索引 2\/2/);
  await expect(page.locator('.mem-badges .pill')).toHaveCount(0);

  // Active card omits '有效' pill, shows pure lock icon without text, and icon+number stats
  const activeCard = page.locator('.mem-card').filter({ hasText: 'LockedActive' });
  await expect(activeCard.locator('.pill')).toHaveCount(0);
  await expect(activeCard.locator('.mem-lock-icon')).toBeVisible();
  await expect(activeCard).not.toContainText('锁定');
  await expect(activeCard).not.toContainText('有效');
  await expect(activeCard).not.toContainText('置信度');
  await expect(activeCard.locator('.meta-stat[title="置信度"]')).toContainText('85%');

  // Non-active card still shows its status pill
  const tentativeCard = page.locator('.mem-card').filter({ hasText: 'TentativeRule' });
  await expect(tentativeCard.locator('.pill')).toHaveText('暂定');

  // Lock switch moved into editor inspector header bar
  await activeCard.click();
  await expect(page.locator('.toggle-strip')).not.toContainText('锁定');
  const lockBtn = page.locator('.inspector-bar').getByRole('button', { name: '锁定记忆', exact: true });
  await expect(lockBtn).toHaveAttribute('aria-pressed', 'true');
  await expect(lockBtn).toHaveAttribute('title', /已锁定/);
  await lockBtn.click();
  await expect(lockBtn).toHaveAttribute('aria-pressed', 'false');
  await expect(lockBtn).toHaveAttribute('title', /点击锁定/);
  await page.getByRole('button', { name: '保存记忆', exact: true }).click();
  await expect.poll(() => saved.at(-1)?.locked).toBe(false);

  // Clicking the health dot opens settings memory tab
  await healthDot.click();
  await expect(page.getByRole('navigation', { name: '设置分类' })).toBeVisible();
});

test('memory header expands warning pills on paused maintenance, index error, or conflicts', async ({ page }) => {
  await openFixtureApp(page, { command(command) {
    if (command.type === 'get_settings') {
      const roles = { profile_id: '', model_override: '' };
      const settings: AppSettings = {
        executor: roles, quality_gate: roles, tech_director: roles,
        primary_provider: 'layout-provider', model_preference: '', default_workspace: '/workspace/layout',
        task_budget: { max_steps: null, max_tokens: null, max_wall_clock_secs: null },
        default_max_revisions: null,
        context: { enabled: true, trigger_bytes: null, keep_recent_steps: 6 },
        files: { max_file_mib: 16, max_files: 12, max_total_mib: 64 },
        memory: {
          enabled: true, maintenance_paused: true, reflection: roles,
          recall_max_chars: null, reflection_max_tokens: null, reflection_daily_tokens: null,
          reflection_timeout_secs: 60,
          embedding: { provider: null, remote: { credential_id: '', endpoint: '', model: '' } },
        },
      };
      return { type: 'settings', settings };
    }
    if (command.type === 'get_memories') {
      return snapshot(
        [record('ConflictingFact', 1, { status: 'conflict' })],
        { index_status: '向量 Provider 不可用' },
      );
    }
  }});

  await page.locator('.sidebar').getByRole('button', { name: '记忆', exact: true }).click();
  await expect(page.locator('.mem-badges .health-dot-btn')).toHaveCount(0);
  await expect(page.locator('.mem-badges').getByRole('button', { name: '维护已暂停', exact: true })).toBeVisible();
  await expect(page.locator('.mem-badges').getByRole('button', { name: '索引异常', exact: true })).toBeVisible();
  const conflictPill = page.locator('.mem-badges').getByRole('button', { name: '1 冲突', exact: true });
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

  await page.locator('.sidebar').getByRole('button', { name: '记忆', exact: true }).click();
  await page.getByRole('navigation', { name: '记忆导航' }).getByRole('button', { name: /召回记录/ }).click();

  await expect(page.locator('.feedback-bar')).toHaveCount(0);
  await expect(page.getByRole('textbox', { name: '反馈说明' })).toHaveCount(0);

  const firstItem = page.locator('.recall-item').nth(0);
  const secondItem = page.locator('.recall-item').nth(1);
  await expect(firstItem).not.toContainText('有效');
  await expect(secondItem.locator('.pill.warn')).toHaveText('暂定');

  const correctBtn = firstItem.getByRole('button', { name: '正确', exact: true });
  const inapplicableBtn = firstItem.getByRole('button', { name: '不适用', exact: true });
  const errorBtn = firstItem.getByRole('button', { name: '内容错误', exact: true });
  await expect(correctBtn).toHaveText('');
  await expect(inapplicableBtn).toHaveText('');
  await expect(errorBtn).toHaveText('');

  await correctBtn.click();
  await expect.poll(() => feedbackCommands.length).toBe(1);
  expect(feedbackCommands[0]).toMatchObject({ usage_id: 'usage-1', memory_id: 'mem-active', kind: 'correct', note: '' });
  await expect(firstItem.locator('.recall-note-form')).toHaveCount(0);

  await inapplicableBtn.click();
  const noteInput = firstItem.getByRole('textbox', { name: '反馈说明' });
  await expect(noteInput).toBeFocused();
  await noteInput.press('Escape');
  await expect(firstItem.locator('.recall-note-form')).toHaveCount(0);
  await expect(page.getByRole('navigation', { name: '记忆导航' })).toBeVisible();

  await errorBtn.click();
  await noteInput.fill('规则已过时');
  await noteInput.press('Enter');
  await expect.poll(() => feedbackCommands.length).toBe(2);
  expect(feedbackCommands[1]).toMatchObject({ usage_id: 'usage-1', memory_id: 'mem-active', kind: 'error', note: '规则已过时' });
  await expect(firstItem.locator('.recall-note-form')).toHaveCount(0);

  await inapplicableBtn.click();
  await expect(firstItem.getByRole('textbox', { name: '反馈说明' })).toHaveValue('');
});
