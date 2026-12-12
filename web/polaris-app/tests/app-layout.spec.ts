import { expect, test, type Page } from '@playwright/test';
import { openFixtureApp, runningTask } from './app-fixture';
import { expectNoHorizontalOverflow, expectSearchIconClear, expectUnobstructed } from './layout';

async function showSidebar(page: Page, mobile: boolean) {
  if (mobile) {
    await page.getByRole('button', { name: '打开侧边栏' }).click();
    await expect.poll(() => page.locator('.sidebar').evaluate(el => el.getBoundingClientRect().left)).toBe(0);
  }
}

async function expectSidebarClosed(page: Page, mobile: boolean) {
  if (mobile) {
    await expect.poll(() => page.locator('.sidebar').evaluate(el => el.getBoundingClientRect().right)).toBeLessThanOrEqual(0);
  }
}

for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 740 }]) {
  const mobile = viewport.width < 900;
  test.describe(`${viewport.width}×${viewport.height}`, () => {
    test.use({ viewport, reducedMotion: 'reduce', hasTouch: mobile });
    test.beforeEach(async ({ page }) => { await openFixtureApp(page); });

    test('recent-task search text clears the icon with placeholder and typed text', async ({ page }) => {
      await showSidebar(page, mobile);
      const input = page.getByRole('textbox', { name: '筛选任务' });
      const icon = page.locator('.sidebar-search .search-icon svg');
      await expectUnobstructed(input);
      await expectSearchIconClear(input, icon);
      await input.fill('Previous');
      await expect(page.getByRole('button', { name: /Previous layout task 1/, exact: false }).first()).toBeVisible();
      await expectSearchIconClear(input, icon);
      await expectNoHorizontalOverflow(page);
    });

    test('expanded run details leave task actions reachable', async ({ page }) => {
      await showSidebar(page, mobile);
      await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
      await expectSidebarClosed(page, mobile);
      const details = page.getByRole('button', { name: '运行详情' });
      await details.click();
      await expect(details).toHaveAttribute('aria-pressed', 'true');
      const toolbar = page.locator('.ws-header-actions');
      await expect(toolbar.getByRole('button')).toHaveCount(4);
      for (const control of await toolbar.getByRole('button').all()) await expectUnobstructed(control, { scroll: false });
      await expectNoHorizontalOverflow(page);
    });

    test('memory tabs and the failed-job retry control stay reachable', async ({ page }) => {
      await showSidebar(page, mobile);
      await page.locator('.sidebar').getByRole('button', { name: '记忆', exact: true }).click();
      await expect(page.locator('.sidebar')).toBeHidden();
      const tabs = page.getByRole('navigation', { name: '记忆导航' });
      const jobs = tabs.getByRole('button', { name: /后台处理/ });
      await expect(jobs.locator('.fail-dot')).toBeVisible();
      await expect(tabs.getByRole('button')).toHaveCount(4);
      for (const tab of await tabs.getByRole('button').all()) await expectUnobstructed(tab, { scroll: false });
      await jobs.click();
      await expectUnobstructed(page.getByRole('button', { name: '重试', exact: true }));
      await expectNoHorizontalOverflow(page);
      await page.getByRole('button', { name: '返回', exact: true }).click();
      if (!mobile) await expect(page.locator('.sidebar')).toBeVisible();
    });

    test('settings navigation remains reachable and shows save bar only when dirty', async ({ page }) => {
      await showSidebar(page, mobile);
      await page.locator('.sidebar').getByRole('button', { name: '设置', exact: true }).click();
      await expect(page.locator('.sidebar')).toBeHidden();
      const nav = page.getByRole('navigation', { name: '设置分类' });
      await expect(nav.getByRole('button')).toHaveCount(5);
      for (const control of await nav.getByRole('button').all()) await expectUnobstructed(control);
      await nav.getByRole('button', { name: '执行与上下文' }).click();
      await expect(page.getByRole('button', { name: '保存设置' })).toHaveCount(0);
      await page.getByLabel('默认工作目录').fill('/workspace/updated');
      await expectUnobstructed(page.getByRole('button', { name: '保存设置' }));
      await page.getByRole('button', { name: '放弃更改' }).click();
      await expect(page.getByRole('button', { name: '保存设置' })).toHaveCount(0);
      await expectNoHorizontalOverflow(page);
      await page.getByRole('button', { name: '返回', exact: true }).click();
      if (!mobile) await expect(page.locator('.sidebar')).toBeVisible();
    });

    if (mobile) {
      test('completed task actions restore focus after Escape and remove cancellation', async ({ page }) => {
        await showSidebar(page, mobile);
        const trigger = page.locator('[data-section="recent"]').getByRole('button', { name: '对话操作：Previous layout task 1', exact: true });
        const menu = page.getByRole('menu', { name: '对话操作' });
        const remove = menu.getByRole('menuitem', { name: '移除对话' });
        await expectUnobstructed(trigger);
        await trigger.click();
        await expectUnobstructed(remove);
        await expect(remove).toBeFocused();
        await page.keyboard.press('Escape');
        await expect(menu).toBeHidden();
        await expect(trigger).toBeFocused();

        await page.keyboard.press('Enter');
        await expect(remove).toBeFocused();
        await page.keyboard.press('Enter');
        const dialog = page.getByRole('dialog');
        const cancel = dialog.getByRole('button', { name: '取消' });
        const confirm = dialog.getByRole('button', { name: '移除对话' });
        await expect(dialog.getByText('Previous layout task 1', { exact: true })).toBeVisible();
        await expectUnobstructed(cancel, { scroll: false });
        await expectUnobstructed(confirm, { scroll: false });
        await expect(confirm).toBeEnabled();
        await expect(cancel).toBeFocused();
        await page.keyboard.press('Enter');
        await expect(dialog).toBeHidden();
        await expect(trigger).toBeFocused();
      });

      test('a stop notice leaves mobile topbar controls and dismissal reachable', async ({ page }) => {
        await showSidebar(page, mobile);
        const row = page.locator('[data-section="recent"] [role="listitem"]').filter({ hasText: runningTask });
        await row.locator('.task-item').click();
        await expectSidebarClosed(page, mobile);
        await showSidebar(page, mobile);
        await row.getByRole('button', { name: `对话操作：${runningTask}` }).click();
        await page.getByRole('menuitem', { name: '停止任务' }).click();
        const notice = page.getByRole('status').filter({ hasText: '已请求停止任务' });
        await expect(notice).toBeVisible();
        const backdrop = page.locator('.sidebar-backdrop');
        await backdrop.click({ position: { x: viewport.width - 20, y: viewport.height - 20 } });
        await expectSidebarClosed(page, mobile);

        const topbar = page.locator('.mobile-topbar');
        const newTask = topbar.getByRole('button', { name: '新任务' });
        const openSidebar = topbar.getByRole('button', { name: '打开侧边栏' });
        await expectUnobstructed(newTask, { scroll: false });
        await expectUnobstructed(openSidebar, { scroll: false });
        await newTask.click();
        await expect(page.getByRole('textbox', { name: '任务目标' })).toBeVisible();
        await showSidebar(page, mobile);
        await backdrop.click({ position: { x: viewport.width - 20, y: viewport.height - 20 } });
        await expectSidebarClosed(page, mobile);
        await expect(notice).toBeVisible();
        const dismiss = notice.getByRole('button', { name: '关闭提示' });
        await expectUnobstructed(dismiss, { scroll: false });
        await dismiss.click();
        await expect(notice).toBeHidden();
      });
    }
  });
}
