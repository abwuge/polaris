import { expect, test } from '@playwright/test';
import { openFixtureApp } from './app-fixture';
import { confirmCandidate } from './composition-events';

test('workspace selection stays open through IME confirmation and cancellation', async ({ page }) => {
  await openFixtureApp(page);
  const picker = page.getByRole('button', { name: 'Change workspace directory', exact: true });
  await picker.click();
  await page.getByRole('button', { name: 'Enter path', exact: true }).click();
  const path = page.getByRole('textbox', { name: 'Workspace directory' });
  await path.fill('/workspace/中文');
  await path.dispatchEvent('keydown', { key: 'Enter', isComposing: true });
  await expect(picker).toHaveAttribute('title', '/workspace/layout');
  await expect(path).toBeVisible();
  await path.dispatchEvent('keydown', { key: 'Enter', keyCode: 229 });
  await expect(path).toBeVisible();
  await path.dispatchEvent('keydown', { key: 'Escape', isComposing: true });
  await expect(path).toBeVisible();
  await confirmCandidate(path);
  await expect(path).toBeVisible();
  await path.press('Enter');
  await expect(picker).toHaveAttribute('title', '/workspace/中文');
});

test('IME selection never starts a task and explicit Ctrl+Enter still submits once', async ({ page }) => {
  const submitted: string[] = [];
  await openFixtureApp(page, { command(command) {
    if (command.type === 'start_task') {
      submitted.push(command.goal);
      return false;
    }
  } });
  const goal = page.getByRole('textbox', { name: 'Task goal' });
  const start = page.getByRole('button', { name: 'Start Task' });
  await goal.fill('确认');
  await expect(start).toBeEnabled();
  await goal.dispatchEvent('keydown', { key: 'Enter', ctrlKey: true, isComposing: true });
  await expect(start).toBeEnabled();
  await goal.dispatchEvent('compositionstart');
  await goal.dispatchEvent('keydown', { key: 'Enter', metaKey: true });
  await expect(start).toBeEnabled();
  await goal.blur();
  await goal.focus();
  await confirmCandidate(goal, true);
  await expect(start).toBeEnabled();
  await expect(goal).toHaveValue('确认');
  expect(submitted).toEqual([]);
  await goal.press('Control+Enter');
  await expect.poll(() => submitted).toEqual(['确认']);
});
