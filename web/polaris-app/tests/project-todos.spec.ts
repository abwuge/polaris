import { expect, test } from '@playwright/test';
import type { ChatMessage, Command, ProjectTodo } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

test('project backlog registers without starting a task and opens the source message', async ({ page }) => {
  const seen: Command[] = [];
  const source: ChatMessage = {
    id: '00000000-0000-4000-8000-000000000001', task_id: 'layout-task-0', seq: 1,
    timestamp: '2026-12-03T01:00:00Z', sender: { type: 'user' }, recipients: [],
    kind: 'message', content: 'Original follow-up request', private: false,
    reply_to: null, quote: null, images: [], deliveries: [],
  };
  const todos: ProjectTodo[] = [
    {
      id: '00000000-0000-4000-8000-000000000002', workspace: '/workspace/layout',
      title: 'Assistant follow-up', description: 'Check next time', closed: false,
      source: { task_id: source.task_id, message_id: source.id },
    },
    {
      id: '00000000-0000-4000-8000-000000000003', workspace: '/workspace/layout',
      title: 'Finished backlog item', description: 'Already done', closed: true,
      source: null,
    },
  ];
  await openFixtureApp(page, { command(command) {
    seen.push(command);
    if (command.type === 'list_project_todos') return { type: 'project_todos', todos };
    if (command.type === 'create_project_todo') {
      todos.push(command.todo);
      return { type: 'project_todo_saved', todo: command.todo };
    }
    if (command.type === 'subscribe_task') return {
      type: 'task_snapshot', task_id: source.task_id, title: null, can_resume: false,
      recent_events: [], models: [], agents: [], messages: [source], use_memory: true,
      decisions: [], status: 'succeeded', goal_text: 'Original conversation', initial_images: [],
      progress: { steps: 1, tokens_used: 0, wall_clock_secs: 1, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
    };
  } });
  const nav = page.getByRole('navigation', { name: 'Main navigation' });
  const todoNavBtn = nav.getByRole('button', { name: 'Todos', exact: true });
  await expect(nav.getByRole('button', { name: 'Tasks', exact: true })).toHaveClass(/\bexpanded\b/);
  await expect(todoNavBtn).toHaveClass(/\bcompact\b/);
  await expect(todoNavBtn.locator('.todo-badge')).toHaveText('1');
  await todoNavBtn.click();
  await expect(todoNavBtn).toHaveClass(/\bexpanded\b/);
  await expect(nav.getByRole('button', { name: 'Tasks', exact: true })).toHaveClass(/\bcompact\b/);

  // Completed todos are hidden from the default Open tab
  await expect(page.getByRole('heading', { name: 'Finished backlog item' })).toHaveCount(0);
  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Completed/ }).click();
  await expect(page.getByRole('heading', { name: 'Finished backlog item' })).toBeVisible();
  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Open/ }).click();

  await page.getByRole('textbox', { name: 'Title' }).fill('Manual follow-up');
  await page.getByRole('button', { name: 'Add todo' }).click();
  await expect(page.getByRole('heading', { name: 'Manual follow-up' })).toBeVisible();
  await expect(todoNavBtn.locator('.todo-badge')).toHaveText('2');
  expect(seen.some(command => command.type === 'start_task' || command.type === 'start_project_todo')).toBe(false);
  await page.getByRole('button', { name: 'View source message' }).click();
  await expect(page.getByText(source.content)).toBeVisible();
  await expect(page.locator(`#chat-message-${source.id}`)).toBeFocused();
});

test('project todos strip duplicate chrome, reveal icon actions on hover, and edit inline', async ({ page }) => {
  const seen: Command[] = [];
  const todos: ProjectTodo[] = [
    {
      id: '00000000-0000-4000-8000-000000000011', workspace: '/workspace/layout',
      title: 'Refine compact todo card', description: 'Original description', closed: false,
      source: { task_id: 'layout-task-0', message_id: null },
    },
    {
      id: '00000000-0000-4000-8000-000000000012', workspace: '/workspace/layout',
      title: 'Done item with source', description: 'Completed details', closed: true,
      source: { task_id: 'layout-task-0', message_id: null },
    },
  ];
  await openFixtureApp(page, { command(command) {
    seen.push(command);
    if (command.type === 'list_project_todos') return { type: 'project_todos', todos };
    if (command.type === 'update_project_todo') {
      const target = todos.find((t) => t.id === command.id);
      if (target) {
        target.title = command.title;
        target.description = command.description;
        target.closed = command.closed;
      }
      return { type: 'project_todo_saved', todo: target ?? todos[0] };
    }
  } });

  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();
  await expect(page.locator('.workspace-path')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Change workspace directory', exact: true })).toBeVisible();

  const titleInput = page.getByRole('textbox', { name: 'Title' });
  await expect(titleInput).toHaveAttribute('placeholder', 'Add a todo…');
  const descToggle = page.getByRole('button', { name: 'Add description', exact: true });
  await expect(descToggle).toHaveText('');
  await expect(descToggle).toHaveAttribute('aria-pressed', 'false');
  await expect(page.getByRole('button', { name: 'Add todo', exact: true })).toHaveText('Add');

  await descToggle.click();
  await expect(page.getByRole('textbox', { name: 'Description' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Hide description', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await page.getByRole('button', { name: 'Hide description', exact: true }).click();
  await expect(page.getByRole('textbox', { name: 'Description' })).toHaveCount(0);

  const card = page.locator('.todo-card.hover-host').first();
  await expect(card.getByRole('button', { name: 'Close todo', exact: true })).toHaveCount(1);
  await expect(card.locator('.start-btn')).toHaveText('Run');
  await expect(card.locator('.start-btn')).toHaveAttribute('title', 'Fill task input');

  const hoverActions = card.locator('.hover-actions');
  const editBtn = hoverActions.getByRole('button', { name: 'Edit', exact: true });
  await expect(editBtn).toHaveText('');
  await expect(hoverActions.getByRole('button', { name: 'View source conversation', exact: true })).toHaveText('');
  await expect(hoverActions).toHaveCSS('opacity', '0');

  await card.hover();
  await expect(hoverActions).toHaveCSS('opacity', '1');
  await editBtn.click();
  await expect(titleInput).toHaveAttribute('placeholder', 'Edit todo title…');
  await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toHaveText('Save');
  await titleInput.fill('Refined todo title');
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Refined todo title' })).toBeVisible();

  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Completed/ }).click();
  const closedRow = page.locator('.closed-row.hover-host').first();
  await expect(closedRow.getByRole('button', { name: 'Reopen', exact: true })).toHaveCount(1);
  await expect(closedRow.locator('.hover-actions').getByRole('button', { name: 'View source conversation', exact: true })).toHaveText('');
  await closedRow.getByRole('button', { name: 'Reopen', exact: true }).click();
  await expect.poll(() => seen.some((c) => c.type === 'update_project_todo' && c.id === todos[1].id && c.closed === false)).toBe(true);
});

test('clicking Run on a todo fills and focuses the task composer without starting a task', async ({ page }) => {
  const seen: Command[] = [];
  const todos: ProjectTodo[] = [
    {
      id: '00000000-0000-4000-8000-000000000021', workspace: '/workspace/layout',
      title: 'Fix OAuth callback', description: 'Verify state nonce and redirect path', closed: false,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000022', workspace: '/workspace/layout',
      title: 'Clean up stale flags', description: '', closed: false,
      source: null,
    },
  ];
  await openFixtureApp(page, { command(command) {
    seen.push(command);
    if (command.type === 'list_project_todos') return { type: 'project_todos', todos };
    if (command.type === 'subscribe_task') return {
      type: 'task_snapshot', task_id: command.task_id, title: 'Existing task', can_resume: false,
      recent_events: [], models: [], agents: [], messages: [], use_memory: true,
      decisions: [], status: 'succeeded', goal_text: 'Existing task', initial_images: [],
      progress: { steps: 1, tokens_used: 0, wall_clock_secs: 1, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
    };
    if (command.type === 'start_task') return { type: 'task_started', task_id: 'started-from-composer' };
  } });

  // Open an existing task first to ensure Run switches back to the new-task composer.
  await page.locator('.sidebar .task-item').first().click();
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toHaveCount(0);

  const nav = page.getByRole('navigation', { name: 'Main navigation' });
  await nav.getByRole('button', { name: 'Todos', exact: true }).click();
  await page.locator('.todo-card').filter({ hasText: 'Fix OAuth callback' }).locator('.start-btn').click();

  const goalInput = page.getByRole('textbox', { name: 'Task goal' });
  const expected = 'Fix OAuth callback\n\nVerify state nonce and redirect path';
  await expect(goalInput).toBeVisible();
  await expect(goalInput).toHaveValue(expected);
  await expect(goalInput).toBeFocused();
  expect(await goalInput.evaluate((el: HTMLTextAreaElement) => [el.selectionStart, el.selectionEnd])).toEqual([expected.length, expected.length]);
  expect(seen.some((c) => c.type === 'start_task' || c.type === 'start_project_todo')).toBe(false);

  // Title-only todo writes just the title with no trailing blank lines.
  await nav.getByRole('button', { name: 'Todos', exact: true }).click();
  await page.locator('.todo-card').filter({ hasText: 'Clean up stale flags' }).locator('.start-btn').click();
  await expect(goalInput).toHaveValue('Clean up stale flags');
  await expect(goalInput).toBeFocused();
  expect(seen.some((c) => c.type === 'start_task' || c.type === 'start_project_todo')).toBe(false);

  // User can refine the filled text and explicitly submit as a normal task.
  await goalInput.fill('Clean up stale flags after release');
  await page.getByRole('button', { name: 'Start Task' }).click();
  await expect.poll(() => seen.find((c) => c.type === 'start_task')).toMatchObject({
    type: 'start_task',
    goal: 'Clean up stale flags after release',
    workspace: '/workspace/layout',
  });
  expect(seen.some((c) => c.type === 'start_project_todo')).toBe(false);
});
