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

test('long markdown descriptions smart-collapse and support card and batch expand/collapse across tabs', async ({ page }) => {
  const longChecklist = [
    '- Step 1: Audit session hydration path',
    '- Step 2: Verify reconnect replay ordering',
    '- Step 3: Validate workspace draft isolation',
    '- Step 4: Check mobile viewport scroll bounds',
    '- Step 5: Confirm zero console warnings',
    '- Step 6: Run end-to-end verification suite',
  ].join('\n');
  const codeBlockDesc = [
    'Reproduce with the snippet below:',
    '',
    '```ts',
    'export function check() {',
    '  return true;',
    '}',
    '```',
  ].join('\n');

  const todos: ProjectTodo[] = [
    {
      id: '00000000-0000-4000-8000-000000000101', workspace: '/workspace/layout',
      title: 'Short note item', description: 'Concise single-line note.', closed: false,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000102', workspace: '/workspace/layout',
      title: 'Long checklist item', description: longChecklist, closed: false,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000103', workspace: '/workspace/layout',
      title: 'Code block item', description: codeBlockDesc, closed: false,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000104', workspace: '/workspace/layout',
      title: 'Closed alpha', description: 'Completed alpha details', closed: true,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000105', workspace: '/workspace/layout',
      title: 'Closed beta', description: 'Completed beta details', closed: true,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000106', workspace: '/workspace/layout',
      title: 'Closed bare', description: '', closed: true,
      source: null,
    },
  ];

  await openFixtureApp(page, { command(command) {
    if (command.type === 'list_project_todos') return { type: 'project_todos', todos };
  } });

  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();

  const shortCard = page.locator('.todo-card').filter({ hasText: 'Short note item' });
  const longCard = page.locator('.todo-card').filter({ hasText: 'Long checklist item' });
  const codeCard = page.locator('.todo-card').filter({ hasText: 'Code block item' });

  await expect(shortCard.locator('.todo-desc.collapsed')).toHaveCount(0);
  await expect(shortCard.locator('.desc-collapse-btn')).toHaveCount(0);

  await expect(longCard.locator('.todo-desc.collapsed')).toHaveCount(1);
  await expect(codeCard.locator('.todo-desc.collapsed')).toHaveCount(1);
  const longToggle = longCard.getByRole('button', { name: 'Show more', exact: true });
  await expect(longToggle).toHaveAttribute('aria-expanded', 'false');

  await longToggle.click();
  await expect(longCard.locator('.todo-desc.collapsed')).toHaveCount(0);
  const longCollapse = longCard.getByRole('button', { name: 'Show less', exact: true });
  await expect(longCollapse).toHaveAttribute('aria-expanded', 'true');
  await longCollapse.click();
  await expect(longCard.locator('.todo-desc.collapsed')).toHaveCount(1);

  const expandAllBtn = page.getByRole('button', { name: 'Expand all', exact: true });
  await expandAllBtn.click();
  await expect(longCard.locator('.todo-desc.collapsed')).toHaveCount(0);
  await expect(codeCard.locator('.todo-desc.collapsed')).toHaveCount(0);
  const collapseAllBtn = page.getByRole('button', { name: 'Collapse all', exact: true });
  await collapseAllBtn.click();
  await expect(longCard.locator('.todo-desc.collapsed')).toHaveCount(1);
  await expect(codeCard.locator('.todo-desc.collapsed')).toHaveCount(1);

  // Completed tab supports expanding multiple rows simultaneously and batch expand/collapse.
  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Completed/ }).click();
  const closedAlpha = page.locator('.closed-row').filter({ hasText: 'Closed alpha' });
  const closedBeta = page.locator('.closed-row').filter({ hasText: 'Closed beta' });

  await closedAlpha.locator('.closed-toggle').click();
  await closedBeta.locator('.closed-toggle').click();
  await expect(closedAlpha.locator('.closed-detail')).toContainText('Completed alpha details');
  await expect(closedBeta.locator('.closed-detail')).toContainText('Completed beta details');

  await page.getByRole('button', { name: 'Collapse all', exact: true }).click();
  await expect(closedAlpha.locator('.closed-detail')).toHaveCount(0);
  await expect(closedBeta.locator('.closed-detail')).toHaveCount(0);

  await page.getByRole('button', { name: 'Expand all', exact: true }).click();
  await expect(closedAlpha.locator('.closed-detail')).toBeVisible();
  await expect(closedBeta.locator('.closed-detail')).toBeVisible();
});

test('persistent toolbar filters by query and attributes, preserves query across tabs, sorts, and resets empty state', async ({ page }) => {
  const todos: ProjectTodo[] = [
    {
      id: '00000000-0000-4000-8000-000000000201', workspace: '/workspace/layout',
      title: 'Zebra deploy', description: '', closed: false,
      source: { task_id: 'layout-task-0', message_id: null },
    },
    {
      id: '00000000-0000-4000-8000-000000000202', workspace: '/workspace/layout',
      title: 'Alpha auth', description: 'Verify OAuth nonce handling', closed: false,
      source: { task_id: 'layout-task-0', message_id: null },
    },
    {
      id: '00000000-0000-4000-8000-000000000203', workspace: '/workspace/layout',
      title: 'Beta metrics', description: 'Track request latency', closed: false,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000204', workspace: '/workspace/layout',
      title: 'Alpha archive', description: 'Old OAuth notes', closed: true,
      source: null,
    },
    {
      id: '00000000-0000-4000-8000-000000000205', workspace: '/workspace/layout',
      title: 'Gamma archive', description: '', closed: true,
      source: null,
    },
  ];

  await openFixtureApp(page, { command(command) {
    if (command.type === 'list_project_todos') return { type: 'project_todos', todos };
  } });

  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();

  // Toolbar is visible even with <= 5 open todos.
  const searchInput = page.getByRole('textbox', { name: 'Filter todos', exact: true });
  await expect(searchInput).toBeVisible();

  const chips = page.getByRole('group', { name: 'Filter by attribute' });
  await expect(chips.getByRole('button', { name: /^All/ })).toContainText('3');
  await expect(chips.getByRole('button', { name: /^Linked/ })).toContainText('2');
  await expect(chips.getByRole('button', { name: /^Described/ })).toContainText('2');

  await chips.getByRole('button', { name: /^Linked/ }).click();
  await expect(page.locator('.todo-card h2')).toHaveText(['Zebra deploy', 'Alpha auth']);

  await chips.getByRole('button', { name: /^Described/ }).click();
  await expect(page.locator('.todo-card h2')).toHaveText(['Alpha auth', 'Beta metrics']);

  await chips.getByRole('button', { name: /^All/ }).click();
  await expect(page.locator('.todo-card h2')).toHaveText(['Zebra deploy', 'Alpha auth', 'Beta metrics']);

  const sortSelect = page.getByRole('combobox', { name: 'Sort todos', exact: true });
  await sortSelect.selectOption('title_asc');
  await expect(page.locator('.todo-card h2')).toHaveText(['Alpha auth', 'Beta metrics', 'Zebra deploy']);

  await sortSelect.selectOption('described_first');
  await expect(page.locator('.todo-card h2')).toHaveText(['Alpha auth', 'Beta metrics', 'Zebra deploy']);

  await sortSelect.selectOption('default');
  await expect(page.locator('.todo-card h2')).toHaveText(['Zebra deploy', 'Alpha auth', 'Beta metrics']);

  // Query persists across Open/Completed tab switches and clears via the X button.
  await searchInput.fill('Alpha');
  await expect(page.locator('.todo-card h2')).toHaveText(['Alpha auth']);
  await expect(page.getByRole('button', { name: 'Clear search', exact: true })).toBeVisible();

  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Completed/ }).click();
  await expect(searchInput).toHaveValue('Alpha');
  await expect(page.locator('.closed-title')).toHaveText(['Alpha archive']);

  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Open/ }).click();
  await expect(searchInput).toHaveValue('Alpha');

  await page.getByRole('button', { name: 'Clear search', exact: true }).click();
  await expect(searchInput).toHaveValue('');
  await expect(searchInput).toBeFocused();
  await expect(page.locator('.todo-card')).toHaveCount(3);

  // Empty matched state provides a one-click Clear filters reset button.
  await searchInput.fill('nonexistent-match');
  await expect(page.getByText('No matching todos.')).toBeVisible();
  await page.getByRole('button', { name: 'Clear filters', exact: true }).click();
  await expect(searchInput).toHaveValue('');
  await expect(page.locator('.todo-card')).toHaveCount(3);
});

test('editing highlights active card, previews markdown drafts, and supports IME-safe keyboard shortcuts', async ({ page }) => {
  const seen: Command[] = [];
  const todos: ProjectTodo[] = Array.from({ length: 8 }, (_, index) => ({
    id: `00000000-0000-4000-8000-00000000030${index}`,
    workspace: '/workspace/layout',
    title: `Backlog item ${index + 1}`,
    description: index === 7 ? 'Verify **bold** and `inline_code`' : 'Short details',
    closed: false,
    source: null,
  }));

  await openFixtureApp(page, { command(command) {
    seen.push(command);
    if (command.type === 'list_project_todos') return { type: 'project_todos', todos };
    if (command.type === 'update_project_todo') {
      const target = todos.find((item) => item.id === command.id);
      if (target) {
        target.title = command.title;
        target.description = command.description;
        target.closed = command.closed;
      }
      return { type: 'project_todo_saved', todo: target ?? todos[0] };
    }
  } });

  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();

  const lastCard = page.locator('.todo-card').filter({ hasText: 'Backlog item 8' });
  await lastCard.scrollIntoViewIfNeeded();
  await lastCard.hover();
  await lastCard.getByRole('button', { name: 'Edit', exact: true }).click();

  const titleInput = page.getByRole('textbox', { name: 'Title', exact: true });
  const descInput = page.getByRole('textbox', { name: 'Description', exact: true });
  await expect(titleInput).toBeFocused();
  await expect(lastCard).toHaveClass(/\bis-editing\b/);
  await expect(lastCard.locator('.editing-badge')).toHaveText('Editing');
  await expect(page.getByRole('heading', { name: 'Backlog item 8', exact: true })).toBeVisible();

  // Markdown Edit / Preview toggle
  const modeTabs = page.getByRole('tablist', { name: 'Description editor mode' });
  await modeTabs.getByRole('tab', { name: 'Preview', exact: true }).click();
  await expect(page.locator('.desc-preview strong')).toHaveText('bold');
  await expect(page.locator('.desc-preview code')).toHaveText('inline_code');

  await modeTabs.getByRole('tab', { name: 'Edit', exact: true }).click();
  await descInput.fill('');
  await modeTabs.getByRole('tab', { name: 'Preview', exact: true }).click();
  await expect(page.locator('.desc-preview')).toContainText('Nothing to preview.');

  await modeTabs.getByRole('tab', { name: 'Edit', exact: true }).click();
  await descInput.fill('Saved via shortcut');

  // IME composing Cmd/Ctrl+Enter must NOT submit.
  await descInput.evaluate((el) => {
    el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, isComposing: true, bubbles: true, cancelable: true }));
  });
  expect(seen.some((c) => c.type === 'update_project_todo')).toBe(false);

  // Real Ctrl+Enter submits update and exits edit mode.
  await descInput.press('Control+Enter');
  await expect.poll(() => seen.some((c) => c.type === 'update_project_todo' && c.description === 'Saved via shortcut')).toBe(true);
  await expect(lastCard).not.toHaveClass(/\bis-editing\b/);
  await expect(lastCard.locator('.editing-badge')).toHaveCount(0);

  // Escape cancels editing (but ignores IME composing Escape).
  const firstCard = page.locator('.todo-card').first();
  await firstCard.hover();
  await firstCard.getByRole('button', { name: 'Edit', exact: true }).click();
  await expect(firstCard).toHaveClass(/\bis-editing\b/);

  await page.evaluate(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
  });
  await expect(firstCard).toHaveClass(/\bis-editing\b/);

  await page.keyboard.press('Escape');
  await expect(firstCard).not.toHaveClass(/\bis-editing\b/);
  await expect(page.getByRole('button', { name: 'Add todo', exact: true })).toBeVisible();

  // Global shortcuts when non-input is focused: '/' focuses search, Escape clears search, 'n' focuses title.
  await page.locator('.todo-header h1').click();
  const searchInput = page.getByRole('textbox', { name: 'Filter todos', exact: true });
  await page.keyboard.press('/');
  await expect(searchInput).toBeFocused();

  await searchInput.fill('Backlog item 2');
  await expect(page.locator('.todo-card')).toHaveCount(1);
  await page.keyboard.press('Escape');
  await expect(searchInput).toHaveValue('');
  await expect(page.locator('.todo-card')).toHaveCount(8);

  await page.locator('.todo-header h1').click();
  await page.keyboard.press('n');
  await expect(titleInput).toBeFocused();
});

test('copy todo, copy checklist markdown, inline status-toggle undo, and responsive layouts work cleanly', async ({ page }) => {
  await page.addInitScript(() => {
    const copied: string[] = [];
    Object.assign(window, { __copiedTexts: copied });
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          copied.push(text);
        },
      },
    });
  });

  const seen: Command[] = [];
  const todosByWorkspace: Record<string, ProjectTodo[]> = {
    '/workspace/layout': [
      {
        id: '00000000-0000-4000-8000-000000000401', workspace: '/workspace/layout',
        title: 'Ship search filters', description: 'Line one\nLine two', closed: false,
        source: null,
      },
      {
        id: '00000000-0000-4000-8000-000000000402', workspace: '/workspace/layout',
        title: 'Clean docs', description: '', closed: false,
        source: null,
      },
      {
        id: '00000000-0000-4000-8000-000000000403', workspace: '/workspace/layout',
        title: 'Finished migration', description: 'Migrated schema', closed: true,
        source: null,
      },
    ],
    '/workspace/other': [],
  };

  await openFixtureApp(page, { command(command) {
    seen.push(command);
    if (command.type === 'list_project_todos') {
      return { type: 'project_todos', todos: todosByWorkspace[command.workspace] ?? [] };
    }
    if (command.type === 'update_project_todo') {
      const list = Object.values(todosByWorkspace).flat();
      const target = list.find((item) => item.id === command.id);
      if (target) {
        target.title = command.title;
        target.description = command.description;
        target.closed = command.closed;
      }
      return { type: 'project_todo_saved', todo: target ?? todosByWorkspace['/workspace/layout'][0] };
    }
  } });

  await page.getByRole('navigation', { name: 'Main navigation' }).getByRole('button', { name: 'Todos', exact: true }).click();

  // Single-item copy button inside open card .hover-actions has empty text.
  const firstCard = page.locator('.todo-card.hover-host').first();
  const copyBtn = firstCard.locator('.hover-actions').getByRole('button', { name: 'Copy todo', exact: true });
  await expect(copyBtn).toHaveText('');
  await firstCard.hover();
  await copyBtn.click();
  await expect(firstCard.locator('.hover-actions').getByRole('button', { name: 'Copied', exact: true })).toHaveText('');

  // Toolbar Copy list exports GFM task checklist.
  const copyListBtn = page.getByRole('button', { name: 'Copy list', exact: true });
  await copyListBtn.click();
  await expect(page.getByRole('button', { name: 'Checklist copied', exact: true })).toContainText('Copied');

  // Completed row copy button works even when todo.source is null.
  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Completed/ }).click();
  const closedRow = page.locator('.closed-row.hover-host').first();
  const closedCopyBtn = closedRow.locator('.hover-actions').getByRole('button', { name: 'Copy todo', exact: true });
  await expect(closedCopyBtn).toHaveText('');
  await closedRow.hover();
  await closedCopyBtn.click();
  await page.getByRole('button', { name: 'Copy list', exact: true }).click();

  const copiedTexts = await page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts);
  expect(copiedTexts[0]).toBe('Ship search filters\n\nLine one\nLine two');
  expect(copiedTexts[1]).toBe('- [ ] Ship search filters\n  Line one\n  Line two\n- [ ] Clean docs');
  expect(copiedTexts[2]).toBe('Finished migration\n\nMigrated schema');
  expect(copiedTexts[3]).toBe('- [x] Finished migration\n  Migrated schema');

  // Reopen -> inline undo restores closed state.
  await closedRow.getByRole('button', { name: 'Reopen', exact: true }).click();
  const undoBar = page.locator('[data-todo-undo]');
  await expect(undoBar).toBeVisible();
  await expect(undoBar).toContainText('Finished migration');
  await expect(undoBar).not.toHaveAttribute('role', 'status');
  await undoBar.getByRole('button', { name: 'Undo', exact: true }).click();
  await expect(undoBar).toHaveCount(0);
  await expect(page.locator('.closed-title')).toHaveText(['Finished migration']);

  // Close open todo -> inline undo restores open state, then test dismiss and workspace switch cleanup.
  await page.getByRole('tablist', { name: 'Todo status' }).getByRole('tab', { name: /Open/ }).click();
  await page.locator('.todo-card').filter({ hasText: 'Clean docs' }).getByRole('button', { name: 'Close todo', exact: true }).click();
  await expect(undoBar).toContainText('Clean docs');
  await undoBar.getByRole('button', { name: 'Undo', exact: true }).click();
  await expect(undoBar).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Clean docs', exact: true })).toBeVisible();

  await page.locator('.todo-card').filter({ hasText: 'Clean docs' }).getByRole('button', { name: 'Close todo', exact: true }).click();
  await expect(undoBar).toBeVisible();
  await undoBar.getByRole('button', { name: 'Dismiss', exact: true }).click();
  await expect(undoBar).toHaveCount(0);

  // Narrow mobile viewport (390px) and desktop (1280px) have zero horizontal overflow.
  await page.locator('.todo-card').filter({ hasText: 'Ship search filters' }).getByRole('button', { name: 'Close todo', exact: true }).click();
  await expect(undoBar).toBeVisible();
  for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    const overflow = await page.evaluate(() => {
      const studio = document.querySelector('.todo-studio') as HTMLElement | null;
      const toolbar = document.querySelector('.todo-toolbar') as HTMLElement | null;
      return {
        studioOverflow: studio ? studio.scrollWidth - studio.clientWidth : 0,
        toolbarOverflow: toolbar ? toolbar.scrollWidth - toolbar.clientWidth : 0,
      };
    });
    expect(overflow.studioOverflow).toBeLessThanOrEqual(1);
    expect(overflow.toolbarOverflow).toBeLessThanOrEqual(1);
  }

  // Switching workspace clears any active undo banner.
  await page.getByRole('button', { name: 'Change workspace directory', exact: true }).click();
  await page.getByRole('button', { name: 'Enter path', exact: true }).click();
  await page.getByRole('textbox', { name: 'Workspace directory', exact: true }).fill('/workspace/other');
  await page.getByRole('button', { name: 'Select', exact: true }).click();
  await expect(undoBar).toHaveCount(0);
});
