import { expect, test } from '@playwright/test';
import type { MemoryRecord, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

function record(id: string, version = 2): MemoryRecord {
  return {
    id, version, scope: 'global', title: id, content: `${id} v${version}`,
    status: 'active', confidence: 1, source_ids: [], inference: false, scope_reason: '',
    valid_from: null, valid_until: null, supersedes: [], roles: [], locked: false,
    created_at: '2026-11-01', updated_at: '2026-11-01', paths: [], related_ids: [],
  };
}

function snapshot(records: MemoryRecord[]): ServerEvent {
  return { type: 'memory_snapshot', snapshot: {
    records, revisions: [], changes: [], usages: [], evidence: [], jobs: [], index_status: 'disabled',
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
