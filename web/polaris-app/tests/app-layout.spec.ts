import { expect, test, type Page } from '@playwright/test';
import { openFixtureApp, runningTask } from './app-fixture';
import { expectNoHorizontalOverflow, expectSearchIconClear, expectUnobstructed } from './layout';

async function showSidebar(page: Page, mobile: boolean) {
  if (mobile) {
    await page.getByRole('button', { name: 'Open sidebar' }).click();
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
      const input = page.getByRole('textbox', { name: 'Filter tasks' });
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
      const details = page.getByRole('button', { name: 'Run Details' });
      await details.click();
      await expect(details).toHaveAttribute('aria-pressed', 'true');
      const toolbar = page.locator('.ws-header-actions');
      await expect(toolbar.getByRole('button')).toHaveCount(4);
      for (const control of await toolbar.getByRole('button').all()) await expectUnobstructed(control, { scroll: false });
      await expectNoHorizontalOverflow(page);
    });

    test('memory tabs and the failed-job retry control stay reachable', async ({ page }) => {
      await showSidebar(page, mobile);
      await page.locator('.sidebar').getByRole('button', { name: 'Memory', exact: true }).click();
      await expect(page.locator('.sidebar')).toBeHidden();
      const tabs = page.getByRole('navigation', { name: 'Memory sections' });
      const jobs = tabs.getByRole('button', { name: /Background Jobs/ });
      await expect(jobs.locator('.fail-dot')).toBeVisible();
      await expect(tabs.getByRole('button')).toHaveCount(4);
      for (const tab of await tabs.getByRole('button').all()) await expectUnobstructed(tab, { scroll: false });
      await jobs.click();
      await expectUnobstructed(page.getByRole('button', { name: 'Retry', exact: true }));
      await expectNoHorizontalOverflow(page);
      await page.getByRole('button', { name: 'Back', exact: true }).click();
      if (!mobile) await expect(page.locator('.sidebar')).toBeVisible();
    });

    test('settings navigation remains reachable and shows save bar only when dirty', async ({ page }) => {
      await showSidebar(page, mobile);
      await page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true }).click();
      await expect(page.locator('.sidebar')).toBeHidden();
      const nav = page.getByRole('navigation', { name: 'Settings sections' });
      await expect(nav.getByRole('button')).toHaveCount(7);
      for (const control of await nav.getByRole('button').all()) await expectUnobstructed(control);
      await nav.getByRole('button', { name: 'Execution & Context' }).click();
      await expect(page.getByRole('button', { name: 'Save Settings' })).toHaveCount(0);
      await page.getByLabel('Default Workspace Directory').fill('/workspace/updated');
      await expectUnobstructed(page.getByRole('button', { name: 'Save Settings' }));
      await page.getByRole('button', { name: 'Discard' }).click();
      await expect(page.getByRole('button', { name: 'Save Settings' })).toHaveCount(0);
      await expectNoHorizontalOverflow(page);
      await page.getByRole('button', { name: 'Back', exact: true }).click();
      if (!mobile) await expect(page.locator('.sidebar')).toBeVisible();
    });

    if (mobile) {
      test('completed task actions restore focus after Escape and remove cancellation', async ({ page }) => {
        await showSidebar(page, mobile);
        const trigger = page.locator('[data-section="recent"]').getByRole('button', { name: 'Conversation actions: Previous layout task 1', exact: true });
        const menu = page.getByRole('menu', { name: 'Conversation actions' });
        const archive = menu.getByRole('menuitem', { name: 'Archive Conversation' });
        const remove = menu.getByRole('menuitem', { name: 'Remove Conversation' });
        await expectUnobstructed(trigger);
        await trigger.click();
        await expectUnobstructed(remove);
        await expect(archive).toBeFocused();
        await page.keyboard.press('Escape');
        await expect(menu).toBeHidden();
        await expect(trigger).toBeFocused();

        await page.keyboard.press('Enter');
        await expect(archive).toBeFocused();
        await page.keyboard.press('Tab');
        await expect(remove).toBeFocused();
        await page.keyboard.press('Enter');
        const dialog = page.getByRole('dialog');
        const cancel = dialog.getByRole('button', { name: 'Cancel' });
        const confirm = dialog.getByRole('button', { name: 'Remove Conversation' });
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
        await row.getByRole('button', { name: `Conversation actions: ${runningTask}` }).click();
        await page.getByRole('menuitem', { name: 'Stop Task' }).click();
        const notice = page.getByRole('status').filter({ hasText: 'Stop requested' });
        await expect(notice).toBeVisible();
        const backdrop = page.locator('.sidebar-backdrop');
        await backdrop.click({ position: { x: viewport.width - 20, y: viewport.height - 20 } });
        await expectSidebarClosed(page, mobile);

        const topbar = page.locator('.mobile-topbar');
        const newTask = topbar.getByRole('button', { name: 'New Task' });
        const openSidebar = topbar.getByRole('button', { name: 'Open sidebar' });
        await expectUnobstructed(newTask, { scroll: false });
        await expectUnobstructed(openSidebar, { scroll: false });
        await newTask.click();
        await expect(page.getByRole('textbox', { name: 'Task goal' })).toBeVisible();
        await showSidebar(page, mobile);
        await backdrop.click({ position: { x: viewport.width - 20, y: viewport.height - 20 } });
        await expectSidebarClosed(page, mobile);
        await expect(notice).toBeVisible();
        const dismiss = notice.getByRole('button', { name: 'Dismiss notice' });
        await expectUnobstructed(dismiss, { scroll: false });
        await dismiss.click();
        await expect(notice).toBeHidden();
      });
    }
  });
}
