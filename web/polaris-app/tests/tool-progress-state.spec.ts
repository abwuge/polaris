import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ChatMessage, Event, Frame, RoleStatus, ServerEvent, TaskRow } from '../src/lib/protocol/generated';
import { openFixtureApp, respond, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const assistantId = '00000000-0000-4000-8000-000000000001';
const workerId = '00000000-0000-4000-8000-000000000002';

const emptyProgress = {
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
};

function makeAssistant(status: AgentNode['status'] = 'running'): AgentNode {
  return {
    id: assistantId,
    task_id: taskId,
    parent_id: null,
    role: 'assistant',
    title: 'Assistant',
    status,
    instruction: runningTask,
    model_binding: null,
    result: '',
    verification: { criteria: [], checks: [] },
  };
}

function makeWorker(status: AgentNode['status'] = 'succeeded'): AgentNode {
  return {
    id: workerId,
    task_id: taskId,
    parent_id: assistantId,
    role: 'executor',
    title: 'Executor',
    status,
    instruction: 'Run checks',
    model_binding: null,
    result: '',
    verification: { criteria: [], checks: [] },
  };
}

function toolMsg(
  seq: number,
  tool: NonNullable<ChatMessage['tool']>,
  content = 'tool output',
): ChatMessage {
  return {
    id: `00000000-0000-4000-8000-0000000002${String(seq).padStart(2, '0')}`,
    seq,
    task_id: taskId,
    timestamp: `2026-12-14T12:20:${String(seq).padStart(2, '0')}Z`,
    sender: { type: 'role', role: assistantId },
    recipients: [],
    kind: 'tool',
    content,
    tool,
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  };
}

function roleActivityEvent(
  seq: number,
  status: RoleStatus,
  summary: string,
): Event {
  return {
    seq,
    task_id: taskId,
    agent_id: assistantId,
    timestamp: `2026-12-14T12:20:${String(seq).padStart(2, '0')}Z`,
    kind: {
      type: 'role_activity',
      role: 'assistant',
      status,
      model: 'layout-model',
      summary,
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: null,
    },
    executor_intent: null,
  };
}

function pushEvent(socket: WebSocketRoute, seq: number, payload: ServerEvent): void {
  const frame: Frame<ServerEvent> = { seq, correlation: null, payload };
  socket.send(JSON.stringify(frame));
}

test('opened tool progress never auto-closes on generation, snapshot refresh, new tools, error healing, or task stop', async ({ page }) => {
  let wsSocket: WebSocketRoute | undefined;
  let serverSeq = 500;
  let messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'inspect',
      phase: 'Investigate',
      intent: 'Inspect workspace structure',
      target: 'web/polaris-app',
      duration_ms: 14,
      output: 'src/\ntests/',
    }),
    toolMsg(2, {
      kind: 'read',
      phase: 'Investigate',
      intent: 'Read ToolStepGroup component',
      target: 'web/polaris-app/src/components/ToolStepGroup.svelte',
      duration_ms: 11,
      output: 'let rootState = ...',
    }),
    toolMsg(3, {
      kind: 'run',
      phase: 'Verify',
      intent: 'Run svelte-check',
      command: 'npm run check',
      exit_code: 1,
      duration_ms: 920,
      stdout: '> svelte-check',
      stderr: 'Type error in ToolStepGroup.svelte',
    }),
  ];

  await openFixtureApp(page, {
    connect(socket) {
      wsSocket = socket;
    },
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Stable tool progress',
          task_id: taskId,
          status: 'running',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [makeAssistant('running')],
          messages,
          recent_events: [roleActivityEvent(10, 'running', 'Retrying check')],
          progress: { ...emptyProgress, steps: messages.length },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();

  const summaryBar = page.locator('.rail-summary-bar');
  const firstChapter = page.locator('.chapter-item').nth(0);
  const secondChapter = page.locator('.chapter-item').nth(1);

  // Initially open because task is running with live summary; latest chapter is open.
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(secondChapter.locator('.step-badge', { hasText: 'Failed' })).toBeVisible();

  // User manually expands Chapter 0 and expands Step 1 detail.
  await firstChapter.locator('.chapter-title-btn').click();
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  const firstStep = firstChapter.locator(`#chat-message-${messages[0].id}`);
  await firstStep.locator('.rail-step-head').click();
  await expect(firstStep.locator('.rail-step-head')).toHaveAttribute('aria-expanded', 'true');
  await expect(firstStep.locator('.stream-out')).toContainText('src/');

  // 1. Model starts streaming generation -> liveSummary drops to null; nothing may collapse.
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_generation',
    task_id: taskId,
    agent_id: assistantId,
    status: 'Thinking',
    text: 'Preparing retry...',
    detail: '',
  });
  await expect(page.locator('.generation')).toBeVisible();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(firstStep.locator('.stream-out')).toContainText('src/');
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');

  // 2. Snapshot refresh with cloned message arrays and empty recent_events -> stays open.
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_snapshot',
    title: 'Stable tool progress',
    task_id: taskId,
    status: 'running',
    goal_text: runningTask,
    use_memory: true,
    initial_images: [],
    can_resume: false,
    decisions: [],
    models: [],
    agents: [makeAssistant('running')],
    messages: messages.map((msg) => structuredClone(msg)),
    recent_events: [],
    progress: { ...emptyProgress, steps: messages.length },
  });
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(firstStep.locator('.stream-out')).toContainText('src/');
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');

  // 3. Retry succeeds (heals error in Chapter 1) and new Chapter 2 arrives -> Chapter 0 & 1 stay open, Chapter 2 opens.
  const retryPass = toolMsg(4, {
    kind: 'run',
    phase: 'Verify',
    intent: 'Re-run svelte-check',
    command: 'npm run check',
    exit_code: 0,
    required: true,
    duration_ms: 810,
    stdout: '0 errors',
  });
  const thirdChapterStep = toolMsg(5, {
    kind: 'run',
    phase: 'Finalize',
    intent: 'Run regression tests',
    command: 'npm test',
    exit_code: 0,
    duration_ms: 1200,
    stdout: 'all passed',
  });
  messages = [...messages, retryPass, thirdChapterStep];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [retryPass, thirdChapterStep],
  });
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_event',
    task_id: taskId,
    event: roleActivityEvent(11, 'running', 'Finishing up'),
  });

  const thirdChapter = page.locator('.chapter-item').nth(2);
  await expect(thirdChapter.locator('.chapter-title', { hasText: 'Finalize' })).toBeVisible();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(secondChapter).toContainText('Passed after retry');
  await expect(thirdChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');

  // 4. Task stops / finishes -> all opened progress stays open.
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_event',
    task_id: taskId,
    event: {
      seq: 12,
      task_id: taskId,
      agent_id: assistantId,
      timestamp: '2026-12-14T12:20:20Z',
      kind: { type: 'agent_changed', node: makeAssistant('succeeded') },
      executor_intent: null,
    },
  });
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_status_changed',
    task_id: taskId,
    status: 'succeeded',
  });

  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(thirdChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(firstStep.locator('.stream-out')).toContainText('src/');

  const msgMenu = page.getByRole('menu', { name: 'Message actions' });
  // A native scroll event can arrive after opening the menu, describing the
  // same position at which the user opened it (e.g. scrolling a step into view).
  await firstStep.evaluate(async (step) => {
    const stream = step.closest('.chat-stream')!;
    const scrolled = new Promise<void>(resolve => stream.addEventListener('scroll', () => resolve(), { once: true }));
    stream.scrollTop += stream.scrollTop > 1 ? -1 : 1;
    step.dispatchEvent(new MouseEvent('contextmenu', {
      bubbles: true, cancelable: true, button: 2, clientX: 150, clientY: 200,
    }));
    await scrolled;
  });
  await expect(msgMenu).toBeVisible();
  // A real subsequent move closes it as before.
  await firstStep.evaluate((step) => {
    const stream = step.closest('.chat-stream')!;
    stream.scrollTop += stream.scrollTop > 1 ? -1 : 1;
  });
  await expect(msgMenu).toHaveCount(0);

  // Right-click quote on an expanded tool step remains functional.
  await firstStep.click({ button: 'right' });
  await expect(msgMenu).toBeVisible();
  await msgMenu.getByRole('menuitem', { name: 'Quote reply' }).click();
  await expect(page.locator('[aria-label="Pending quote"] blockquote')).toHaveText('tool output');
});

test('explicit user collapse is respected across new tool calls, errors, refreshes, and task stop', async ({ page }) => {
  let wsSocket: WebSocketRoute | undefined;
  let serverSeq = 600;
  let messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'inspect',
      phase: 'Investigate',
      intent: 'List workspace files',
      target: '.',
      duration_ms: 10,
      output: 'web/',
    }),
    toolMsg(2, {
      kind: 'run',
      phase: 'Verify',
      intent: 'Run initial check',
      command: 'npm run check',
      exit_code: 0,
      duration_ms: 300,
      stdout: 'ok',
    }),
  ];

  await openFixtureApp(page, {
    connect(socket) {
      wsSocket = socket;
    },
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Respect user collapse',
          task_id: taskId,
          status: 'running',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [makeAssistant('running')],
          messages,
          recent_events: [roleActivityEvent(10, 'running', 'Running verification')],
          progress: { ...emptyProgress, steps: messages.length },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();

  const summaryBar = page.locator('.rail-summary-bar');
  const secondChapter = page.locator('.chapter-item').nth(1);
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');

  // User explicitly closes Chapter 1.
  await secondChapter.locator('.chapter-toggle-btn').click();
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');

  // New failing tool call inside Chapter 1 + live activity must NOT reopen Chapter 1,
  // while still displaying the error badge and error mini-chip indicator.
  const failedStep = toolMsg(3, {
    kind: 'run',
    phase: 'Verify',
    intent: 'Run build check',
    command: 'npm run build',
    exit_code: 1,
    duration_ms: 410,
    stderr: 'Build failed',
  });
  messages = [...messages, failedStep];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [failedStep],
  });
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_event',
    task_id: taskId,
    event: roleActivityEvent(11, 'running', 'Inspecting failure'),
  });

  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(secondChapter.locator('.step-badge', { hasText: 'Failed' })).toBeVisible();
  await expect(secondChapter.locator('.mini-chip.is-err')).toBeVisible();

  // User explicitly closes the root group.
  await summaryBar.click();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'false');
  await expect(page.locator('.rail-reveal')).toHaveCount(0);

  // Subsequent tool call, new phase, generation cycle, snapshot refresh, and stop must keep root collapsed.
  const nextChapterStep = toolMsg(4, {
    kind: 'replace',
    phase: 'Fix',
    intent: 'Patch failing file',
    target: 'src/components/ToolStepGroup.svelte',
    lines_changed: 2,
    output: 'updated',
  });
  messages = [...messages, nextChapterStep];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [nextChapterStep],
  });
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_event',
    task_id: taskId,
    event: roleActivityEvent(12, 'running', 'Applying fix'),
  });
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_snapshot',
    title: 'Respect user collapse',
    task_id: taskId,
    status: 'running',
    goal_text: runningTask,
    use_memory: true,
    initial_images: [],
    can_resume: false,
    decisions: [],
    models: [],
    agents: [makeAssistant('running')],
    messages: messages.map((msg) => structuredClone(msg)),
    recent_events: [roleActivityEvent(13, 'running', 'Still applying fix')],
    progress: { ...emptyProgress, steps: messages.length },
  });
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_status_changed',
    task_id: taskId,
    status: 'aborted',
  });

  await expect(summaryBar).toHaveAttribute('aria-expanded', 'false');
  await expect(summaryBar).toContainText('4 steps');
  await expect(page.locator('.rail-reveal')).toHaveCount(0);

  // Re-expanding root still remembers that Chapter 1 was explicitly closed.
  await summaryBar.click();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator('.chapter-item').nth(1).locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
});

test('expansion state persists across same-conversation remounts and single-to-grouped step growth', async ({ page }) => {
  let wsSocket: WebSocketRoute | undefined;
  let serverSeq = 700;
  let messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'read',
      intent: 'Read initial file',
      target: 'web/polaris-app/src/components/ToolStepGroup.svelte',
      duration_ms: 8,
      output: 'initial file contents',
    }),
  ];

  await openFixtureApp(page, {
    connect(socket) {
      wsSocket = socket;
    },
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Remount and growth stability',
          task_id: taskId,
          status: 'succeeded',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [makeAssistant('succeeded'), makeWorker('succeeded')],
          messages,
          recent_events: [],
          progress: { ...emptyProgress, steps: messages.length },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
      if (command.type === 'list_project_todos') {
        return { type: 'project_todos', workspace: command.workspace, todos: [] };
      }
    },
  });

  await page.locator('.task-item').first().click();

  // Single completed step renders directly; user expands its detail.
  const firstStep = page.locator(`#chat-message-${messages[0].id}`);
  await firstStep.locator('.rail-step-head').click();
  await expect(firstStep.locator('.rail-step-head')).toHaveAttribute('aria-expanded', 'true');
  await expect(firstStep.locator('.stream-out')).toContainText('initial file contents');

  // Growing from 1 step -> 4 unnamed steps switches from single-rail to auto-grouped chapters,
  // but keeps root, Chapter 0, and Step 1 expanded so user's opened detail is never hidden.
  const added: ChatMessage[] = [
    toolMsg(2, {
      kind: 'inspect',
      intent: 'Inspect lib directory',
      target: 'web/polaris-app/src/lib',
      duration_ms: 7,
      output: 'tool-steps.ts',
    }),
    toolMsg(3, {
      kind: 'replace',
      intent: 'Update state logic',
      target: 'web/polaris-app/src/components/ToolStepGroup.svelte',
      lines_changed: 4,
      output: 'updated',
    }),
    toolMsg(4, {
      kind: 'run',
      intent: 'Run check',
      command: 'npm run check',
      exit_code: 0,
      duration_ms: 500,
      stdout: 'ok',
    }),
  ];
  messages = [...messages, ...added];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: added,
  });

  const summaryBar = page.locator('.rail-summary-bar');
  const firstChapter = page.locator('.chapter-item').nth(0);
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator(`#chat-message-${messages[0].id} .stream-out`)).toContainText('initial file contents');

  // Switching channel (Assistant -> Group -> Assistant) remounts ChatThread but preserves open state.
  const channelTabs = page.getByRole('tablist', { name: 'Switch channel' });
  await channelTabs.getByRole('tab', { name: /Group/ }).click();
  await expect(page.locator('[aria-label="All Members"]')).toBeVisible();
  await channelTabs.getByRole('tab', { name: 'Assistant' }).click();

  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator(`#chat-message-${messages[0].id} .stream-out`)).toContainText('initial file contents');

  // Switching top-level view (Tasks -> Todos -> Tasks) remounts TaskView but preserves open state.
  await page.getByRole('button', { name: 'Todos' }).click();
  await page.getByRole('button', { name: 'Tasks' }).click();

  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator(`#chat-message-${messages[0].id} .stream-out`)).toContainText('initial file contents');

  // Explicit user collapse also persists across channel remount.
  await summaryBar.locator('.summary-count').click();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'false');
  await channelTabs.getByRole('tab', { name: /Group/ }).click();
  await channelTabs.getByRole('tab', { name: 'Assistant' }).click();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'false');
  await expect(page.locator('.rail-reveal')).toHaveCount(0);
});

test('reconnection and archiving preserve choices, deletion and another profile discard them', async ({ page }) => {
  const task: TaskRow = {
    id: taskId, owner: null, temporary: true, archived_at: null, unread: null, title: 'Tool history',
    workspace: '/workspace/layout', status: 'succeeded', goal_text: runningTask, updated_at: '2026-12-14T12:20:00Z',
  };
  const message = toolMsg(1, { kind: 'read', intent: 'Read file', output: 'Visible details' });
  let socket: WebSocketRoute;
  let subscribed = 0;
  await page.addInitScript(() => {
    const ws = 'ws://layout-fixture.invalid/ws';
    Object.assign(window, { __POLARIS_BOOTSTRAP__: {
      id: 'other', label: 'Another profile', url: ws, ws, token: 'fixture', transport: 'websocket',
    } });
  });
  await openFixtureApp(page, {
    connect(ws) { socket = ws; },
    command(command, _, __, seq) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks: [task] };
      if (command.type === 'subscribe_task') {
        subscribed++;
        const state = respond(command, seq);
        if (state.type === 'task_snapshot') return {
          ...state, title: task.title, status: task.status, agents: [makeAssistant('succeeded')], messages: [message],
        };
      }
    },
  });
  const recent = page.locator('[data-section="recent"] .task-item');
  const step = page.locator('.rail-step-head');
  await recent.click();
  await step.click();
  await expect(step).toHaveAttribute('aria-expanded', 'true');
  socket!.close({ code: 1012 });
  await expect.poll(() => subscribed).toBe(2);
  task.archived_at = '2026-12-14T12:25:00Z';
  pushEvent(socket!, 900, { type: 'task_list', tasks: [task] });
  await expect(recent).toHaveCount(0);
  await page.getByRole('button', { name: 'New Task', exact: true }).click();
  await page.getByRole('button', { name: 'Archive', exact: true }).click();
  await page.locator('[data-section="archive"] .task-item').click();
  await expect(step).toHaveAttribute('aria-expanded', 'true');

  pushEvent(socket!, 901, { type: 'task_list', tasks: [] });
  await expect(step).toHaveCount(0);
  task.archived_at = null;
  pushEvent(socket!, 902, { type: 'task_list', tasks: [task] });
  await page.getByRole('button', { name: 'Tasks', exact: true }).click();
  await recent.click();
  await expect(step).toHaveAttribute('aria-expanded', 'false');
  await step.click();
  await expect(step).toHaveAttribute('aria-expanded', 'true');

  // The fixture serves identical task and message IDs on this second profile.
  await page.locator('.connection-chip').click();
  await page.getByTitle('Connect to Layout fixture').click();
  await expect(page.locator('.env-row.connected')).toContainText('Layout fixture');
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await recent.click();
  await expect(step).toHaveAttribute('aria-expanded', 'false');
});

test('a tab reload preserves live and manual tool choices without storing output or rewriting unchanged snapshots', async ({ page }) => {
  const task: TaskRow = {
    id: '00000000-0000-4000-8000-000000000111', owner: null, temporary: false, archived_at: null, unread: null,
    title: 'Tool progress', workspace: '/workspace/layout', status: 'running', goal_text: runningTask,
    updated_at: '2026-12-14T12:20:00Z',
  };
  const calls = [
    toolMsg(1, { kind: 'read', phase: 'Find', intent: 'Inspect source', output: 'Do not store this text' }),
    toolMsg(2, { kind: 'read', phase: 'Check', intent: 'Verify result', output: 'Verification text' }),
  ].map((m) => ({ ...m, task_id: task.id }));
  let running = true;
  let socket: WebSocketRoute;
  let snapshot: ServerEvent;
  await page.addInitScript(() => {
    const set = Storage.prototype.setItem;
    const counters = Object.assign(window, { toolWrites: 0 });
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith('polaris.tools/')) counters.toolWrites++;
      set.call(this, key, value);
    };
  });
  await openFixtureApp(page, {
    connect(ws) { socket = ws; },
    command(command, _, __, seq) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks: [task] };
      if (command.type !== 'subscribe_task') return;
      const previous = respond(command, seq);
      if (previous.type !== 'task_snapshot') return;
      const status = running ? 'running' : 'succeeded';
      snapshot = { ...previous, status, agents: [{ ...makeAssistant(status), task_id: task.id }], messages: calls,
        recent_events: running ? [{ ...roleActivityEvent(4, 'running', 'Working'), task_id: task.id }] : [] };
      return snapshot;
    },
  });
  const root = page.locator('.rail-summary-bar');
  const chapters = page.locator('.chapter-title-btn');
  const detail = page.locator('#chat-message-' + calls[0].id + ' .rail-step-head');
  await page.locator('[data-section="recent"] .task-item').first().click();
  await expect(root).toHaveAttribute('aria-expanded', 'true');
  await expect(chapters.last()).toHaveAttribute('aria-expanded', 'true');
  const writes = () => page.evaluate(() => Reflect.get(window, 'toolWrites'));
  await expect.poll(writes).toBe(1);
  // No clicks before this reload. The final snapshot is quiet.
  running = false;
  task.status = 'succeeded';
  await page.reload();
  await expect(root).toHaveAttribute('aria-expanded', 'true');
  await expect(chapters.last()).toHaveAttribute('aria-expanded', 'true');
  expect(await writes()).toBe(0);
  for (let i = 0; i < 5; i++) pushEvent(socket!, 800 + i, snapshot!);
  await chapters.first().click();
  await detail.click();
  await expect.poll(writes).toBe(2);
  const saved = await page.evaluate(() => JSON.stringify(sessionStorage));
  expect(saved).toContain(calls[0].id);
  expect(saved).not.toContain('Do not store this text');
  expect(saved).not.toContain('fixture');
  await page.reload();
  await expect(root).toHaveAttribute('aria-expanded', 'true');
  await expect(chapters.first()).toHaveAttribute('aria-expanded', 'true');
  await expect(chapters.last()).toHaveAttribute('aria-expanded', 'true');
  await expect(detail).toHaveAttribute('aria-expanded', 'true');
  expect(await writes()).toBe(0);

  await chapters.last().click();
  await page.locator('.chapter-item').last().locator('.mini-chip').first().click();
  await expect(page.locator('.chapter-peek')).toContainText('Verification text');
  await page.reload();
  await expect(root).toHaveAttribute('aria-expanded', 'true');
  await expect(chapters.last()).toHaveAttribute('aria-expanded', 'false');
  await expect(page.locator('.chapter-peek')).toContainText('Verification text');

  await root.click();
  running = true;
  await page.reload();
  await expect(root).toHaveAttribute('aria-expanded', 'false');
  await root.click();
  await expect(chapters.first()).toHaveAttribute('aria-expanded', 'false');
  await expect(chapters.last()).toHaveAttribute('aria-expanded', 'false');
  await expect(page.locator('.chapter-peek')).toHaveCount(0);

  running = false;
  await page.evaluate(() => {
    for (const key of Object.keys(sessionStorage)) {
      if (key.startsWith('polaris.tools/')) sessionStorage.setItem(key, '{bad');
    }
  });
  await page.reload();
  await expect(root).toHaveAttribute('aria-expanded', 'false');
  await page.addInitScript(() => Object.defineProperty(window, 'sessionStorage', {
    get() { throw new DOMException('Storage blocked', 'SecurityError'); },
  }));
  await page.reload();
  await root.click();
  await expect(root).toHaveAttribute('aria-expanded', 'true');
});

test('collapsing parent cascades to children by default and can be toggled in settings to preserve state', async ({ page }) => {
  let wsSocket: WebSocketRoute | undefined;
  let serverSeq = 950;
  let messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'inspect',
      phase: 'Investigate',
      intent: 'Inspect workspace',
      target: 'web/polaris-app',
      duration_ms: 10,
      output: 'investigate output',
    }),
    toolMsg(2, {
      kind: 'read',
      phase: 'Inspect',
      intent: 'Read config file',
      target: 'package.json',
      duration_ms: 8,
      output: 'peekable config output',
    }),
    toolMsg(3, {
      kind: 'run',
      phase: 'Verify',
      intent: 'Run failing check',
      command: 'npm run check',
      exit_code: 1,
      duration_ms: 210,
      stderr: 'check failed',
    }),
  ];

  await openFixtureApp(page, {
    connect(socket) {
      wsSocket = socket;
    },
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Cascade collapse behavior',
          task_id: taskId,
          status: 'succeeded',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [makeAssistant('succeeded')],
          messages,
          recent_events: [],
          progress: { ...emptyProgress, steps: messages.length },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();

  const summaryBar = page.locator('.rail-summary-bar');
  const firstChapter = page.locator('.chapter-item').nth(0);
  const secondChapter = page.locator('.chapter-item').nth(1);
  const failedChapter = page.locator('.chapter-item').nth(2);

  // Initially open because Chapter 2 has an unhealed failure.
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(failedChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');

  // Expand Chapter 0 + Step 1, open quick-peek on Chapter 1, and expand Step 3 inside Chapter 2.
  await firstChapter.locator('.chapter-title-btn').click();
  const step1 = firstChapter.locator(`#chat-message-${messages[0].id} .rail-step-head`);
  await step1.click();
  await expect(step1).toHaveAttribute('aria-expanded', 'true');

  await secondChapter.locator('.mini-chip').first().click();
  await expect(secondChapter.locator('.chapter-peek')).toContainText('peekable config output');

  const step3 = failedChapter.locator(`#chat-message-${messages[2].id} .rail-step-head`);
  await step3.click();
  await expect(step3).toHaveAttribute('aria-expanded', 'true');

  // 1. Default behavior: collapsing Chapter 0 cascades to collapse Step 1, without affecting other chapters.
  await firstChapter.locator('.chapter-title-btn').click();
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(failedChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(step3).toHaveAttribute('aria-expanded', 'true');

  // Reopening Chapter 0 shows Step 1 collapsed.
  await firstChapter.locator('.chapter-title-btn').click();
  await expect(step1).toHaveAttribute('aria-expanded', 'false');

  // Re-expand Step 1 before collapsing root.
  await step1.click();
  await expect(step1).toHaveAttribute('aria-expanded', 'true');

  // 2. Default behavior: collapsing Root cascades to collapse all chapters (including failed Chapter 2),
  //    all step details, and all quick-peeks.
  await summaryBar.click();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'false');

  // A new unhealed failing chapter arriving while Root is collapsed must also stay collapsed on reopen.
  const lateFailed = toolMsg(4, {
    kind: 'run',
    phase: 'Deploy',
    intent: 'Run deploy verification',
    command: 'npm run deploy',
    exit_code: 1,
    duration_ms: 95,
    stderr: 'deploy failed',
  });
  messages = [...messages, lateFailed];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [lateFailed],
  });

  await summaryBar.locator('.summary-count').click();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(secondChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(failedChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(page.locator('.chapter-item').nth(3).locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(page.locator('.chapter-peek')).toHaveCount(0);

  // Expanding chapters confirms inner steps were collapsed too.
  await firstChapter.locator('.chapter-title-btn').click();
  await expect(step1).toHaveAttribute('aria-expanded', 'false');
  await failedChapter.locator('.chapter-title-btn').click();
  await expect(step3).toHaveAttribute('aria-expanded', 'false');

  // 3. Disable cascade collapse in Settings -> Connection & Appearance and verify persistence across reload.
  await page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Connection & Appearance' }).click();
  const toggle = page.locator('#cascade-collapse-steps');
  await expect(toggle).toBeChecked();
  await toggle.click();
  await expect(toggle).not.toBeChecked();

  await page.reload();
  await page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Connection & Appearance' }).click();
  await expect(page.locator('#cascade-collapse-steps')).not.toBeChecked();

  // Return to task and verify legacy preserve-state behavior when option is off.
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await page.locator('.task-item').first().click();

  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await step1.click();
  await expect(step1).toHaveAttribute('aria-expanded', 'true');
  await secondChapter.locator('.mini-chip').first().click();
  await expect(secondChapter.locator('.chapter-peek')).toContainText('peekable config output');

  // Collapsing & reopening Chapter 0 preserves Step 1 expanded.
  await firstChapter.locator('.chapter-title-btn').click();
  await firstChapter.locator('.chapter-title-btn').click();
  await expect(step1).toHaveAttribute('aria-expanded', 'true');

  // Collapsing & reopening Root preserves Chapter 0, Step 1, Chapter 1 peek, and Chapter 2.
  await summaryBar.locator('.summary-count').click();
  await summaryBar.locator('.summary-count').click();
  await expect(firstChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(step1).toHaveAttribute('aria-expanded', 'true');
  await expect(secondChapter.locator('.chapter-peek')).toContainText('peekable config output');
  await expect(failedChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
});

test('collapsing flat tool rail cascades to collapse step details by default', async ({ page }) => {
  const messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'read',
      intent: 'Read first file',
      target: 'src/a.ts',
      duration_ms: 5,
      output: 'file a',
    }),
    toolMsg(2, {
      kind: 'read',
      intent: 'Read second file',
      target: 'src/b.ts',
      duration_ms: 6,
      output: 'file b',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Flat rail cascade',
          task_id: taskId,
          status: 'succeeded',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [makeAssistant('succeeded')],
          messages,
          recent_events: [],
          progress: { ...emptyProgress, steps: messages.length },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();
  const summaryBar = page.locator('.rail-summary-bar');
  const firstStep = page.locator(`#chat-message-${messages[0].id} .rail-step-head`);

  await summaryBar.click();
  await firstStep.click();
  await expect(firstStep).toHaveAttribute('aria-expanded', 'true');

  // Collapse and reopen flat root -> step detail is collapsed.
  await summaryBar.click();
  await summaryBar.click();
  await expect(firstStep).toHaveAttribute('aria-expanded', 'false');
});

test('newly completed run commands stay expanded briefly before auto-collapsing and pause on hover', async ({ page }) => {
  await page.clock.install();
  let wsSocket: WebSocketRoute | undefined;
  let serverSeq = 1100;
  const historicalRun = toolMsg(1, {
    kind: 'run',
    intent: 'Historical check',
    command: 'echo old',
    exit_code: 0,
    duration_ms: 40,
    stdout: 'old output',
  });
  let messages: ChatMessage[] = [historicalRun];

  await openFixtureApp(page, {
    connect(socket) {
      wsSocket = socket;
    },
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Delayed run auto-collapse',
          task_id: taskId,
          status: 'running',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [makeAssistant('running')],
          messages,
          recent_events: [roleActivityEvent(10, 'running', 'Running checks')],
          progress: { ...emptyProgress, steps: messages.length },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();

  // Historical run from initial snapshot starts collapsed.
  const historicalHead = page.locator(`#chat-message-${historicalRun.id} .rail-step-head`);
  await expect(historicalHead).toHaveAttribute('aria-expanded', 'false');

  // A live non-run step stays collapsed on arrival.
  const liveRead = toolMsg(2, {
    kind: 'read',
    intent: 'Read test file',
    target: 'src/app.ts',
    duration_ms: 6,
    output: 'export const ok = true;',
  });
  messages = [...messages, liveRead];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [liveRead],
  });
  await expect(page.locator(`#chat-message-${liveRead.id} .rail-step-head`)).toHaveAttribute('aria-expanded', 'false');

  // A newly finished run command stays expanded for a few seconds, even if the task finishes right away,
  // and scrolls long output to the bottom so the trailing summary remains visible.
  const longOutput = Array.from({ length: 60 }, (_, idx) => `line ${idx + 1}`).join('\n');
  const liveRun = toolMsg(3, {
    kind: 'run',
    intent: 'Run test suite',
    command: 'npm test',
    exit_code: 0,
    required: true,
    duration_ms: 320,
    stdout: longOutput,
  });
  messages = [...messages, liveRun];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [liveRun],
  });
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_status_changed',
    task_id: taskId,
    status: 'succeeded',
  });

  const liveRunRow = page.locator(`#chat-message-${liveRun.id}`);
  const liveRunHead = liveRunRow.locator('.rail-step-head');
  const liveRunOut = liveRunRow.locator('.stream-out');
  await expect(liveRunHead).toHaveAttribute('aria-expanded', 'true');
  await expect(liveRunOut).toContainText('line 60');

  const scrollMetrics = await liveRunOut.evaluate((el) => ({
    scrollTop: el.scrollTop,
    scrollHeight: el.scrollHeight,
    clientHeight: el.clientHeight,
  }));
  expect(scrollMetrics.scrollHeight).toBeGreaterThan(scrollMetrics.clientHeight);
  expect(scrollMetrics.scrollTop).toBeGreaterThan(0);

  // Still open midway through the grace period, then auto-collapses after the delay.
  await page.clock.runFor(2500);
  await expect(liveRunHead).toHaveAttribute('aria-expanded', 'true');
  await page.clock.runFor(1600);
  await expect(liveRunHead).toHaveAttribute('aria-expanded', 'false');

  // Hovering pauses auto-collapse; leaving resumes after a short grace period.
  const hoveredRun = toolMsg(4, {
    kind: 'run',
    intent: 'Run build check',
    command: 'npm run build',
    exit_code: 0,
    duration_ms: 410,
    stdout: 'build ok',
  });
  messages = [...messages, hoveredRun];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [hoveredRun],
  });

  const hoveredRow = page.locator(`#chat-message-${hoveredRun.id}`);
  const hoveredHead = hoveredRow.locator('.rail-step-head');
  await expect(hoveredHead).toHaveAttribute('aria-expanded', 'true');
  await hoveredRow.locator('.rail-step-shell').hover();
  await page.clock.runFor(6000);
  await expect(hoveredHead).toHaveAttribute('aria-expanded', 'true');

  await page.mouse.move(0, 0);
  await page.clock.runFor(1000);
  await expect(hoveredHead).toHaveAttribute('aria-expanded', 'true');
  await page.clock.runFor(1000);
  await expect(hoveredHead).toHaveAttribute('aria-expanded', 'false');

  // Clicking an auto-expanded run collapses it immediately; clicking again keeps it open permanently.
  const manualRun = toolMsg(5, {
    kind: 'run',
    intent: 'Run lint',
    command: 'npm run lint',
    exit_code: 0,
    duration_ms: 120,
    stdout: 'lint ok',
  });
  messages = [...messages, manualRun];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [manualRun],
  });

  const manualHead = page.locator(`#chat-message-${manualRun.id} .rail-step-head`);
  await expect(manualHead).toHaveAttribute('aria-expanded', 'true');
  await manualHead.click();
  await expect(manualHead).toHaveAttribute('aria-expanded', 'false');

  await manualHead.click();
  await expect(manualHead).toHaveAttribute('aria-expanded', 'true');
  await page.clock.runFor(8000);
  await expect(manualHead).toHaveAttribute('aria-expanded', 'true');
});

test('a standalone newly finished run command auto-expands transiently without polluting sessionStorage', async ({ page }) => {
  await page.clock.install();
  let wsSocket: WebSocketRoute | undefined;
  let serverSeq = 1200;
  let messages: ChatMessage[] = [];

  await openFixtureApp(page, {
    connect(socket) {
      wsSocket = socket;
    },
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Single run delayed collapse',
          task_id: taskId,
          status: 'running',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [makeAssistant('running')],
          messages,
          recent_events: [],
          progress: { ...emptyProgress, steps: messages.length },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();

  const soleRun = toolMsg(1, {
    kind: 'run',
    intent: 'Check git status',
    command: 'git status -sb',
    exit_code: 0,
    duration_ms: 35,
    stdout: '## main',
  });
  messages = [soleRun];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [soleRun],
  });

  const head = page.locator(`#chat-message-${soleRun.id} .rail-step-head`);
  await expect(head).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator(`#chat-message-${soleRun.id} .stream-out`)).toContainText('## main');

  const storedKeys = await page.evaluate(() =>
    Object.keys(sessionStorage).filter((key) => key.startsWith('polaris.tools/')),
  );
  expect(storedKeys).toEqual([]);

  await page.clock.runFor(4100);
  await expect(head).toHaveAttribute('aria-expanded', 'false');
});
