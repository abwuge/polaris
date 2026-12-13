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
  const nav = page.getByRole('navigation', { name: '主导航' });
  const todoNavBtn = nav.getByRole('button', { name: '待办', exact: true });
  await expect(nav.getByRole('button', { name: '任务', exact: true })).toHaveClass(/\bexpanded\b/);
  await expect(todoNavBtn).toHaveClass(/\bcompact\b/);
  await expect(todoNavBtn.locator('.todo-badge')).toHaveText('1');
  await todoNavBtn.click();
  await expect(todoNavBtn).toHaveClass(/\bexpanded\b/);
  await expect(nav.getByRole('button', { name: '任务', exact: true })).toHaveClass(/\bcompact\b/);

  // Completed todos are hidden from the default Open tab
  await expect(page.getByRole('heading', { name: 'Finished backlog item' })).toHaveCount(0);
  await page.getByRole('tablist', { name: '待办状态' }).getByRole('tab', { name: /已完成/ }).click();
  await expect(page.getByRole('heading', { name: 'Finished backlog item' })).toBeVisible();
  await page.getByRole('tablist', { name: '待办状态' }).getByRole('tab', { name: /待处理/ }).click();

  await page.getByRole('textbox', { name: '标题' }).fill('Manual follow-up');
  await page.getByRole('button', { name: '登记待办' }).click();
  await expect(page.getByRole('heading', { name: 'Manual follow-up' })).toBeVisible();
  await expect(todoNavBtn.locator('.todo-badge')).toHaveText('2');
  expect(seen.some(command => command.type === 'start_task' || command.type === 'start_project_todo')).toBe(false);
  await page.getByRole('button', { name: '查看来源消息' }).click();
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

  await page.getByRole('navigation', { name: '主导航' }).getByRole('button', { name: '待办', exact: true }).click();
  await expect(page.locator('.workspace-path')).toHaveCount(0);
  await expect(page.getByRole('button', { name: '更换工作目录', exact: true })).toBeVisible();

  const titleInput = page.getByRole('textbox', { name: '标题' });
  await expect(titleInput).toHaveAttribute('placeholder', '添加待办…');
  const descToggle = page.getByRole('button', { name: '补充说明', exact: true });
  await expect(descToggle).toHaveText('');
  await expect(descToggle).toHaveAttribute('aria-pressed', 'false');
  await expect(page.getByRole('button', { name: '登记待办', exact: true })).toHaveText('添加');

  await descToggle.click();
  await expect(page.getByRole('textbox', { name: '说明' })).toBeVisible();
  await expect(page.getByRole('button', { name: '收起说明', exact: true })).toHaveAttribute('aria-pressed', 'true');
  await page.getByRole('button', { name: '收起说明', exact: true }).click();
  await expect(page.getByRole('textbox', { name: '说明' })).toHaveCount(0);

  const card = page.locator('.todo-card.hover-host').first();
  await expect(card.getByRole('button', { name: '关闭待办', exact: true })).toHaveCount(1);
  await expect(card.locator('.start-btn')).toHaveText('执行');
  await expect(card.locator('.start-btn')).toHaveAttribute('title', '转为执行任务');

  const hoverActions = card.locator('.hover-actions');
  const editBtn = hoverActions.getByRole('button', { name: '编辑', exact: true });
  await expect(editBtn).toHaveText('');
  await expect(hoverActions.getByRole('button', { name: '查看来源会话', exact: true })).toHaveText('');
  await expect(hoverActions).toHaveCSS('opacity', '0');

  await card.hover();
  await expect(hoverActions).toHaveCSS('opacity', '1');
  await editBtn.click();
  await expect(titleInput).toHaveAttribute('placeholder', '修改待办标题…');
  await expect(page.getByRole('button', { name: '保存修改', exact: true })).toHaveText('保存');
  await titleInput.fill('Refined todo title');
  await page.getByRole('button', { name: '保存修改', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Refined todo title' })).toBeVisible();

  await page.getByRole('tablist', { name: '待办状态' }).getByRole('tab', { name: /已完成/ }).click();
  const closedRow = page.locator('.closed-row.hover-host').first();
  await expect(closedRow.getByRole('button', { name: '重新打开', exact: true })).toHaveCount(1);
  await expect(closedRow.locator('.hover-actions').getByRole('button', { name: '查看来源会话', exact: true })).toHaveText('');
  await closedRow.getByRole('button', { name: '重新打开', exact: true }).click();
  await expect.poll(() => seen.some((c) => c.type === 'update_project_todo' && c.id === todos[1].id && c.closed === false)).toBe(true);
});
