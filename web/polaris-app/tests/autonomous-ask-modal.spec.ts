import { confirmCandidate } from './composition-events';
import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { AutonomousItem, AutonomousSnapshot, ServerEvent } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';

function makeAskItem(overrides: Partial<AutonomousItem> = {}): AutonomousItem {
  return {
    id: overrides.id ?? 'ask-item-1',
    kind: 'ask',
    status: 'active',
    workspace: overrides.workspace ?? '/workspace/layout',
    task_id: overrides.task_id === undefined ? 'ask-task-1' : overrides.task_id,
    title: overrides.title ?? 'Confirm rollout window',
    summary: overrides.summary ?? 'Ready to build and restart Polaris.',
    cost_summary: null,
    preview_artifact_id: null,
    preview_html: null,
    quick_replies: overrides.quick_replies ?? ['Proceed now', 'Wait'],
    commit_sha: null,
    unread: overrides.unread ?? true,
    created_at: '2026-12-18T01:00:00Z',
    updated_at: '2026-12-18T01:00:00Z',
  };
}

function makeSnapshot(
  items: AutonomousItem[],
  overrides: Partial<AutonomousSnapshot> = {},
): AutonomousSnapshot {
  return {
    settings: {
      ...fixtureSettings().autonomous,
      enabled: true,
      onboarding_dismissed: true,
    },
    items,
    needs_onboarding: overrides.needs_onboarding ?? false,
    onboarding_task_id: overrides.onboarding_task_id ?? null,
    host: null,
    providers: [],
    today_autonomous_tokens: 0,
  };
}

function makeTaskSnapshot(taskId: string, title: string, assistantText: string): ServerEvent {
  return {
    type: 'task_snapshot',
    title,
    task_id: taskId,
    recent_events: [],
    models: [],
    agents: [
      {
        id: 'agent-root',
        parent: null,
        role: 'assistant',
        status: 'running',
        title: '',
        instruction: '',
        result: '',
        error: '',
        model: '',
        reasoning_effort: null,
        created_at: '2026-12-18T01:00:00Z',
        updated_at: '2026-12-18T01:00:00Z',
      },
    ],
    messages: [
      {
        id: `msg-${taskId}-1`,
        task_id: taskId,
        seq: 1,
        sender: { type: 'role', role: { id: 'agent-root', role: 'assistant' } },
        kind: 'message',
        content: assistantText,
        private: false,
        reply_to: null,
        quote: null,
        images: [],
        deliveries: [],
        created_at: '2026-12-18T01:00:00Z',
      },
    ],
    use_memory: true,
    initial_images: [],
    can_resume: false,
    decisions: [],
    status: 'running',
    goal_text: '[AUTONOMOUS_CYCLE]',
    progress: {
      steps: 1,
      tokens_used: 100,
      wall_clock_secs: 5,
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

function push(socket: WebSocketRoute, seq: number, payload: ServerEvent) {
  socket.send(JSON.stringify({ seq, correlation: null, payload }));
}

test('a second question keeps its own prompt and quick replies in the shared mini-chat', async ({ page }) => {
  const item = makeAskItem({
    id: 'second-card',
    title: 'Check beta',
    summary: 'Review failed checks for beta?',
    quick_replies: ['Yes', 'Later'],
  });
  const answers: Array<[string, string | undefined]> = [];
  let socket!: WebSocketRoute;
  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot([item]) };
      }
      if (command.type === 'subscribe_task' && command.task_id === item.task_id) {
        const snapshot = makeTaskSnapshot(command.task_id, item.title, '');
        if (snapshot.type !== 'task_snapshot') throw new Error('expected task snapshot');
        const original = {
          id: 'first-answer', task_id: command.task_id, seq: 1,
          timestamp: '2026-12-18T01:00:00Z', sender: { type: 'user' as const },
          kind: 'message' as const, content: 'Yes', recipients: ['agent-root'],
          reply_to: null, quote: null, private: false, deliveries: [],
        };
        return {
          ...snapshot,
          agents: snapshot.agents.map((agent) => ({
            ...agent, parent_id: null, status: 'succeeded', result: 'Private response',
          })),
          messages: [
            {
              ...original, quote: {
                source: { type: 'autonomous_item', item_id: 'first-card' },
                text: 'Check alpha · alpha\nReview failed checks for alpha?',
              },
            },
            { ...original, seq: 2, id: 'dm', private: true, content: 'Private question' },
            {
              ...original, seq: 3, id: 'dm-response', sender: { type: 'role', role: 'agent-root' },
              kind: 'reply', content: 'Private response', recipients: [], reply_to: 'dm',
            },
            {
              ...original, seq: 4, id: 'dm-delivery', sender: { type: 'role', role: 'agent-root' },
              kind: 'delivery', content: 'Private delivery', recipients: [], reply_to: 'dm',
            },
          ],
        };
      }
      if (command.type === 'act_on_autonomous_item' && command.action === 'reply') {
        answers.push([command.id, command.note]);
        return { type: 'task_started', task_id: item.task_id! };
      }
    },
  });
  await page.locator('.speech-bubble .speech-tools button').first().click();
  const dialog = page.getByRole('dialog', { name: 'Check beta' });
  await expect(dialog.locator('.card-quote summary')).toHaveText('Check alpha · alpha');
  push(socket, 500, {
    type: 'task_generation', task_id: item.task_id!, agent_id: 'agent-root',
    status: 'Generating response', text: 'Private draft', detail: '',
  });
  push(socket, 501, {
    type: 'task_chat', task_id: item.task_id!, messages: [{
      id: 'public', seq: 5, task_id: item.task_id!, timestamp: '2026-12-18T01:01:00Z',
      sender: { type: 'role', role: 'agent-root' }, kind: 'reply', content: 'Public reply',
      recipients: [], reply_to: 'first-answer', quote: null, private: false, deliveries: [],
    }],
  });
  await expect(dialog).toContainText('Public reply');
  await expect(dialog).not.toContainText('Private');
  await expect(dialog.locator('.chat-bubble').last()).toHaveText(item.summary);
  const answer = dialog.getByRole('button', { name: 'Yes', exact: true });
  await answer.click();
  await expect(answer).toHaveCount(0);
  expect(answers).toEqual([[item.id, 'Yes']]);
});

test('expanding an ask card opens mini-chat without infinite subscribe loop, supports replying, and closes cleanly', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  let socket!: WebSocketRoute;
  let seq = 500;
  let subscribeCount = 0;
  let unsubscribeCount = 0;
  const sentMessages: string[] = [];
  const replyRequests: string[] = [];
  const item = makeAskItem();

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot([item]) };
      }
      if (command.type === 'subscribe_task' && command.task_id === 'ask-task-1') {
        subscribeCount++;
        return makeTaskSnapshot(
          'ask-task-1',
          'Confirm rollout window',
          'Should I proceed with building and restarting now?',
        );
      }
      if (command.type === 'unsubscribe_task' && command.task_id === 'ask-task-1') {
        unsubscribeCount++;
        return { type: 'ok', correlation: 0 };
      }
      if ((command.type === 'act_on_autonomous_item' && command.action === 'reply') ||
          (command.type === 'send_message' && command.task_id === 'ask-task-1')) {
        const card = command.type === 'act_on_autonomous_item';
        const content = card ? command.note! : command.content;
        const id = card ? command.request_id! : command.message_id;
        if (card) {
          expect(command.id).toBe(item.id);
          replyRequests.push(id);
          if (replyRequests.length === 1) {
            return { type: 'err', message: 'Server is updating', correlation: 0 };
          }
        }
        sentMessages.push(content);
        push(socket, seq++, {
          type: 'task_chat',
          task_id: 'ask-task-1',
          messages: [
            {
              id,
              task_id: 'ask-task-1',
              seq: sentMessages.length + 1,
              sender: { type: 'user' },
              kind: 'message',
              content,
              private: false,
              reply_to: null,
              quote: null,
              images: [],
              deliveries: [],
              created_at: '2026-12-18T01:01:00Z',
            },
          ],
        });
        return card ? { type: 'task_started', task_id: 'ask-task-1' } : { type: 'ok', correlation: 0 };
      }
    },
  });

  // Expand the ask speech bubble via the chat icon button.
  const bubble = page.locator('.speech-bubble');
  await expect(bubble).toBeVisible();
  await bubble.locator('.speech-tools button').first().click();

  const dialog = page.getByRole('dialog', { name: 'Confirm rollout window' });
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('Should I proceed with building and restarting now?');
  await expect(dialog).not.toContainText('Connecting');
  expect({ pageErrors, subscribeCount, unsubscribeCount }).toEqual({
    pageErrors: [],
    subscribeCount: 1,
    unsubscribeCount: 0,
  });

  // Continue the conversation inside the modal.
  const input = dialog.locator('.mini-chat-input');
  await input.fill('Go ahead and deploy');
  await dialog.locator('.mini-send-btn').click();
  await expect(dialog.getByRole('alert')).toContainText('Server is updating');
  await expect(input).toHaveValue('Go ahead and deploy');
  await dialog.locator('.mini-send-btn').click();
  await expect(dialog).toContainText('Go ahead and deploy');
  await expect(input).toHaveValue('');
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  await input.fill('Check the logs');
  await confirmCandidate(input);
  await expect(input).toHaveValue('Check the logs');
  expect(sentMessages).toEqual(['Go ahead and deploy']);
  await input.press('Enter');
  await expect(dialog).toContainText('Check the logs');
  expect(sentMessages).toEqual(['Go ahead and deploy', 'Check the logs']);
  expect(replyRequests).toHaveLength(2);
  expect(replyRequests[0]).toBeTruthy();
  expect(replyRequests[1]).toBe(replyRequests[0]);

  // Close via the X button.
  await dialog.getByRole('button', { name: 'Close' }).click();
  await expect(dialog).toHaveCount(0);
  await expect.poll(() => unsubscribeCount).toBe(1);

  // Reopen and close via Escape.
  await bubble.locator('.speech-tools button').first().click();
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('Should I proceed with building and restarting now?');
  expect(subscribeCount).toBe(2);
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect.poll(() => unsubscribeCount).toBe(2);
  expect(pageErrors).toEqual([]);
});

test('shows subscription error instead of staying stuck on Connecting and still closes cleanly', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const item = makeAskItem({ id: 'ask-err-1', task_id: 'missing-task-1', title: 'Stale ask card' });

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot([item]) };
      }
      if (command.type === 'subscribe_task' && command.task_id === 'missing-task-1') {
        return { type: 'err', message: 'task not found' };
      }
    },
  });

  await page.locator('.speech-bubble .speech-tools button').first().click();
  const dialog = page.getByRole('dialog', { name: 'Stale ask card' });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole('alert')).toContainText('task not found');
  await expect(dialog).not.toContainText('Connecting');

  // Close via backdrop click.
  await page.locator('.auto-modal-backdrop').click({ position: { x: 8, y: 8 } });
  await expect(dialog).toHaveCount(0);
  expect(pageErrors).toEqual([]);
});

test('onboarding chat modal connects once and closes without reactive depth errors', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  let subscribeCount = 0;
  let unsubscribeCount = 0;

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return {
          type: 'autonomous_snapshot',
          snapshot: makeSnapshot([], {
            needs_onboarding: true,
            onboarding_task_id: 'onboarding-task-1',
          }),
        };
      }
      if (command.type === 'subscribe_task' && command.task_id === 'onboarding-task-1') {
        subscribeCount++;
        return makeTaskSnapshot(
          'onboarding-task-1',
          'Autonomous setup',
          'How proactive would you like Polaris to be?',
        );
      }
      if (command.type === 'unsubscribe_task' && command.task_id === 'onboarding-task-1') {
        unsubscribeCount++;
        return { type: 'ok', correlation: 0 };
      }
    },
  });

  await page.locator('.speech-bubble .speech-actions button').first().click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('How proactive would you like Polaris to be?');
  await expect(dialog).not.toContainText('Connecting');
  expect({ pageErrors, subscribeCount, unsubscribeCount }).toEqual({
    pageErrors: [],
    subscribeCount: 1,
    unsubscribeCount: 0,
  });

  await dialog.getByRole('button', { name: 'Close' }).click();
  await expect(dialog).toHaveCount(0);
  await expect.poll(() => unsubscribeCount).toBe(1);
  expect(pageErrors).toEqual([]);
});
