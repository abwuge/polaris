import { expect, test } from '@playwright/test';
import { openFixtureApp, respond, runningTask } from './app-fixture';

for (const status of ['failed', 'halted'] as const) {
  test(`ignore ${status} only for this outcome`, async ({ page }) => {
    let updated_at = '2026-12-12T12:00:00Z';
    await openFixtureApp(page, { command(command, _, socket, seq) {
      const event = respond(command, seq);
      if (event.type === 'task_list') {
        return { ...event, tasks: [{ ...event.tasks[0], status, updated_at }] };
      }
      if (event.type === 'task_snapshot') return { ...event, status, can_resume: true };
    } });
    const row = page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask });
    const ignore = page.locator('.task-failure').getByRole('button', { name: 'Ignore Task' });
    const statusDot = page.locator('.ws-header .ws-status-dot');
    await row.click();
    await expect(page.locator('.ws-status-pill')).toHaveAttribute('data-status', status);
    await expect(page.locator('.ws-header').getByRole('button', { name: 'Ignore Task' })).toHaveCount(0);
    if (status === 'failed') {
      await expect(ignore).toBeVisible();
      await ignore.click();
    } else {
      await row.click({ button: 'right' });
      await page.getByRole('menuitem', { name: 'Ignore Task' }).click();
    }
    await expect(row.locator('.status-dot.succeeded')).toBeVisible();
    await expect(page.locator('.ws-status-pill')).toHaveCount(0);
    await expect(statusDot).toHaveAttribute('data-status', 'succeeded');
    await expect(statusDot).toHaveAttribute('aria-label', 'Completed');
    await expect(page.getByRole('button', { name: /Retry Failed Task|Resume Task|Ignore Task/ })).toHaveCount(0);
    await page.reload();
    await row.click();
    await expect(statusDot).toHaveAttribute('data-status', 'succeeded');
    await expect(statusDot).toHaveAttribute('aria-label', 'Completed');
    updated_at = '2026-12-12T13:00:00Z';
    await page.reload();
    await row.click();
    await expect(page.locator('.ws-status-pill')).toHaveAttribute('data-status', status);
    if (status === 'failed') {
      await expect(ignore).toBeVisible();
    } else {
      await row.click({ button: 'right' });
      await expect(page.getByRole('menuitem', { name: 'Ignore Task' })).toBeVisible();
      await page.keyboard.press('Escape');
    }
    await expect(row.locator(`.status-dot.${status}`)).toBeVisible();
  });
}
