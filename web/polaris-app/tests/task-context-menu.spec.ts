import { expect, test } from '@playwright/test';
import { openFixtureApp, respond } from './app-fixture';
import type { Command, TaskRow } from '../src/lib/protocol/generated';

const ID_DONE = '550e8400-e29b-41d4-a716-446655440201';
const ID_FAILED = '550e8400-e29b-41d4-a716-446655440202';
const ID_RUNNING = '550e8400-e29b-41d4-a716-446655440203';

function sampleTasks(): TaskRow[] {
  return [
    {
      id: ID_RUNNING,
      owner: null,
      temporary: false,
      autonomous: false,
      autonomous_background: false,
      archived_at: null,
      unread: null,
      title: 'Running task',
      goal_text: 'Running task',
      status: 'running',
      workspace: '/workspace/polaris',
      updated_at: '2026-12-18T12:05:00Z',
    },
    {
      id: ID_FAILED,
      owner: null,
      temporary: false,
      autonomous: false,
      autonomous_background: false,
      archived_at: null,
      unread: { revision: '550e8400-e29b-41d4-a716-446655440299', message_id: null },
      title: 'Failed unread task',
      goal_text: 'Failed unread task',
      status: 'failed',
      workspace: '/workspace/polaris',
      updated_at: '2026-12-18T12:03:00Z',
    },
    {
      id: ID_DONE,
      owner: null,
      temporary: false,
      autonomous: false,
      autonomous_background: false,
      archived_at: null,
      unread: null,
      title: 'Completed task',
      goal_text: 'Completed task',
      status: 'succeeded',
      workspace: '/workspace/polaris',
      updated_at: '2026-12-18T12:00:00Z',
    },
  ];
}

test('task context menu has consistent width, uniform line icons, clear dividers, and bottom danger zone', async ({ page }) => {
  const tasks = sampleTasks();
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
    },
  });

  const doneRow = page.locator('[data-section="recent"] .task-item', { hasText: 'Completed task' });
  await doneRow.click({ button: 'right' });

  const menu = page.getByRole('menu', { name: 'Conversation actions' });
  await expect(menu).toBeVisible();

  const box = await menu.boundingBox();
  expect(box).not.toBeNull();
  expect(Math.round(box!.width)).toBe(224);

  // Separators divide organize, share/copy, and bottom danger group.
  const separators = menu.getByRole('separator');
  await expect(separators).toHaveCount(2);

  // Danger action is strictly the last item and contains no emoji characters.
  const items = menu.getByRole('menuitem');
  const labels = await items.allInnerTexts();
  expect(labels.at(-1)?.trim()).toBe('Remove Conversation');
  for (const label of labels) {
    expect(label).not.toMatch(/\p{Extended_Pictographic}/u);
  }

  // Every menu item renders a monochrome SVG icon of uniform 14x14 dimensions.
  const iconSizes = await items.evaluateAll((buttons) =>
    buttons.map((button) => {
      const svg = button.querySelector('svg');
      if (!svg) return null;
      const rect = svg.getBoundingClientRect();
      return { w: Math.round(rect.width), h: Math.round(rect.height) };
    }),
  );
  expect(iconSizes.length).toBeGreaterThanOrEqual(5);
  for (const size of iconSizes) {
    expect(size).toEqual({ w: 14, h: 14 });
  }

  // Keyboard navigation cycles cleanly with ArrowDown / ArrowUp / End / Home.
  await expect(items.first()).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(items.nth(1)).toBeFocused();
  await page.keyboard.press('End');
  await expect(items.last()).toBeFocused();
  await page.keyboard.press('Home');
  await expect(items.first()).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(menu).toBeHidden();
});

test('task context menu supports rename, pin/unpin, retry, mark as read, and workspace actions', async ({ page }) => {
  const tasks = sampleTasks();
  const sent: Command[] = [];
  let refresh: (() => void) | undefined;

  await openFixtureApp(page, {
    command(command, _, socket, seq) {
      sent.push(command);
      if (command.type === 'list_tasks') {
        refresh = () => socket.send(JSON.stringify({ seq: 901, correlation: null, payload: { type: 'tasks_changed' } }));
        return { type: 'task_list', tasks };
      }
      if (command.type === 'subscribe_task') {
        const snapshot = respond(command, seq);
        const target = tasks.find((t) => t.id === command.task_id);
        if (snapshot.type === 'task_snapshot' && target) {
          return { ...snapshot, title: target.title, status: target.status };
        }
      }
      if (command.type === 'rename_task') {
        const target = tasks.find((t) => t.id === command.task_id);
        if (target) target.title = command.title;
        queueMicrotask(() => refresh?.());
        return { type: 'ok', correlation: seq };
      }
      if (command.type === 'set_task_pinned') {
        const target = tasks.find((t) => t.id === command.task_id);
        if (target) {
          if (command.pinned) target.pinned_at = '2026-12-18T12:10:00Z';
          else delete target.pinned_at;
        }
        queueMicrotask(() => refresh?.());
        return { type: 'ok', correlation: seq };
      }
      if (command.type === 'mark_task_read') {
        const target = tasks.find((t) => t.id === command.task_id);
        if (target) target.unread = null;
        queueMicrotask(() => refresh?.());
        return { type: 'ok', correlation: seq };
      }
      if (command.type === 'retry_task') {
        return { type: 'task_started', task_id: command.task_id };
      }
    },
  });

  // 1. Open completed task, rename it via context menu, verify both sidebar & header update.
  const doneRow = page.locator('[data-section="recent"] .task-item', { hasText: 'Completed task' });
  await doneRow.click();
  await expect(page.getByRole('heading', { name: 'Completed task' })).toBeVisible();

  await doneRow.click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Rename Conversation' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  const input = dialog.getByLabel('Conversation title');
  await expect(input).toHaveValue('Completed task');
  await input.fill('Refined Architecture Review');
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole('heading', { name: 'Refined Architecture Review' })).toBeVisible();
  await expect(page.locator('[data-section="recent"] .task-item', { hasText: 'Refined Architecture Review' })).toBeVisible();

  // 2. Pin conversation -> dedicated Pinned section appears at top; then Unpin removes it.
  await page.locator('[data-section="recent"] .task-item', { hasText: 'Refined Architecture Review' }).click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Pin Conversation' }).click();
  const pinnedSection = page.locator('[data-section="pinned"]');
  await expect(pinnedSection).toBeVisible();
  await expect(pinnedSection.locator('.task-item', { hasText: 'Refined Architecture Review' })).toBeVisible();

  await pinnedSection.locator('.task-item', { hasText: 'Refined Architecture Review' }).click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Unpin Conversation' }).click();
  await expect(pinnedSection).toHaveCount(0);

  // 3. Failed + unread task offers Retry Task and Mark as Read in top control group.
  const failedRow = page.locator('[data-section="recent"] .task-item', { hasText: 'Failed unread task' });
  await failedRow.click({ button: 'right' });
  await expect(page.getByRole('menuitem', { name: 'Retry Task' })).toBeVisible();
  await page.getByRole('menuitem', { name: 'Mark as Read' }).click();
  expect(sent.some((c) => c.type === 'mark_task_read' && c.task_id === ID_FAILED)).toBe(true);

  await failedRow.click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Retry Task' }).click();
  expect(sent.some((c) => c.type === 'retry_task' && c.task_id === ID_FAILED)).toBe(true);

  // 4. New Task in workspace opens new task composer with that workspace.
  await page.locator('[data-section="recent"] .task-item', { hasText: 'Refined Architecture Review' }).click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'New Task in polaris' }).click();
  await expect(page.getByRole('textbox', { name: 'Task goal' })).toBeVisible();
});
