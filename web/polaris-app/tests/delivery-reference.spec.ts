import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';
import type { AgentNode, ChatMessage, Command, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, respond, runningTask } from './app-fixture';

const task = 'layout-task-0';
const root: AgentNode = {
  id: 'root', task_id: task, parent_id: null, role: 'assistant', status: 'running',
  title: 'Root', model_binding: null, instruction: '', verification: null, result: '',
};
const worker: AgentNode = { ...root, id: 'worker', title: 'Worker', role: 'executor', parent_id: root.id };
const text = '旧记录 <img src="https://invalid.example/test"> [test](https://invalid.example/)';
const note = { component: 'src/example', token: 'scope-v1' };

function edit(seq: number): ChatMessage {
  return {
    id: 'edit-' + seq, task_id: task, timestamp: '2026-12-16T08:00:00Z', seq,
    kind: 'tool', sender: { type: 'role', role: root.id }, recipients: [], content: 'write complete',
    tool: { kind: 'edit', target: 'src/example/app.rs', intent: 'Update code', lines_changed: 3 },
    deliveries: [], quote: null, private: false, reply_to: null,
  };
}

async function fixture(page: Page, initial = [edit(1)]) {
  const sent: Extract<Command, { type: 'send_message' }>[] = [];
  const reads: Extract<Command, { type: 'get_delivery_review' }>[] = [];
  let socket: WebSocketRoute;
  let seq = 900;
  const state = {
    available: true, rejectSend: false, delayed: false, disconnect: false, token: note.token,
    release: undefined as undefined | (() => void),
    push(payload: ServerEvent) { socket.send(JSON.stringify({ seq: seq++, correlation: null, payload })); },
    reads, sent,
    draft: page.getByRole('textbox', { name: 'Chat message' }),
    review: page.getByRole('button', { name: 'Review a past delivery note' }),
    attach: page.getByRole('button', { name: 'Use as reference for this message' }),
    remove: page.getByRole('button', { name: 'Remove delivery note' }),
  };
  await openFixtureApp(page, {
    connect(ws) { socket = ws; },
    command(command, attempt, ws, correlation) {
      if (command.type === 'subscribe_task' && command.task_id === task) {
        const event = respond(command, correlation);
        if (event.type === 'task_snapshot') return { ...event, agents: [root, worker], messages: initial };
      }
      if (command.type === 'get_delivery_review') {
        reads.push(command);
        const payload = {
          type: 'delivery_review' as const, task_id: command.task_id,
          review: state.available && (!command.token || command.token === state.token) ?
            { component: note.component, token: state.token, ...(command.token ? { text } : {}) } : null,
        };
        if (state.delayed && command.token) {
          state.release = () => ws.send(JSON.stringify({ seq: seq++, correlation, payload }));
          return false;
        }
        return payload;
      }
      if (command.type === 'send_message') {
        sent.push(command);
        if (state.disconnect && attempt === 1) {
          ws.close({ code: 1012 });
          return false;
        }
        if (state.rejectSend) return { type: 'err', correlation, message: 'Expired delivery reference' };
        return { type: 'ok', correlation };
      }
      if (command.type === 'set_task_memory') return { type: 'ok', correlation };
    },
  });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(state.draft).toBeVisible();
  return state;
}

test('a delivery note is read on demand as plain text, attached only on explicit public send, and removable', async ({ page }) => {
  const f = await fixture(page);
  await expect(f.review).toBeVisible();
  expect(f.reads).toEqual([{ type: 'get_delivery_review', task_id: task }]);
  await f.review.click();
  const panel = page.locator('.delivery-reference');
  await expect(panel.locator('blockquote')).toHaveText(text);
  await expect(panel.locator('img, a')).toHaveCount(0);
  await f.attach.click();
  await expect(f.draft).toHaveValue('');
  await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeDisabled();
  await f.draft.press('Enter');
  expect(f.sent).toHaveLength(0);
  await f.draft.fill('Only prepare a package.');
  await f.remove.click();
  await expect(f.draft).toHaveValue('Only prepare a package.');
  await f.review.click();
  await f.attach.click();
  await f.draft.press('Enter');
  await expect(f.draft).toHaveValue('');
  expect(f.sent).toHaveLength(1);
  expect(f.sent[0]).toMatchObject({
    content: 'Only prepare a package.', recipients: [root.id], broadcast: false,
    delivery_reference: note.token, task_id: task,
  });
  expect(JSON.stringify(f.sent[0])).not.toContain('旧记录');
  await expect(f.remove).toHaveCount(0);
  await f.draft.fill('Another question');
  await f.draft.press('Enter');
  await expect.poll(() => f.sent.length).toBe(2);
  expect(f.sent[1]).not.toHaveProperty('delivery_reference');
});

test('a stale submission keeps the draft, never retries without consent, and a different payload gets a new id', async ({ page }) => {
  const f = await fixture(page);
  await f.draft.fill('My scope is unchanged.');
  await f.review.click();
  await f.attach.click();
  f.rejectSend = true;
  await f.draft.press('Enter');
  await expect(page.locator('.failed-hint')).toContainText('Expired delivery reference');
  await expect(f.draft).toHaveValue('My scope is unchanged.');
  await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeDisabled();
  await f.draft.press('Enter');
  expect(f.sent).toHaveLength(1);
  f.rejectSend = false;
  await f.remove.click();
  await f.draft.press('Enter');
  await expect(f.draft).toHaveValue('');
  expect(f.sent).toHaveLength(2);
  expect(f.sent[1]).not.toHaveProperty('delivery_reference');
  expect(f.sent[1].message_id).not.toBe(f.sent[0].message_id);
});

test('a late detail response cannot reattach after a user revision, disabled memory, or revocation', async ({ page }) => {
  const f = await fixture(page, []);
  const chat = (...messages: ChatMessage[]) => f.push({ type: 'task_chat', task_id: task, messages });
  chat({ ...edit(1), sender: { type: 'role', role: worker.id } },
    { ...edit(2), tool: { ...edit(2).tool!, lines_changed: 0 } },
    { ...edit(3), tool: { ...edit(3).tool!, error: 'failed' } });
  chat(edit(4));
  await expect(f.review).toBeVisible();
  expect(f.reads).toHaveLength(1);
  f.delayed = true;
  await f.review.click();
  await expect.poll(() => !!f.release).toBe(true);
  chat({ ...edit(5), sender: { type: 'user' }, content: 'Only report progress', kind: 'message', tool: undefined });
  await expect(page.locator('.delivery-reference')).toHaveCount(0);
  f.release!();
  f.delayed = false;
  chat(edit(4));
  chat(edit(6));
  await expect(f.review).toBeVisible();
  await expect(f.attach).toHaveCount(0);
  await f.review.click();
  await f.attach.click();
  f.available = false;
  f.push({ type: 'memory_changed' });
  await expect(page.getByRole('button', { name: 'Delivery note attached' })).toHaveCount(0);
  await expect(page.locator('.delivery-reference')).toContainText('remove');
  await f.remove.click();
  expect(f.reads.at(-1)).not.toHaveProperty('token');
  f.available = true;
  chat(edit(7));
  await f.review.click();
  await expect(f.attach).toBeVisible();
  await page.getByRole('button', { name: 'Disable long-term memory for this task' }).click();
  await expect(page.locator('.delivery-reference')).toHaveCount(0);
  await f.draft.fill('Only discuss this task');
  await f.draft.press('Enter');
  await expect.poll(() => f.sent.length).toBe(1);
  expect(f.sent[0]).not.toHaveProperty('delivery_reference');
});

test('switching tasks or recipients discards the selection but not the typed draft', async ({ page }) => {
  const f = await fixture(page);
  await f.review.click();
  await f.attach.click();
  await f.draft.fill('Keep this draft');
  f.delayed = true;
  await page.getByRole('button', { name: 'Delivery note attached' }).click();
  await expect.poll(() => !!f.release).toBe(true);
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Previous layout task 1' }).click();
  await expect(f.draft).toHaveValue('');
  f.release!();
  f.delayed = false;
  await expect(f.remove).toHaveCount(0);
  await expect(page.locator('body')).not.toContainText('旧记录');
  const storage = await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]));
  expect(storage).not.toContain('旧记录');
  expect(storage).not.toContain(note.token);
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(f.draft).toHaveValue('Keep this draft');
  await expect(f.review).toHaveAttribute('aria-expanded', 'false');
  await f.review.click();
  await f.attach.click();
  await page.getByRole('tab', { name: /Group/ }).click();
  await expect(page.locator('.delivery-reference')).toHaveCount(0);
  await page.getByRole('button', { name: 'Members', exact: true }).click();
  await page.getByRole('button', { name: /^Worker/ }).click();
  await expect(page.locator('.delivery-reference')).toHaveCount(0);
  await f.draft.fill('Private note');
  await f.draft.press('Enter');
  await expect.poll(() => f.sent.length).toBe(1);
  expect(f.sent[0]).toMatchObject({ private: true, recipients: [worker.id] });
  expect(f.sent[0]).not.toHaveProperty('delivery_reference');
});

test('reconnect replays only the explicitly submitted command, with its original id and reference', async ({ page }) => {
  const f = await fixture(page);
  await f.review.click();
  await f.attach.click();
  f.disconnect = true;
  await f.draft.fill('Compare the two release options');
  await f.draft.press('Enter');
  await expect.poll(() => f.sent.length, { timeout: 10000 }).toBe(2);
  expect(f.sent[1]).toEqual(f.sent[0]);
  expect(f.sent[1].delivery_reference).toBe(note.token);
  await expect(f.draft).toHaveValue('');
  await expect(f.remove).toHaveCount(0);
});

test('changing task visibility drops the panel and a hidden hint does not fetch the record on usage updates', async ({ page }) => {
  const f = await fixture(page);
  await expect(f.review).toBeVisible();
  f.push({ type: 'memory_changed' });
  f.push({ type: 'memory_changed' });
  await f.review.focus();
  await f.review.press('Enter');
  await expect(f.attach).toBeVisible();
  expect(f.reads).toHaveLength(2);
  expect(f.reads[1].token).toBe(note.token);
  await page.setViewportSize({ width: 390, height: 760 });
  await expect.poll(() => page.locator('.sidebar').evaluate(el => el.getBoundingClientRect().right)).toBeLessThanOrEqual(0);
  await expectNoHorizontalOverflow(page);
  await expectUnobstructed(f.attach);
  await expectUnobstructed(f.draft);
  await f.attach.press('Enter');
  await expect(f.draft).toBeFocused();
  await f.draft.fill('Unsent draft');
  const list = respond({ type: 'list_tasks' }, 77);
  if (list.type !== 'task_list') throw new Error('missing task fixture');
  f.push({ ...list, tasks: list.tasks.map((row) => row.id === task ?
    { ...row, archived_at: '2026-12-16T08:10:00Z' } : row) });
  await expect(page.locator('.delivery-reference')).toHaveCount(0);
  await expect(f.draft).toHaveValue('Unsent draft');
  expect(f.sent).toEqual([]);
});

test('removing a pending reference prevents late details from reopening the panel', async ({ page }) => {
  const f = await fixture(page);
  await f.review.click();
  await f.attach.click();
  f.delayed = true;
  await page.getByRole('button', { name: 'Delivery note attached' }).click();
  await expect.poll(() => !!f.release).toBe(true);
  await f.remove.click();
  f.release!();
  await expect(f.review).toHaveAttribute('aria-expanded', 'false');
  await f.draft.fill('Check only');
  await f.draft.press('Enter');
  await expect(f.draft).toHaveValue('');
  expect(f.sent[0]).not.toHaveProperty('delivery_reference');
  await expect(f.attach).toHaveCount(0);
});

test('further edits preserve an unchanged attachment; changed evidence cannot silently alter a draft', async ({ page }) => {
  const f = await fixture(page);
  await f.draft.fill('Explain the change first.');
  await f.review.click();
  await f.attach.click();
  const chat = (seq: number) => f.push({ type: 'task_chat', task_id: task, messages: [edit(seq)] });
  chat(2);
  await expect.poll(() => f.reads.length).toBe(3);
  await expect(f.remove).toBeVisible();
  expect(f.reads.at(-1)).not.toHaveProperty('token');
  f.token = 'scope-v2';
  chat(3);
  const send = page.getByRole('button', { name: 'Send', exact: true });
  await expect(send).toBeDisabled();
  await expect(page.locator('.delivery-reference')).toContainText('remove');
  await f.draft.press('Enter');
  await expect(f.draft).toHaveValue('Explain the change first.');
  expect(f.sent).toHaveLength(0);
  await f.review.click();
  await expect(send).toBeDisabled();
  await f.attach.click();
  await expect(send).toBeEnabled();
  await f.draft.press('Enter');
  await expect(f.draft).toHaveValue('');
  expect(f.sent).toHaveLength(1);
  expect(f.sent[0].delivery_reference).toBe('scope-v2');
});

test('an intervening request cannot silently drop a reference while the reader is typing', async ({ page }) => {
  const f = await fixture(page);
  const send = page.getByRole('button', { name: 'Send', exact: true });
  await f.draft.fill('Review this first.');
  await f.review.click();
  await f.attach.click();
  await expect(send).toBeEnabled();
  f.push({ type: 'task_chat', task_id: task, messages: [{
    ...edit(2), kind: 'message', sender: { type: 'user' }, recipients: [root.id],
    content: 'Do not deploy.', tool: undefined,
  }] });
  await expect(page.getByRole('button', { name: 'Delivery note attached' })).toHaveCount(0);
  await expect(send).toBeDisabled();
  await f.draft.press('Enter');
  await expect(f.draft).toHaveValue('Review this first.');
  expect(f.sent).toHaveLength(0);
  await f.remove.click();
  await expect(send).toBeEnabled();
  expect(f.sent).toHaveLength(0);
  f.push({ type: 'task_chat', task_id: task, messages: [edit(3)] });
  await f.review.click();
  await f.attach.click();
  f.push({ type: 'task_chat', task_id: task, messages: [{
    ...edit(4), kind: 'handoff', sender: { type: 'role', role: worker.id },
    recipients: [root.id], content: 'The scope changed.', tool: undefined,
  }] });
  await expect(send).toBeDisabled();
  await expect(page.locator('.delivery-reference blockquote')).toHaveCount(0);
  await expect(f.draft).toHaveValue('Review this first.');
});
