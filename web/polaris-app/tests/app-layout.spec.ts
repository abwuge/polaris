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
      await page.getByRole('listitem').filter({ hasText: runningTask }).locator('.task-item').click();
      await expectSidebarClosed(page, mobile);
      const details = page.getByRole('button', { name: '运行详情' });
      await details.click();
      await expect(details).toHaveAttribute('aria-pressed', 'true');
      const toolbar = page.locator('.ws-header-actions');
      await expect(toolbar.getByRole('button')).toHaveCount(5);
      for (const control of await toolbar.getByRole('button').all()) await expectUnobstructed(control, { scroll: false });
      await expectNoHorizontalOverflow(page);
    });

    test('memory tabs and the failed-job retry control stay reachable', async ({ page }) => {
      await showSidebar(page, mobile);
      await page.getByRole('navigation', { name: '主导航' }).getByRole('button', { name: '记忆' }).click();
      await expectSidebarClosed(page, mobile);
      const tabs = page.getByRole('navigation', { name: '记忆导航' });
      const jobs = tabs.getByRole('button', { name: /后台处理/ });
      await expect(jobs.locator('.fail-dot')).toBeVisible();
      await expect(tabs.getByRole('button')).toHaveCount(4);
      for (const tab of await tabs.getByRole('button').all()) await expectUnobstructed(tab, { scroll: false });
      await jobs.click();
      await expectUnobstructed(page.getByRole('button', { name: '重试', exact: true }));
      await expectNoHorizontalOverflow(page);
    });

    test('settings navigation remains reachable', async ({ page }) => {
      await showSidebar(page, mobile);
      await page.getByRole('navigation', { name: '主导航' }).getByRole('button', { name: '设置' }).click();
      await expectSidebarClosed(page, mobile);
      const nav = page.getByRole('navigation', { name: '设置分类' });
      await expect(nav.getByRole('button').first()).toBeVisible();
      for (const control of await nav.getByRole('button').all()) await expectUnobstructed(control);
      await expectNoHorizontalOverflow(page);
    });
  });
}
