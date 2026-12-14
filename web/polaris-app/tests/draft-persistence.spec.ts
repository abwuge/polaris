import { expect, test, type Locator, type Page, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ChatMessage, Command, ImageAttachment, ProjectTodo, ServerEvent, TaskRow } from '../src/lib/protocol/generated';
import { openFixtureApp, respond } from './app-fixture';

const pngImage: ImageAttachment = {
  mime: 'png',
  data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC',
};

async function pastePng(input: Locator) {
  await input.evaluate((element, data) => {
    const clipboard = new DataTransfer();
    const bytes = Uint8Array.from(atob(data), (char) => char.charCodeAt(0));
    clipboard.items.add(new File([bytes], 'clipboard.png', { type: 'image/png' }));
    element.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard, bubbles: true, cancelable: true }));
  }, pngImage.data);
}

function pushEvent(socket: WebSocketRoute, seq: number, payload: ServerEvent) {
  socket.send(JSON.stringify({ seq, correlation: null, payload }));
}

async function bootstrapProfile(page: Page) {
  await page.addInitScript(() => {
    const ws = 'ws://layout-fixture.invalid/ws';
    Object.assign(window, { __POLARIS_BOOTSTRAP__: {
      id: 'other-profile', label: 'Another server', url: ws, ws, token: 'other-token', transport: 'websocket',
    } });
  });
}

async function chooseWorkspace(page: Page, path: string) {
  const picker = page.getByRole('button', { name: 'Change workspace directory', exact: true });
  await picker.click();
  await page.getByRole('button', { name: 'Enter path', exact: true }).click();
  await page.getByRole('textbox', { name: 'Workspace directory', exact: true }).fill(path);
  await page.getByRole('button', { name: 'Select', exact: true }).click();
  await expect(picker).toHaveAttribute('title', path);
}

function team(task_id: string): AgentNode[] {
  const root: AgentNode = {
    id: 'assistant', task_id, parent_id: null, role: 'assistant', model_binding: null,
    title: 'Test Assistant', instruction: '', verification: null, status: 'waiting', result: '',
  };
  return [
    root,
    { ...root, id: 'worker', parent_id: root.id, role: 'executor', title: 'Test Executor', status: 'running' },
    { ...root, id: 'qa-1', parent_id: root.id, role: 'quality_gate', title: 'Independent QA', status: 'running' },
  ];
}

function makeTask(id: string, title: string, updatedAt: string): TaskRow {
  return {
    id, title, goal_text: title, workspace: '/workspace/layout', updated_at: updatedAt,
    owner: null, temporary: false, archived_at: null, unread: null, status: 'running',
  };
}

test('todo drafts persist across navigation and same-server reconnect, without crossing workspaces or profiles', async ({ page }) => {
  const todosByWorkspace = new Map<string, ProjectTodo[]>([
    ['/workspace/layout', [
      {
        id: '00000000-0000-4000-8000-000000000101',
        workspace: '/workspace/layout',
        title: 'Existing workspace A todo',
        description: 'Original A description',
        closed: false,
        source: null,
      },
    ]],
    ['/workspace/other', []],
  ]);
  const seen: Command[] = [];
  let socket: WebSocketRoute | undefined;
  let layoutLoads = 0;

  await bootstrapProfile(page);

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command) {
      seen.push(command);
      if (command.type === 'list_project_todos') {
        if (command.workspace === '/workspace/layout') layoutLoads++;
        return { type: 'project_todos', todos: todosByWorkspace.get(command.workspace) ?? [] };
      }
      if (command.type === 'create_project_todo') {
        const list = todosByWorkspace.get(command.todo.workspace) ?? [];
        list.push(command.todo);
        todosByWorkspace.set(command.todo.workspace, list);
        return { type: 'project_todo_saved', todo: command.todo };
      }
    },
  });

  const nav = page.getByRole('navigation', { name: 'Main navigation' });
  const todosBtn = nav.getByRole('button', { name: 'Todos', exact: true });
  const titleInput = page.getByRole('textbox', { name: 'Title' });
  const descInput = page.getByRole('textbox', { name: 'Description' });

  await todosBtn.click();
  await titleInput.fill('Draft todo before viewing task');
  await page.getByRole('button', { name: 'Add description', exact: true }).click();
  await descInput.fill('Detailed todo notes');

  await page.locator('[data-section="recent"] .task-item').first().click();
  await expect(page.getByRole('textbox', { name: 'Chat message' })).toBeVisible();
  await page.getByRole('button', { name: 'Memory', exact: true }).click();
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await todosBtn.click();

  await expect(titleInput).toHaveValue('Draft todo before viewing task');
  await expect(descInput).toBeVisible();
  await expect(descInput).toHaveValue('Detailed todo notes');

  const card = page.locator('.todo-card.hover-host').first();
  await card.hover();
  await card.getByRole('button', { name: 'Edit', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toBeVisible();
  await titleInput.fill('Edited workspace A todo');
  await descInput.fill('Edited workspace A description');

  await page.locator('[data-section="recent"] .task-item').first().click();
  await todosBtn.click();
  await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toBeVisible();
  await expect(titleInput).toHaveValue('Edited workspace A todo');
  await expect(descInput).toHaveValue('Edited workspace A description');

  await chooseWorkspace(page, '/workspace/other');

  await expect(page.getByRole('button', { name: 'Add todo', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Cancel', exact: true })).toHaveCount(0);
  await expect(titleInput).toHaveValue('');
  await expect(descInput).toHaveCount(0);

  await titleInput.fill('Created in workspace B');
  await page.getByRole('button', { name: 'Add todo', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Created in workspace B' })).toBeVisible();
  expect(seen.some((cmd) => cmd.type === 'update_project_todo')).toBe(false);
  expect(seen.some((cmd) => cmd.type === 'create_project_todo' && cmd.todo.workspace === '/workspace/other' && cmd.todo.title === 'Created in workspace B')).toBe(true);

  await titleInput.fill('Unsaved workspace B draft');

  await chooseWorkspace(page, '/workspace/layout');
  await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toBeVisible();
  await expect(titleInput).toHaveValue('Edited workspace A todo');
  await expect(descInput).toHaveValue('Edited workspace A description');

  const loadsBeforeReconnect = layoutLoads;
  socket!.close({ code: 1012 });
  await expect.poll(() => layoutLoads, { timeout: 10000 }).toBeGreaterThan(loadsBeforeReconnect);
  await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toBeVisible();
  await expect(titleInput).toHaveValue('Edited workspace A todo');
  await expect(descInput).toHaveValue('Edited workspace A description');

  await page.locator('.connection-chip').click();
  await page.getByTitle('Connect to Layout fixture').click();
  await expect(page.locator('.env-row.connected')).toContainText('Layout fixture');
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Add todo', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Cancel', exact: true })).toHaveCount(0);
  await expect(titleInput).toHaveValue('');
  await expect(descInput).toHaveCount(0);
});

test('chat drafts survive navigation, archiving and reconnects, and clear on deletion or profile change', async ({ page }) => {
  const taskA = makeTask('draft-task-a', 'Task Alpha', '2026-12-14T12:00:00Z');
  const taskB = makeTask('draft-task-b', 'Task Beta', '2026-12-14T11:55:00Z');
  const tasks: TaskRow[] = [taskA, taskB];
  const agentsA = team(taskA.id);
  const messagesA: ChatMessage[] = [
    {
      id: 'subchannel-handoff-1',
      task_id: taskA.id,
      seq: 1,
      timestamp: '2026-12-14T12:00:01Z',
      sender: { type: 'role', role: 'assistant' },
      recipients: ['worker'],
      kind: 'handoff',
      content: 'Handoff to executor',
      private: false,
      reply_to: null,
      quote: null,
      images: [],
      deliveries: [],
    },
  ];

  let socket: WebSocketRoute | undefined;
  let taskASubscribes = 0;

  await bootstrapProfile(page);

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command, _, __, seq) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks: tasks };
      if (command.type === 'list_project_todos') return { type: 'project_todos', todos: [] };
      if (command.type === 'subscribe_task') {
        const snapshot = respond(command, seq);
        if (snapshot.type === 'task_snapshot') {
          if (command.task_id === taskA.id) {
            taskASubscribes++;
            return { ...snapshot, title: taskA.title, goal_text: taskA.goal_text, agents: agentsA, messages: messagesA };
          }
          return { ...snapshot, title: taskB.title, goal_text: taskB.goal_text, agents: [], messages: [] };
        }
      }
    },
  });

  const chatInput = page.getByRole('textbox', { name: 'Chat message' });
  const channelTabs = page.getByRole('tablist', { name: 'Switch channel' });
  const draftQuote = page.locator('[aria-label="Pending quote"]');
  const imagePreview = page.getByLabel('Images to send');

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Alpha' }).click();
  await page.locator('#chat-message-goal').click({ button: 'right' });
  await page.getByRole('menu', { name: 'Message actions' }).getByRole('menuitem', { name: 'Quote reply' }).click();
  await expect(draftQuote.locator('blockquote')).toHaveText('Task Alpha');
  await chatInput.fill('Assistant channel draft');
  await pastePng(chatInput);
  await expect(imagePreview.getByRole('img')).toHaveCount(1);

  await channelTabs.getByRole('tab', { name: /Group/ }).click();
  await expect(chatInput).toHaveValue('');
  await expect(draftQuote).toHaveCount(0);
  await expect(imagePreview).toHaveCount(0);
  await page.getByRole('button', { name: 'Mention member' }).click();
  await page.getByRole('listbox', { name: 'Mention a member' }).getByRole('option', { name: /@Test Executor/ }).click();
  await expect(page.getByLabel('Selected recipients')).toContainText('@Test Executor');
  await chatInput.fill('All-members group draft');
  await pastePng(chatInput);
  await expect(imagePreview.getByRole('img')).toHaveCount(1);

  await page.getByRole('button', { name: 'Members', exact: true }).click();
  const subchannelBtn = page.locator('.subchannel-btn').first();
  await expect(subchannelBtn).toBeVisible();
  await subchannelBtn.click();
  await expect(chatInput).toHaveValue('');
  await expect(page.getByLabel('Selected recipients')).toHaveCount(0);
  await expect(imagePreview).toHaveCount(0);
  await page.getByRole('button', { name: 'Mention member' }).click();
  await page.getByRole('listbox', { name: 'Mention a member' }).getByRole('option', { name: /@All members/ }).click();
  await expect(page.getByLabel('Selected recipients')).toContainText('@All');
  await chatInput.fill('Subchannel-specific draft');

  await page.getByRole('button', { name: /^Test Executor/ }).click();
  await expect(chatInput).toHaveValue('');
  await chatInput.fill('Worker DM draft');

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Beta' }).click();
  await expect(chatInput).toHaveValue('');
  await chatInput.fill('Task Beta draft');

  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Alpha' }).click();

  // Verify every Task Alpha channel draft survived navigation
  await expect(chatInput).toHaveValue('Assistant channel draft');
  await expect(draftQuote.locator('blockquote')).toHaveText('Task Alpha');
  await expect(imagePreview.getByRole('img')).toHaveCount(1);

  await channelTabs.getByRole('tab', { name: /Group/ }).click();
  await expect(chatInput).toHaveValue('All-members group draft');
  await expect(page.getByLabel('Selected recipients')).toContainText('@Test Executor');
  await expect(imagePreview.getByRole('img')).toHaveCount(1);

  await page.getByRole('button', { name: 'Members', exact: true }).click();
  await page.locator('.subchannel-btn').first().click();
  await expect(chatInput).toHaveValue('Subchannel-specific draft');
  await expect(page.getByLabel('Selected recipients')).toContainText('@All');

  await page.getByRole('button', { name: /^Test Executor/ }).click();
  await expect(chatInput).toHaveValue('Worker DM draft');

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Beta' }).click();
  await expect(chatInput).toHaveValue('Task Beta draft');

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Alpha' }).click();
  await expect(chatInput).toHaveValue('Assistant channel draft');

  taskA.archived_at = '2026-12-14T12:10:00Z';
  pushEvent(socket!, 910, { type: 'task_list', tasks: tasks });
  await expect(page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Alpha' })).toHaveCount(0);
  await page.getByRole('button', { name: 'New Task', exact: true }).click();
  await page.getByRole('button', { name: 'Archive', exact: true }).click();
  await page.locator('[data-section="archive"] .task-item').filter({ hasText: 'Task Alpha' }).click();
  await expect(chatInput).toHaveValue('Assistant channel draft');
  await expect(draftQuote.locator('blockquote')).toHaveText('Task Alpha');
  await expect(imagePreview.getByRole('img')).toHaveCount(1);

  taskA.archived_at = null;
  pushEvent(socket!, 911, { type: 'task_list', tasks: tasks });
  await page.getByRole('button', { name: 'Tasks', exact: true }).click();
  await expect(chatInput).toHaveValue('Assistant channel draft');

  const subscribesBeforeReconnect = taskASubscribes;
  socket!.close({ code: 1012 });
  await expect.poll(() => taskASubscribes, { timeout: 10000 }).toBeGreaterThan(subscribesBeforeReconnect);
  await expect(chatInput).toHaveValue('Assistant channel draft');
  await expect(draftQuote.locator('blockquote')).toHaveText('Task Alpha');
  await expect(imagePreview.getByRole('img')).toHaveCount(1);

  await page.locator('.connection-chip').click();
  await page.getByTitle('Connect to Layout fixture').click();
  await expect(page.locator('.env-row.connected')).toContainText('Layout fixture');
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Alpha' }).click();
  await expect(chatInput).toHaveValue('');
  await expect(draftQuote).toHaveCount(0);
  await expect(imagePreview).toHaveCount(0);

  // A complete list with a missing task confirms deletion, even if the ID returns.
  await chatInput.fill('Draft on a deleted conversation');
  pushEvent(socket!, 912, { type: 'task_list', tasks: [taskB] });
  await expect(chatInput).toHaveCount(0);
  pushEvent(socket!, 913, { type: 'task_list', tasks });
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Task Alpha' }).click();
  await expect(chatInput).toHaveValue('');
});

test('late responses never clear another draft or newer typing on the same draft, and failed retries preserve request UUIDs', async ({ page }) => {
  const taskA = makeTask('race-task-a', 'Race Task', '2026-12-14T12:00:00Z');
  const agents = team(taskA.id);
  const messages: ChatMessage[] = [];
  const todosByWorkspace = new Map<string, ProjectTodo[]>([
    ['/workspace/layout', []],
    ['/workspace/other', []],
  ]);

  const chatRequests: Extract<Command, { type: 'send_message' }>[] = [];
  const pendingChatReplies: Array<() => void> = [];
  let failFirstRetryChat = true;

  const todoCreates: Extract<Command, { type: 'create_project_todo' }>[] = [];
  const pendingTodoReplies: Array<() => void> = [];
  let failFirstRetryTodo = true;

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks: [taskA] };
      if (command.type === 'subscribe_task') {
        const snapshot = respond(command, seq);
        if (snapshot.type === 'task_snapshot') {
          return { ...snapshot, title: taskA.title, goal_text: taskA.goal_text, agents, messages };
        }
      }
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'send_message') {
        chatRequests.push(command);
        if (command.content === 'Retry chat' && failFirstRetryChat) {
          failFirstRetryChat = false;
          return { type: 'err', correlation: seq, message: 'Temporary chat failure' };
        }
        if (['Chat A before switch', 'Chat A first send', 'Same text, new recipients'].includes(command.content)) {
          pendingChatReplies.push(() => {
            messages.push({
              id: command.message_id,
              task_id: command.task_id,
              seq: messages.length + 1,
              timestamp: '2026-12-14T12:01:00Z',
              sender: { type: 'user' },
              recipients: command.recipients,
              kind: 'message',
              content: command.content,
              private: command.private ?? false,
              reply_to: null,
              quote: command.quote ?? null,
              images: command.images ?? [],
              deliveries: [],
            });
            socket.send(JSON.stringify({ seq, correlation: seq, payload: { type: 'ok', correlation: seq } }));
          });
          return false;
        }
        return { type: 'ok', correlation: seq };
      }
      if (command.type === 'list_project_todos') {
        return { type: 'project_todos', todos: todosByWorkspace.get(command.workspace) ?? [] };
      }
      if (command.type === 'create_project_todo') {
        todoCreates.push(command);
        if (command.todo.title === 'Retry todo' && failFirstRetryTodo) {
          failFirstRetryTodo = false;
          return { type: 'err', correlation: seq, message: 'Temporary todo failure' };
        }
        if (command.todo.title === 'Todo A before switch' || command.todo.title === 'Todo A first send') {
          pendingTodoReplies.push(() => {
            const list = todosByWorkspace.get(command.todo.workspace) ?? [];
            list.push(command.todo);
            todosByWorkspace.set(command.todo.workspace, list);
            socket.send(JSON.stringify({ seq, correlation: seq, payload: { type: 'project_todo_saved', todo: command.todo } }));
          });
          return false;
        }
        const list = todosByWorkspace.get(command.todo.workspace) ?? [];
        list.push(command.todo);
        todosByWorkspace.set(command.todo.workspace, list);
        return { type: 'project_todo_saved', todo: command.todo };
      }
    },
  });

  const nav = page.getByRole('navigation', { name: 'Main navigation' });
  const chatInput = page.getByRole('textbox', { name: 'Chat message' });
  const sendBtn = page.getByRole('button', { name: 'Send', exact: true });
  const channelTabs = page.getByRole('tablist', { name: 'Switch channel' });

  // Chat late response: switching to B does not let A's late response clear B.
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'Race Task' }).click();
  await chatInput.fill('Chat A before switch');
  await sendBtn.click();
  await expect.poll(() => pendingChatReplies.length).toBe(1);

  await channelTabs.getByRole('tab', { name: /Group/ }).click();
  await chatInput.fill('Group B unsent draft');
  pendingChatReplies.shift()!();
  await expect(chatInput).toHaveValue('Group B unsent draft');

  // Changing only the recipients also protects a pending draft.
  await chatInput.fill('Same text, new recipients');
  await sendBtn.click();
  await expect.poll(() => pendingChatReplies.length).toBe(1);
  await page.getByRole('button', { name: 'Mention member' }).click();
  await page.getByRole('option', { name: /@Test Executor/ }).click();
  pendingChatReplies.shift()!();
  await expect(sendBtn).toBeEnabled();
  await expect(chatInput).toHaveValue('Same text, new recipients');
  await expect(page.getByLabel('Selected recipients')).toContainText('@Test Executor');
  expect(chatRequests.at(-1)?.recipients).toEqual(['assistant']);

  await channelTabs.getByRole('tab', { name: 'Assistant' }).click();
  await expect(chatInput).toHaveValue('');

  // Chat late response: newer typing on A while A is in flight is not cleared.
  await chatInput.fill('Chat A first send');
  await sendBtn.click();
  await expect.poll(() => pendingChatReplies.length).toBe(1);
  await chatInput.fill('Chat A newer typing');
  pendingChatReplies.shift()!();
  await expect(page.getByText('Chat A first send', { exact: true })).toBeVisible();
  await expect(chatInput).toHaveValue('Chat A newer typing');

  // Chat failed retry preserves original message UUID across navigation.
  await page.locator('#chat-message-goal').click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Quote reply' }).click();
  await pastePng(chatInput);
  await expect(page.getByLabel('Images to send').getByRole('img')).toBeVisible();
  await chatInput.fill('Retry chat');
  await sendBtn.click();
  await expect(page.getByText(/Send failed.*Temporary chat failure/)).toBeVisible();
  await nav.getByRole('button', { name: 'Todos', exact: true }).click();
  await nav.getByRole('button', { name: 'Tasks', exact: true }).click();
  await expect(chatInput).toHaveValue('Retry chat');
  await expect(page.getByText(/Send failed.*Temporary chat failure/)).toBeVisible();
  await sendBtn.click();
  await expect(chatInput).toHaveValue('');
  const retries = chatRequests.filter((c) => c.content === 'Retry chat');
  expect(retries).toHaveLength(2);
  expect(retries[0]).toMatchObject({ images: [pngImage], quote: { source: { type: 'goal' } } });
  expect(retries[1]).toEqual(retries[0]);

  // Todo late response: switching to workspace B does not clear B's draft.
  await nav.getByRole('button', { name: 'Todos', exact: true }).click();
  const titleInput = page.getByRole('textbox', { name: 'Title' });
  const addTodoBtn = page.getByRole('button', { name: 'Add todo', exact: true });

  await titleInput.fill('Todo A before switch');
  await addTodoBtn.click();
  await expect.poll(() => pendingTodoReplies.length).toBe(1);

  await chooseWorkspace(page, '/workspace/other');
  await titleInput.fill('Workspace B unsent todo');

  pendingTodoReplies.shift()!();
  await expect(titleInput).toHaveValue('Workspace B unsent todo');

  await chooseWorkspace(page, '/workspace/layout');
  await expect(page.getByRole('heading', { name: 'Todo A before switch' })).toBeVisible();
  await expect(titleInput).toHaveValue('');

  // Todo late response: newer typing on A while A is in flight is not cleared.
  await titleInput.fill('Todo A first send');
  await addTodoBtn.click();
  await expect.poll(() => pendingTodoReplies.length).toBe(1);
  // Remount before the create response, after another snapshot of the old list.
  await nav.getByRole('button', { name: 'Tasks', exact: true }).click();
  await nav.getByRole('button', { name: 'Todos', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Todo A before switch' })).toBeVisible();
  await titleInput.fill('Todo A newer typing');
  pendingTodoReplies.shift()!();
  await expect(nav.locator('.todo-badge')).toHaveText('2');
  await expect(page.getByRole('heading', { name: 'Todo A first send' })).toBeVisible();
  await expect(titleInput).toHaveValue('Todo A newer typing');

  // Todo failed retry preserves original todo UUID across navigation.
  await titleInput.fill('Retry todo');
  await addTodoBtn.click();
  await expect(page.getByRole('alert')).toContainText('Temporary todo failure');
  await nav.getByRole('button', { name: 'Tasks', exact: true }).click();
  await nav.getByRole('button', { name: 'Todos', exact: true }).click();
  await expect(titleInput).toHaveValue('Retry todo');
  await expect(page.getByRole('alert')).toContainText('Temporary todo failure');
  await addTodoBtn.click();
  await expect(page.getByRole('heading', { name: 'Retry todo' })).toBeVisible();
  await expect(titleInput).toHaveValue('');
  const retryTodoIds = todoCreates.filter((c) => c.todo.title === 'Retry todo').map((c) => c.todo.id);
  expect(retryTodoIds).toHaveLength(2);
  expect(retryTodoIds[1]).toBe(retryTodoIds[0]);
});

test('reopened workspaces ignore late lists and preserve edits made while closing a todo', async ({ page }) => {
  const todo: ProjectTodo = {
    id: 'todo-a', workspace: '/workspace/layout', title: 'Current title',
    description: '', closed: false, source: null,
  };
  const updates: Extract<Command, { type: 'update_project_todo' }>[] = [];
  let delay = false;
  let releaseOld: (() => void) | undefined;
  let finishClose: (() => void) | undefined;
  await openFixtureApp(page, { command(command, _, socket, seq) {
    if (command.type === 'list_project_todos') {
      if (command.workspace !== todo.workspace) return { type: 'project_todos', todos: [] };
      if (!delay) return { type: 'project_todos', todos: [todo] };
      delay = false;
      releaseOld = () => {
        socket.send(JSON.stringify({ seq, correlation: seq, payload: { type: 'project_todos', todos: [] } }));
        // Await the next frame on the same socket to verify the old list was processed.
        pushEvent(socket, 990, { type: 'task_list', tasks: [makeTask('frame', 'List processed', '2026-12-14T12:00:00Z')] });
      };
      return false;
    }
    if (command.type === 'update_project_todo') {
      updates.push(command);
      if (updates.length > 1) return { type: 'project_todo_saved', todo };
      finishClose = () => {
        todo.closed = true;
        socket.send(JSON.stringify({ seq, correlation: seq, payload: { type: 'project_todo_saved', todo } }));
      };
      return false;
    }
  } });

  const nav = page.getByRole('button', { name: 'Todos', exact: true });
  await expect(nav.locator('.todo-badge')).toHaveText('1');
  delay = true;
  await nav.click();
  await expect.poll(() => Boolean(releaseOld)).toBe(true);
  await chooseWorkspace(page, '/workspace/other');
  await expect(nav.locator('.todo-badge')).toHaveCount(0);
  await chooseWorkspace(page, todo.workspace);
  const card = page.locator('.todo-card').filter({ hasText: todo.title });
  await expect(card).toBeVisible();
  releaseOld!();
  await expect(page.locator('.task-item').filter({ hasText: 'List processed' }).first()).toBeVisible();
  await expect(nav.locator('.todo-badge')).toHaveText('1');
  await card.hover();
  await card.getByRole('button', { name: 'Edit', exact: true }).click();
  await card.getByRole('button', { name: 'Close todo' }).click();
  await expect.poll(() => Boolean(finishClose)).toBe(true);
  const title = page.getByRole('textbox', { name: 'Title' });
  await title.fill('Edited while closing');
  finishClose!();
  await expect(nav.locator('.todo-badge')).toHaveCount(0);
  await expect(title).toHaveValue('Edited while closing');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => updates[1]).toMatchObject({ id: todo.id, closed: true, title: 'Edited while closing' });
});
