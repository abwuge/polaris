import { expect, test, type Locator, type Page, type WebSocketRoute } from '@playwright/test';
import type {
  AgentNode,
  ChatMessage,
  Command,
  Event,
  ImageAttachment,
  ServerEvent,
  TaskRow,
  TaskStatus,
} from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const pngImage: ImageAttachment = {
  mime: 'png',
  data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC',
};

const emptyUsage = {
  metered_events: 0,
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  input_tokens_without_cache_breakdown: 0,
};

function makeAssistant(status: AgentNode['status'] = 'running'): AgentNode {
  return {
    id: 'assistant',
    task_id: taskId,
    parent_id: null,
    role: 'assistant',
    title: 'Test Assistant',
    status,
    model_binding: null,
    instruction: '',
    verification: null,
    result: '',
  };
}

function makeSnapshot(opts: {
  status?: TaskStatus;
  agents?: AgentNode[];
  messages?: ChatMessage[];
  recent_events?: Event[];
} = {}): Extract<ServerEvent, { type: 'task_snapshot' }> {
  return {
    type: 'task_snapshot',
    title: null,
    task_id: taskId,
    goal_text: runningTask,
    status: opts.status ?? 'running',
    agents: opts.agents ?? [makeAssistant()],
    messages: opts.messages ?? [],
    recent_events: opts.recent_events ?? [],
    models: [],
    use_memory: true,
    initial_images: [],
    decisions: [],
    can_resume: false,
    progress: {
      steps: 0,
      tokens_used: 0,
      wall_clock_secs: 0,
      pct_used: 0,
      recorded_usage: emptyUsage,
      subtree_usage: emptyUsage,
    },
  };
}

async function pastePng(input: Locator) {
  await input.evaluate((element, data) => {
    const clipboard = new DataTransfer();
    const bytes = Uint8Array.from(atob(data), (char) => char.charCodeAt(0));
    clipboard.items.add(new File([bytes], 'clipboard.png', { type: 'image/png' }));
    element.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard, bubbles: true, cancelable: true }));
  }, pngImage.data);
}

test('composer toggles between stop and send during pending/running tasks and prevents duplicate stop requests', async ({ page }) => {
  let socket: WebSocketRoute | undefined;
  let seq = 200;
  let failStopOnce = true;
  const stopCommands: Extract<Command, { type: 'stop_task' }>[] = [];
  const pendingStopReplies: Array<() => void> = [];

  const pendingTaskRow: TaskRow = {
    id: taskId,
    title: runningTask,
    goal_text: runningTask,
    workspace: '/workspace/layout',
    updated_at: '2026-12-14T12:00:00Z',
    owner: null,
    temporary: false,
    archived_at: null,
    unread: null,
    status: 'pending',
  };

  await openFixtureApp(page, {
    command(command, _, route, corrSeq) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [pendingTaskRow] };
      }
      if (command.type === 'subscribe_task') {
        socket = route;
        return makeSnapshot({ status: 'pending', agents: [] });
      }
      if (command.type === 'stop_task') {
        stopCommands.push(command);
        if (failStopOnce) {
          failStopOnce = false;
          return { type: 'err', correlation: corrSeq, message: 'Stop rejected temporarily' };
        }
        pendingStopReplies.push(() => {
          route.send(JSON.stringify({ seq: corrSeq, correlation: corrSeq, payload: { type: 'ok', correlation: corrSeq } }));
        });
        return false;
      }
    },
  });

  const push = (payload: ServerEvent) =>
    socket!.send(JSON.stringify({ seq: seq++, correlation: null, payload }));

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();

  const headerStop = page.locator('.ws-header').getByRole('button', { name: 'Stop Task', exact: true });
  const composerStop = page.getByRole('button', { name: 'Stop generation', exact: true });
  const composerInput = page.getByRole('textbox', { name: 'Chat message' });

  // Pending task exposes both top-bar and composer stop buttons and shows starting placeholder.
  await expect(headerStop).toBeVisible();
  await expect(composerStop).toBeVisible();
  await expect(page.locator('.thinking-placeholder')).toContainText('Starting task…');

  // Typing text keeps Stop accessible alongside Send on the right side of the composer bar; clearing hides Send.
  await composerInput.fill('Focus on tests first');
  const composerSend = page.getByRole('button', { name: 'Send', exact: true });
  await expect(composerSend).toBeEnabled();
  await expect(composerStop).toBeVisible();
  const [stopBox, sendBox] = await Promise.all([
    composerStop.boundingBox(),
    composerSend.boundingBox(),
  ]);
  expect(stopBox).not.toBeNull();
  expect(sendBox).not.toBeNull();
  const gapPx = sendBox!.x - (stopBox!.x + stopBox!.width);
  expect(gapPx).toBeGreaterThanOrEqual(4);
  expect(gapPx).toBeLessThanOrEqual(12);
  expect(Math.abs(stopBox!.y - sendBox!.y)).toBeLessThanOrEqual(2);

  await composerInput.fill('');
  await expect(composerStop).toBeVisible();
  await expect(composerSend).toHaveCount(0);

  // Pasting an image also reveals Send alongside Stop; removing it hides Send again.
  await pastePng(composerInput);
  await expect(composerSend).toBeEnabled();
  await expect(composerStop).toBeVisible();
  await page.getByRole('button', { name: 'Remove image 1' }).click();
  await expect(composerStop).toBeVisible();
  await expect(composerSend).toHaveCount(0);

  // Transition to running.
  push({ type: 'task_status_changed', task_id: taskId, status: 'running' });
  await expect(page.locator('.thinking-placeholder')).toContainText('Thinking…');

  // Failed stop request surfaces error and re-enables both stop controls.
  await composerStop.click();
  await expect(page.getByText('Stop rejected temporarily')).toBeVisible();
  await expect(composerStop).toBeEnabled();
  await expect(headerStop).toBeEnabled();
  expect(stopCommands).toHaveLength(1);

  // Second stop enters in-flight stopping state, disables both controls, updates placeholder, and blocks double-clicks.
  await composerStop.click();
  await expect.poll(() => pendingStopReplies.length).toBe(1);
  await expect(page.getByRole('button', { name: 'Stopping generation…', exact: true })).toBeDisabled();
  await expect(page.locator('.ws-header').getByRole('button', { name: 'Stopping…', exact: true })).toBeDisabled();
  await expect(page.locator('.thinking-placeholder')).toContainText('Stopping current step…');

  pendingStopReplies.shift()!();
  await expect(page.getByRole('status').filter({ hasText: 'Stop requested' })).toBeVisible();
  // Remains disabled until the server confirms the task left the active state.
  await expect(page.getByRole('button', { name: 'Stopping generation…', exact: true })).toBeDisabled();
  expect(stopCommands).toHaveLength(2);

  // Once aborted, stop controls disappear and composer reverts to Send.
  push({ type: 'task_status_changed', task_id: taskId, status: 'aborted' });
  await expect(page.locator('.thinking-placeholder')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Stopping generation…' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeDisabled();
});

test('thinking placeholder covers pre-token and post-followup gaps without duplicating generation or trailing live tool groups', async ({ page }) => {
  let socket: WebSocketRoute | undefined;
  let seq = 300;
  const assistant = makeAssistant('running');
  const worker: AgentNode = {
    ...assistant,
    id: 'worker',
    parent_id: assistant.id,
    role: 'executor',
    title: 'Test Executor',
    status: 'running',
  };

  const toolMsg: ChatMessage = {
    id: 'tool-1',
    seq: 1,
    task_id: taskId,
    timestamp: '2026-12-14T12:01:00Z',
    sender: { type: 'role', role: assistant.id },
    recipients: [],
    kind: 'tool',
    content: 'src/',
    tool: {
      kind: 'inspect',
      phase: null,
      intent: 'Inspect src',
      target: 'src',
      duration_ms: 10,
      output: 'src/',
    },
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  };

  const runningRoleActivity: Event = {
    seq: 2,
    task_id: taskId,
    agent_id: assistant.id,
    timestamp: '2026-12-14T12:01:02Z',
    kind: {
      type: 'role_activity',
      role: 'assistant',
      status: 'running',
      model: 'test-model',
      summary: 'Analyzing findings',
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: null,
    },
    executor_intent: null,
  };

  await openFixtureApp(page, {
    command(command, _, route) {
      if (command.type === 'subscribe_task') {
        socket = route;
        return makeSnapshot({
          status: 'running',
          agents: [assistant, worker],
          messages: [],
          recent_events: [],
        });
      }
    },
  });

  const push = (payload: ServerEvent) =>
    socket!.send(JSON.stringify({ seq: seq++, correlation: null, payload }));

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  const placeholder = page.locator('.thinking-placeholder');

  // Pre-token gap shows thinking placeholder.
  await expect(placeholder).toBeVisible();
  await expect(placeholder).toContainText('Thinking…');

  // Group chat does not render a single-assistant thinking placeholder.
  await page.getByRole('tab', { name: /Group/ }).click();
  await expect(placeholder).toHaveCount(0);
  await page.getByRole('tab', { name: 'Assistant' }).click();
  await expect(placeholder).toBeVisible();

  // Streaming generation replaces thinking placeholder cleanly.
  push({
    type: 'task_generation',
    task_id: taskId,
    agent_id: assistant.id,
    status: 'Generating reply',
    text: 'Partial answer',
  });
  await expect(placeholder).toHaveCount(0);
  await expect(page.locator('.generation')).toContainText('Partial answer');

  // Clearing generation while still running brings placeholder back.
  push({
    type: 'task_generation',
    task_id: taskId,
    agent_id: assistant.id,
    status: '',
    text: '',
  });
  await expect(placeholder).toBeVisible();

  // When trailing item is assistant's own tool_group with live role_activity, ToolStepGroup owns the live row (no duplicate).
  push({ type: 'task_chat', task_id: taskId, messages: [toolMsg] });
  push({ type: 'task_event', task_id: taskId, event: runningRoleActivity });
  await expect(page.locator('.tool-group-row')).toContainText('Analyzing findings');
  await expect(placeholder).toHaveCount(0);

  // When a follow-up user message lands after the tool group, thinking placeholder resumes at the bottom with live summary.
  push({
    type: 'task_chat',
    task_id: taskId,
    messages: [
      {
        id: 'user-followup-1',
        seq: 3,
        task_id: taskId,
        timestamp: '2026-12-14T12:01:10Z',
        sender: { type: 'user' },
        recipients: [assistant.id],
        kind: 'message',
        content: 'Please also check edge cases',
        tool: null,
        reply_to: null,
        quote: null,
        private: false,
        deliveries: [],
      },
    ],
  });
  await expect(placeholder).toBeVisible();
  await expect(placeholder).toContainText('Analyzing findings');

  // Disconnecting or completing hides placeholder.
  push({ type: 'task_status_changed', task_id: taskId, status: 'succeeded' });
  await expect(placeholder).toHaveCount(0);
});

test('failed chat bubble supports one-click retry, edit into composer, and discard without duplicate draft ghosts', async ({ page }) => {
  const sentMessages: Extract<Command, { type: 'send_message' }>[] = [];
  const storedMessages: ChatMessage[] = [];
  let failNextSend = true;

  await openFixtureApp(page, {
    command(command, _, __, corrSeq) {
      if (command.type === 'subscribe_task') {
        return makeSnapshot({ status: 'running', messages: storedMessages });
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: command.task_id, messages: storedMessages };
      }
      if (command.type === 'send_message') {
        sentMessages.push(command);
        if (failNextSend) {
          failNextSend = false;
          return { type: 'err', correlation: corrSeq, message: 'Connection interrupted' };
        }
        storedMessages.push({
          id: command.message_id,
          seq: storedMessages.length + 1,
          task_id: command.task_id,
          timestamp: '2026-12-14T12:02:00Z',
          sender: { type: 'user' },
          recipients: command.recipients,
          kind: 'message',
          content: command.content,
          tool: null,
          reply_to: null,
          quote: command.quote ?? null,
          images: command.images ?? [],
          private: command.private ?? false,
          deliveries: [],
        });
        return { type: 'ok', correlation: corrSeq };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();

  const chatInput = page.getByRole('textbox', { name: 'Chat message' });
  const failedRow = page.locator('.failed-row');

  // 1) Failure clears composer (no duplicate ghost) and Retry reuses the same message_id without clobbering newer composer text.
  await page.locator('#chat-message-goal').click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Quote reply' }).click();
  await pastePng(chatInput);
  await chatInput.fill('Sync fix to tests');
  await page.getByRole('button', { name: 'Send', exact: true }).click();

  await expect(failedRow).toBeVisible();
  await expect(failedRow).toContainText('Sync fix to tests');
  await expect(failedRow).toContainText('Send failed · Connection interrupted');
  await expect(chatInput).toHaveValue('');
  await expect(page.getByLabel('Images to send')).toHaveCount(0);

  // Typing a new draft while failed bubble sits in thread must be preserved when retrying the failed bubble.
  await chatInput.fill('Separate draft in composer');
  await failedRow.getByRole('button', { name: 'Retry', exact: true }).click();
  await expect(failedRow).toHaveCount(0);
  await expect(chatInput).toHaveValue('Separate draft in composer');
  expect(sentMessages).toHaveLength(2);
  expect(sentMessages[1]).toEqual(sentMessages[0]);
  expect(sentMessages[1]).toMatchObject({
    content: 'Sync fix to tests',
    images: [pngImage],
    quote: { source: { type: 'goal' } },
  });

  // 2) Edit restores failed content + image back to composer, removes failed bubble, and generates a fresh UUID once edited.
  await chatInput.fill('');
  failNextSend = true;
  await pastePng(chatInput);
  await chatInput.fill('Original failed message');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(failedRow).toBeVisible();
  await expect(chatInput).toHaveValue('');

  await failedRow.getByRole('button', { name: 'Edit', exact: true }).click();
  await expect(failedRow).toHaveCount(0);
  await expect(chatInput).toHaveValue('Original failed message');
  await expect(chatInput).toBeFocused();
  await expect(page.getByLabel('Images to send').getByRole('img')).toBeVisible();

  await chatInput.fill('Edited message');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(chatInput).toHaveValue('');
  expect(sentMessages).toHaveLength(4);
  expect(sentMessages[3].content).toBe('Edited message');
  expect(sentMessages[3].message_id).not.toBe(sentMessages[2].message_id);
  expect(sentMessages[3].images).toEqual([pngImage]);

  // 3) Discard immediately clears the failed bubble and leaves no ghost across navigation.
  failNextSend = true;
  await chatInput.fill('Discard me');
  await page.getByRole('button', { name: 'Send', exact: true }).click();
  await expect(failedRow).toContainText('Discard me');

  await failedRow.getByRole('button', { name: 'Discard', exact: true }).click();
  await expect(failedRow).toHaveCount(0);
  await expect(chatInput).toHaveValue('');

  const nav = page.getByRole('navigation', { name: 'Main navigation' });
  await nav.getByRole('button', { name: 'Todos', exact: true }).click();
  await nav.getByRole('button', { name: 'Tasks', exact: true }).click();
  await expect(failedRow).toHaveCount(0);
});
