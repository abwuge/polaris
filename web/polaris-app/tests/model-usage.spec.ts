import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import type { Command, Event, Frame, ModelUsageReceipt, ProgressView, ServerEvent } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp, respond, runningTask } from './app-fixture';

const firstTask = 'layout-task-0';
const secondTask = 'layout-task-1';

function receipt(seq: number, overrides: Partial<ModelUsageReceipt> = {}): ModelUsageReceipt {
  return {
    seq, timestamp: new Date(seq * 1000).toISOString(), role: 'assistant', model: 'sample-v2',
    model_binding: { profile_id: 'layout-provider', model_override: 'sample-v2', reasoning_effort: 'high' },
    input_tokens: 1_234, output_tokens: 11, cached_input_tokens: 40, ...overrides,
  };
}

function activity(record: ModelUsageReceipt, task_id = firstTask): Event {
  const { seq, timestamp, ...usage } = record;
  return {
    task_id, seq, timestamp, agent_id: usage.role === 'quality_gate' ? 'reviewer' : 'root', executor_intent: null,
    kind: { type: 'role_activity', summary: '', status: 'completed', ...usage },
  };
}

function unmetered(seq: number): Event {
  return activity(receipt(seq, { input_tokens: 0, output_tokens: 0 }));
}

function progress(count: number, subtreeCount = count): ProgressView {
  const usage = { metered_events: count, input_tokens: count * 1_234, output_tokens: count * 11,
    cached_input_tokens: count * 40, input_tokens_without_cache_breakdown: 0 };
  return { steps: 3, tokens_used: 420, wall_clock_secs: 38, pct_used: 0,
    recorded_usage: usage, subtree_usage: { ...usage, metered_events: subtreeCount } };
}

type UsageCommand = Extract<Command, { type: 'get_task_usage' }>;
type PendingPage = UsageCommand & {
  finish: (receipts: ModelUsageReceipt[], next_before: number | null) => void;
  fail: () => void;
};

async function fixture(page: Page, snapshots: Record<string, { events: Event[]; progress: ProgressView }>, limit?: number) {
  const requests: PendingPage[] = [];
  const reconnectedSnapshots: Array<() => void> = [];
  let ws: WebSocketRoute;
  function send(socket: WebSocketRoute, payload: ServerEvent, correlation: number | null = null) {
    const frame: Frame<ServerEvent> = { seq: correlation ?? 9_000, correlation, payload };
    socket.send(JSON.stringify(frame));
  }
  await openFixtureApp(page, { command(command, attempt, socket, seq) {
    if (command.type === 'get_settings' && limit !== undefined) {
      const settings = fixtureSettings();
      settings.tuning.recent_events_limit = limit;
      settings.tuning.reconnect_delay_ms = 80;
      settings.tuning.reconnect_cap_ms = 120;
      return { type: 'settings', settings };
    }
    if (command.type === 'subscribe_task') {
      ws = socket;
      const data = snapshots[command.task_id];
      const snapshot = respond(command, seq);
      if (!data || snapshot.type !== 'task_snapshot') throw new Error('Expected a task snapshot');
      const current = { ...snapshot, recent_events: data.events, progress: data.progress };
      if (attempt > 1) {
        reconnectedSnapshots.push(() => send(socket, current, seq));
        return false;
      }
      return current;
    }
    if (command.type === 'get_task_usage') {
      requests.push({ ...command,
        finish: (receipts, next_before) => send(socket, { type: 'task_usage', task_id: command.task_id, receipts, next_before }, seq),
        fail: () => send(socket, { type: 'err', correlation: seq, message: 'Usage fixture error' }, seq),
      });
      return false;
    }
  } });
  return {
    requests,
    reconnectedSnapshots,
    disconnect: () => ws.close({ code: 1012 }),
    cursors: () => requests.map(({ task_id, before }) => [task_id, before]),
    push: (record: Event) => send(ws, { type: 'task_event', task_id: record.task_id, event: record }),
    pushProgress: (task_id: string, count: number) => send(ws, { type: 'task_progress', task_id, progress: progress(count) }),
  };
}

async function showUsage(page: Page, label = runningTask) {
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: label }).click();
  await page.getByRole('button', { name: 'Run Details' }).click();
  const details = page.locator('.usage-details');
  const summary = details.locator('summary');
  await expect(summary).toHaveText('Task model usage');
  return { details, summary, rows: details.locator('.usage-row') };
}

test('short tasks group exact counts by role, connection and effort without requesting history', async ({ page }) => {
  const mock = await fixture(page, { [firstTask]: {
    events: [
      activity(receipt(1, { model_binding: undefined, cached_input_tokens: null })),
      activity(receipt(2, { model_binding: { profile_id: 'layout-provider', model_override: 'sample-v2', reasoning_effort: 'medium' }, cached_input_tokens: 0 })),
      activity(receipt(3, { role: 'quality_gate' })),
      activity(receipt(4, { model_binding: { profile_id: 'retired-private-id', model_override: 'sample-v2', reasoning_effort: 'high' }, cached_input_tokens: 1_234 })),
      activity(receipt(5)),
      activity(receipt(6, { input_tokens: 1_235, cached_input_tokens: null })),
      activity(receipt(7, { model: 'independent-conversation' }), secondTask),
    ],
    progress: progress(6, 20),
  } });
  const { details, summary, rows } = await showUsage(page);
  await expect(rows).toHaveCount(0);
  expect(mock.cursors()).toEqual([]);
  await summary.press('Enter');
  await expect(rows).toHaveCount(5);
  await expect(details).not.toContainText('retired-private-id');
  await expect(details).not.toContainText('independent-conversation');
  await expect(rows.first()).toContainText('Assistant · High · Layout test provider');
  await expect(rows.first()).toContainText('In 2,469 · Out 22');
  await expect(rows.first()).toContainText('Cached 40');
  await expect(rows.first()).toContainText('Uncached 1,194');
  await expect(rows.first()).toContainText('Uncategorized 1,235');
  await expect(rows.nth(1)).toContainText('Uncached 0');
  await expect(rows.nth(2)).toContainText('Quality Gate · High');
  await expect(rows.nth(3)).toContainText('Assistant · Medium');
  await expect(rows.last()).not.toContainText('Uncached');
  await expect(rows.last()).not.toContainText('High');
  const button = details.getByRole('button', { name: '2 receipts' });
  await button.press('Enter');
  const turns = rows.first().locator('.receipt');
  await expect(turns).toHaveCount(2);
  await expect(turns.first()).toContainText('In 1,235');
  await expect(turns.first()).not.toContainText('Uncached');
  await expect(turns.last()).toContainText('In 1,234');
  await expect(button).toHaveAttribute('aria-expanded', 'true');
  expect(await details.evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
  await summary.click();
  await expect(rows).toHaveCount(0);
  expect(mock.cursors()).toEqual([]);
});

test('reconnection refills the missing head and tail without moving an older receipt', async ({ page }) => {
  const snapshots = { [firstTask]: { events: [activity(receipt(130))], progress: progress(130) } };
  const mock = await fixture(page, snapshots, 2);
  const { details, summary, rows } = await showUsage(page);
  await summary.click();
  await expect.poll(mock.cursors).toEqual([[firstTask, null]]);
  const history = (newest: number) => Array.from({ length: Math.min(128, newest) }, (_, i) => receipt(newest - i));
  mock.requests[0].finish(history(130), 3);
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [firstTask, 3]]);
  await details.getByRole('button', { name: '128 receipts' }).click();
  await details.getByRole('button', { name: 'Older receipts' }).click();
  const firstVisible = rows.first().locator('.receipt time').first();
  await expect(firstVisible).toHaveAttribute('datetime', receipt(110).timestamp);

  // The active page loses its connection. A full page of *newer* decisions
  // since our last receipt has already fallen outside the replacement tail.
  snapshots[firstTask] = { events: [activity(receipt(260)), unmetered(261)], progress: progress(260) };
  await mock.disconnect();
  await expect.poll(() => mock.reconnectedSnapshots.length).toBe(1);
  expect(mock.requests).toHaveLength(2);
  mock.reconnectedSnapshots[0]();
  await expect(summary).toContainText('129 of 260 receipts');
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [firstTask, 3], [firstTask, null]]);
  mock.requests[2].finish(history(260), 133);
  await expect.poll(() => mock.requests[3]?.before).toBe(133);
  mock.requests[3].finish(history(132), 5);
  await expect.poll(() => mock.requests[4]?.before).toBe(5);
  mock.requests[4].finish(history(4), null);
  await expect(summary).toHaveText('Task model usage');
  await expect(rows.first()).toContainText('In 320,840 · Out 2,860');
  await expect(firstVisible).toHaveAttribute('datetime', receipt(110).timestamp);
  await expect(details.getByRole('button', { name: 'Retry' })).toHaveCount(0);
  expect(mock.requests).toHaveLength(5);
});

test('first expansion during resubscription waits for the new task snapshot', async ({ page }) => {
  const mock = await fixture(page, { [firstTask]: { events: [activity(receipt(3))], progress: progress(3) } }, 1);
  const { summary, rows } = await showUsage(page);
  await mock.disconnect();
  await expect.poll(() => mock.reconnectedSnapshots.length).toBe(1);
  await summary.click();
  await expect(summary).toContainText('1 of 3 receipts');
  await expect(rows.first()).toContainText('In 1,234 · Out 11');
  expect(mock.requests).toHaveLength(0);
  mock.reconnectedSnapshots[0]();
  await expect.poll(mock.cursors).toEqual([[firstTask, null]]);
  mock.requests[0].finish([receipt(3), receipt(2), receipt(1)], null);
  await expect(summary).toHaveText('Task model usage');
  await expect(rows.first()).toContainText('In 3,702 · Out 33');
  expect(mock.requests).toHaveLength(1);
});

test('a delayed page from the old connection cannot replace the new cursor or clear its loading state', async ({ page }) => {
  const mock = await fixture(page, { [firstTask]: { events: [activity(receipt(4))], progress: progress(4) } }, 2);
  const { summary, details } = await showUsage(page);
  // A closed socket rejects pending requests. Hold just the delivery of a
  // response the first socket already received, leaving the replacement free.
  const delayed = await page.evaluateHandle(async () => {
    const modulePath = '/src/lib/protocol/client.ts';
    const { PolarisClient } = await import(modulePath) as typeof import('../src/lib/protocol/client');
    const original = PolarisClient.prototype.request;
    let received = false;
    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    PolarisClient.prototype.request = function (command) {
      const response = original.call(this, command);
      if (command.type !== 'get_task_usage') return response;
      PolarisClient.prototype.request = original;
      return response.finally(() => { received = true; return gate; });
    };
    return { release, received: () => received };
  });
  await summary.click();
  await expect.poll(mock.cursors).toEqual([[firstTask, null]]);
  mock.requests[0].finish([receipt(4), receipt(3)], 3);
  await expect.poll(() => delayed.evaluate(state => state.received())).toBe(true);
  await mock.disconnect();
  await expect.poll(() => mock.reconnectedSnapshots.length).toBe(1);
  expect(mock.requests).toHaveLength(1);
  mock.reconnectedSnapshots[0]();
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [firstTask, null]]);
  mock.requests[1].finish([receipt(4), receipt(3), receipt(2)], 2);
  await expect.poll(() => mock.requests[2]?.before).toBe(2);
  await delayed.evaluate(state => state.release());
  await expect(details.getByRole('status')).toHaveText('Loading older usage…');
  mock.requests[2].finish([receipt(1)], null);
  await expect(summary).toHaveText('Task model usage');
  await expect(details.getByRole('button', { name: '4 receipts' })).toBeVisible();
  expect(mock.cursors()).toEqual([[firstTask, null], [firstTask, null], [firstTask, 2]]);
});

test('long history merges overlapping pages, pinned QA and live receipts after the tail slides', async ({ page }) => {
  const oldQa = receipt(2, { role: 'quality_gate', model: 'pinned-audit' });
  const modelTurn = (seq: number) => seq === oldQa.seq ? oldQa : receipt(seq);
  const mock = await fixture(page, { [firstTask]: {
    events: [activity(oldQa), activity(modelTurn(141)), unmetered(142)], progress: progress(141),
  } }, 2);
  const { details, summary, rows } = await showUsage(page);
  expect(mock.cursors()).toEqual([]);
  await summary.click();
  await expect(summary).toContainText('2 of 141 receipts');
  await expect.poll(mock.cursors).toEqual([[firstTask, null]]);

  // Closing the inspector doesn't issue another request or lose in-flight state.
  await page.getByRole('button', { name: 'Collapse inspector' }).click();
  const live = receipt(143, { model: 'live-turn', input_tokens: 2_345 });
  mock.push(activity(live));
  mock.push(unmetered(144));
  mock.push(unmetered(145));
  mock.pushProgress(firstTask, 142);
  await page.getByRole('button', { name: 'Run Details' }).click();
  await expect(summary).toHaveText('Task model usage');
  await summary.click();
  await expect(summary).toContainText('3 of 142 receipts');
  await expect(rows.first()).toContainText('live-turn');
  expect(mock.cursors()).toEqual([[firstTask, null]]);

  mock.requests[0].finish(Array.from({ length: 128 }, (_, i) => modelTurn(141 - i)), 14);
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [firstTask, 14]]);
  await expect(summary).toContainText('130 of 142 receipts');
  // Replay a boundary entry and the old QA event already in the live window.
  mock.requests[1].finish(Array.from({ length: 14 }, (_, i) => modelTurn(14 - i)), null);
  await expect(summary).toHaveText('Task model usage');
  await expect(rows).toHaveCount(3);
  await expect(rows.first()).toContainText('In 2,345 · Out 11');
  await expect(rows.nth(1)).toContainText('In 172,760 · Out 1,540');
  await expect(rows.last()).toContainText('pinned-audit');
  await expect(rows.last()).toContainText('In 1,234 · Out 11');
  const group = rows.filter({ hasText: 'sample-v2' });
  await group.getByRole('button', { name: '140 receipts' }).press('Enter');
  const times = group.locator('.receipt time');
  await expect(times).toHaveCount(20);
  await expect(times.first()).toHaveAttribute('datetime', receipt(141).timestamp);
  await expect(group.getByRole('button', { name: 'Newer receipts' })).toBeDisabled();
  await group.getByRole('button', { name: 'Older receipts' }).click();
  await expect(times.first()).toHaveAttribute('datetime', receipt(121).timestamp);
  await group.getByRole('button', { name: 'Oldest receipts' }).click();
  await expect(times.last()).toHaveAttribute('datetime', receipt(1).timestamp);
  await expect(times.first()).toHaveAttribute('datetime', receipt(21).timestamp);
  await expect(group.getByRole('button', { name: 'Older receipts' })).toBeDisabled();
  // Incoming activity must not replace the receipt currently being inspected.
  mock.push(activity(receipt(146)));
  mock.pushProgress(firstTask, 143);
  await expect(group.getByRole('button', { name: '141 receipts' })).toBeVisible();
  await expect(times.first()).toHaveAttribute('datetime', receipt(21).timestamp);
  await expect(times.last()).toHaveAttribute('datetime', receipt(1).timestamp);
  await group.getByRole('button', { name: 'Newer receipts' }).press('Enter');
  await expect(times.first()).toHaveAttribute('datetime', receipt(41).timestamp);
  await group.getByRole('button', { name: 'Newest receipts' }).click();
  await expect(times.first()).toHaveAttribute('datetime', receipt(146).timestamp);
  await expect(times).toHaveCount(20);
  expect(await details.evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
  expect(mock.cursors()).toEqual([[firstTask, null], [firstTask, 14]]);
});

test('quick task switches ignore stale history and reuse a still-pending page on return', async ({ page }) => {
  const mock = await fixture(page, {
    [firstTask]: { events: [], progress: progress(1) },
    [secondTask]: { events: [], progress: progress(2) },
  });
  const first = await showUsage(page);
  await first.summary.click();
  await expect.poll(mock.cursors).toEqual([[firstTask, null]]);

  const second = await showUsage(page, 'Previous layout task 1');
  await second.summary.click();
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [secondTask, null]]);

  const { details, summary, rows } = await showUsage(page);
  await summary.click();
  await expect(details.getByRole('status')).toHaveText('Loading older usage…');
  await expect(summary).toContainText('0 of 1 receipts');
  expect(mock.cursors()).toEqual([[firstTask, null], [secondTask, null]]);
  mock.requests[1].finish([receipt(1, { model: 'stale-task-model' })], 1);
  mock.requests[0].finish([receipt(1, { model: 'selected-task-model' })], null);
  await expect(summary).toHaveText('Task model usage');
  await expect(rows).toHaveCount(1);
  await expect(details).toContainText('selected-task-model');
  await expect(details).not.toContainText('stale-task-model');
  expect(mock.cursors()).toEqual([[firstTask, null], [secondTask, null]]);
});

test('an empty recent window can recover from a failed and a non-advancing page', async ({ page }) => {
  const mock = await fixture(page, { [firstTask]: { events: [unmetered(4)], progress: progress(3) } });
  const { details, summary, rows } = await showUsage(page);
  expect(mock.cursors()).toEqual([]);
  await summary.click();
  await expect(summary).toContainText('0 of 3 receipts');
  await expect(details.getByRole('status')).toHaveText('Loading older usage…');
  await expect.poll(mock.cursors).toEqual([[firstTask, null]]);

  mock.requests[0].finish([receipt(3)], 3);
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [firstTask, 3]]);
  mock.requests[1].fail();
  const retry = details.getByRole('button', { name: 'Retry' });
  await expect(details.getByRole('status')).toHaveText('Could not load all usage.');
  await expect(summary).toContainText('1 of 3 receipts');
  await expect(rows.first()).toContainText('In 1,234 · Out 11');
  await summary.click();
  mock.push(unmetered(5));
  mock.pushProgress(firstTask, 3);
  await summary.click();
  await expect(retry).toBeVisible();
  expect(mock.cursors()).toEqual([[firstTask, null], [firstTask, 3]]);

  await retry.press('Enter');
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [firstTask, 3], [firstTask, 3]]);
  mock.requests[2].finish([receipt(3)], 3);
  await expect(retry).toBeVisible();
  await expect(summary).toContainText('1 of 3 receipts');
  expect(mock.requests).toHaveLength(3);

  await retry.click();
  await expect.poll(() => mock.requests.length).toBe(4);
  mock.requests[3].finish([], null);
  await expect(retry).toBeVisible();
  await expect(rows.first()).toContainText('In 1,234 · Out 11');
  expect(mock.requests).toHaveLength(4);

  await retry.click();
  await expect.poll(mock.cursors).toEqual([[firstTask, null], [firstTask, 3], [firstTask, 3], [firstTask, 3], [firstTask, null]]);
  mock.requests[4].finish([receipt(3), receipt(2), receipt(1)], null);
  await expect(summary).toHaveText('Task model usage');
  await expect(retry).toHaveCount(0);
  await expect(rows.first()).toContainText('In 3,702 · Out 33');
  await expect(details.getByRole('button', { name: '3 receipts' })).toBeVisible();
  expect(mock.requests).toHaveLength(5);
});
