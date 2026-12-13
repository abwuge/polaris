import { expect, test } from '@playwright/test';
import type { TaskRow, TaskStatus } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

function makeTask(
  id: string,
  title: string,
  status: TaskStatus,
  workspace: string,
  minutesAgo: number,
  owner: TaskRow['owner'] = null,
): TaskRow {
  return {
    id,
    owner,
    title,
    goal_text: title,
    status,
    workspace,
    updated_at: new Date(Date.UTC(2026, 11, 12, 12, 0) - minutesAgo * 60_000).toISOString(),
  };
}

test('groups sidebar tasks into recent (capped at 8 without expand), projects (5 + expand) and flat all (5 + expand)', async ({ page }) => {
  const tasks: TaskRow[] = [
    // 2 running + 1 failed + 1 halted (focus) + 10 completed = 14 roots across 2 workspaces
    makeTask('p-run-1', 'Alpha 运行任务', 'running', '/workspace/alpha', 15),
    makeTask('p-run-1-sub', 'Alpha 子任务', 'running', '/workspace/alpha', 10, {
      task_id: 'p-run-1',
      agent_id: 'agent-1',
    }),
    makeTask('b-run-1', 'Beta 运行任务', 'running', '/workspace/beta', 5),
    makeTask('p-fail-1', 'Alpha 失败任务', 'failed', '/workspace/alpha', 25),
    makeTask('p-halt-1', 'Alpha 暂停任务', 'halted', '/workspace/alpha', 40),
    makeTask('b-ok-1', 'Beta 最新完成', 'succeeded', '/workspace/beta', 2),
    makeTask('p-ok-1', 'Alpha 完成 1', 'succeeded', '/workspace/alpha', 8),
    makeTask('p-ok-2', 'Alpha 完成 2', 'succeeded', '/workspace/alpha', 12),
    makeTask('p-ok-3', 'Alpha 完成 3', 'succeeded', '/workspace/alpha', 20),
    makeTask('p-ok-4', 'Alpha 完成 4', 'succeeded', '/workspace/alpha', 30),
    makeTask('p-ok-5', 'Alpha 完成 5', 'succeeded', '/workspace/alpha', 50),
    makeTask('p-ok-6', 'Alpha 完成 6', 'succeeded', '/workspace/alpha', 60),
    makeTask('b-ok-2', 'Beta 完成 2', 'succeeded', '/workspace/beta', 70),
    makeTask('b-ok-3', 'Beta 完成 3', 'succeeded', '/workspace/beta', 80),
    makeTask('b-ok-4', 'Beta 完成 4', 'succeeded', '/workspace/beta', 90),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
    },
  });

  // 1. Recent section: 8 items, no expand button, no "焦点 · 8/14" header badge
  const recent = page.locator('[data-section="recent"]');
  await expect(recent.locator('.major-header')).toHaveText('最近');
  await expect(recent.locator('.task-item')).toHaveCount(8);
  await expect(recent.locator('.group-more-btn')).toHaveCount(0);
  // Running tasks come first in Recent even if Beta 最新完成 has a newer timestamp
  await expect(recent.locator('.task-item').first()).toHaveText('Beta 运行任务');
  await expect(recent.locator('.task-item').nth(1)).toHaveText('Alpha 运行任务');
  await expect(recent.locator('.task-item').nth(2)).toHaveText('Alpha 失败任务');
  await expect(recent.locator('.task-item').nth(3)).toHaveText('Alpha 暂停任务');
  await expect(recent.locator('.task-item').nth(4)).toHaveText('Beta 最新完成');

  // Inline subtask expand & selection inside sidebar
  const subToggle = recent.getByRole('button', { name: '展开 1 个子任务' });
  await expect(subToggle).toBeVisible();
  await subToggle.click();
  const subItem = recent.locator('.subtask-item').filter({ hasText: 'Alpha 子任务' });
  await expect(subItem).toBeVisible();
  await subItem.click();
  await expect(subItem).toHaveClass(/\bselected\b/);

  // 2. Projects section: workspace groups each default to 5 rows and expand on click
  const projects = page.locator('[data-section="projects"]');
  const alphaGroup = projects.locator('.project-group[data-workspace="/workspace/alpha"]');
  const betaGroup = projects.locator('.project-group[data-workspace="/workspace/beta"]');
  await expect(alphaGroup.locator('.task-item')).toHaveCount(5);
  await expect(alphaGroup.locator('.group-more-btn')).toHaveText('+4');
  await expect(alphaGroup.locator('.group-more-btn')).toHaveAccessibleName('展开其余 4 条');
  await expect(betaGroup.locator('.task-item')).toHaveCount(5);
  await expect(betaGroup.locator('.group-more-btn')).toHaveCount(0);

  await alphaGroup.locator('.group-more-btn').click();
  await expect(alphaGroup.locator('.task-item')).toHaveCount(9);
  await expect(alphaGroup.locator('.group-more-btn')).toHaveText('');
  await expect(alphaGroup.locator('.group-more-btn')).toHaveAccessibleName('收起');
  await alphaGroup.locator('.group-more-btn').click();
  await expect(alphaGroup.locator('.task-item')).toHaveCount(5);

  // Clicking '+' on a workspace group selects that workspace and opens new task composer
  await betaGroup.locator('.project-head').hover();
  await betaGroup.getByRole('button', { name: '在 beta 新建任务' }).click();
  await expect(page.getByRole('textbox', { name: '任务目标' })).toBeVisible();
  await expect(page.getByRole('heading', { name: '新建任务' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: '更换工作目录', exact: true })).toHaveAttribute('title', '/workspace/beta');

  // 3. Flat chronological All section: purely sorted by updated_at desc, default 5 rows + expand
  const all = page.locator('[data-section="all"]');
  await expect(all.locator('.task-item')).toHaveCount(5);
  await expect(all.locator('.task-item').first()).toHaveText('Beta 最新完成');
  await expect(all.locator('.group-more-btn')).toHaveText('+9');
  await expect(all.locator('.group-more-btn')).toHaveAccessibleName('展开其余 9 条');
  await all.locator('.group-more-btn').click();
  await expect(all.locator('.task-item')).toHaveCount(14);

  // 4. Search bypasses caps and matches subtasks
  const search = page.getByRole('textbox', { name: '筛选任务' });
  await search.fill('Alpha 子任务');
  await expect(recent.locator('.task-item')).toHaveCount(1);
  await expect(recent.locator('.subtask-item')).toContainText('Alpha 子任务');
});

test('recent section expands beyond 8 when more than 8 tasks are running', async ({ page }) => {
  const tasks: TaskRow[] = Array.from({ length: 12 }, (_, i) =>
    makeTask(
      `run-${i}`,
      i < 10 ? `运行任务 ${i}` : `历史任务 ${i}`,
      i < 10 ? 'running' : 'succeeded',
      '/workspace/alpha',
      i,
    ),
  );

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') return { type: 'task_list', tasks };
    },
  });

  const recent = page.locator('[data-section="recent"]');
  await expect(recent.locator('.task-item')).toHaveCount(10);
  await expect(recent.locator('.group-more-btn')).toHaveCount(0);
});
