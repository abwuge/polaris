import { expect, test, type Locator } from '@playwright/test';
import type { Command, Frame, ModelOption, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const providerId = 'layout-provider';
const models = [
  { id: 'layout-model', name: 'Layout Model', capabilities: null, cost_hint: null, reasoning_efforts: ['low', 'future'], default_reasoning_effort: 'low' },
  { id: 'alternate-model', name: 'Alternate Model', capabilities: null, cost_hint: null, reasoning_efforts: ['medium', 'xhigh', 'max'] },
] satisfies ModelOption[];

test('model effort stays inline, does not select on drag, and persists per model for submission', async ({ page, browserName }) => {
  const [first, second] = models;
  let currentModel = first.id;
  let eventSeq = 1000;
  const selections: string[] = [];
  const submitted: Extract<Command, { type: 'start_task' }>[] = [];
  await openFixtureApp(page, {
    command(command, _attempt, socket) {
      switch (command.type) {
        case 'list_providers': return {
          type: 'provider_list', pending_login: null, protocols: ['openai_responses'], providers: [{
            profile: { id: providerId, name: 'Layout test provider', protocol: 'openai_responses', endpoint: 'https://provider.invalid/v1', default_model: currentModel },
            ready: true, has_key: true, account: null,
          }],
        };
        case 'list_provider_models': return { type: 'provider_models', provider_id: command.provider_id, models };
        case 'set_primary_model': {
          expect(command.provider_id).toBe(providerId);
          selections.push(command.model);
          currentModel = command.model;
          // The fixture sends the correlated reply before these broadcasts.
          queueMicrotask(() => {
            for (const payload of [{ type: 'settings_changed' }, { type: 'providers_changed' }] as const) {
              const frame: Frame<ServerEvent> = { seq: eventSeq++, correlation: null, payload };
              socket.send(JSON.stringify(frame));
            }
          });
          return { type: 'ok', correlation: 0 };
        }
        case 'start_task':
          submitted.push(command);
          return { type: 'task_started', task_id: 'layout-task-0' };
      }
    },
  });

  const trigger = page.getByRole('button', { name: /Switch primary model/ });
  const slider = page.getByRole('slider', { name: /^Reasoning effort/ });
  const goalInput = page.getByRole('textbox', { name: 'Task goal' });
  const newTask = page.getByRole('button', { name: /^New Task/ });
  const modelOption = (model: ModelOption) => page.getByRole('button', { name: model.name, exact: true });
  const expectPrimary = (model: ModelOption) =>
    expect(trigger).toHaveAccessibleName(new RegExp(`${model.id}|${model.name}`));

  async function openList() {
    await goalInput.hover();
    await trigger.click();
    await expect(modelOption(first)).toBeVisible();
    await expect(modelOption(second)).toBeVisible();
  }

  async function hoverInline(control: Locator, inList = false) {
    // Measure before hovering so a newly opened surface cannot become the original row.
    const original = await control.evaluate((button, allowRow) => {
      let row = button;
      if (allowRow) {
        const buttons = 'button, [role="button"]';
        while (row.parentElement && row.parentElement.querySelectorAll(buttons).length === 1) {
          row = row.parentElement;
        }
      }
      const { x, y, width, height } = row.getBoundingClientRect();
      return { x, y, width, height };
    }, inList);
    await control.hover();
    await expect(slider).toBeVisible();
    const track = await slider.boundingBox();
    const tolerance = 1; // Fractional CSS pixels.
    expect(track !== null &&
      track.x >= original.x - tolerance && track.y >= original.y - tolerance &&
      track.x + track.width <= original.x + original.width + tolerance &&
      track.y + track.height <= original.y + original.height + tolerance,
    `POLARIS_EFFORT_MUST_STAY_INLINE: slider ${JSON.stringify(track)} is outside the original control ${JSON.stringify(original)}`).toBe(true);
    return track!;
  }

  async function expectEndpoint(endpoint: 'min' | 'max') {
    await expect.poll(() => slider.evaluate((element, edge) => {
      if (element instanceof HTMLInputElement && element.type === 'range') {
        return element.valueAsNumber === Number(element[edge] || (edge === 'min' ? 0 : 100));
      }
      const value = element.getAttribute('aria-valuenow');
      return value !== null && Number(value) === Number(element.getAttribute(`aria-value${edge}`) ?? (edge === 'min' ? 0 : 100));
    }, endpoint)).toBe(true);
  }

  async function dragEffort(model: ModelOption, direction: 'left' | 'right') {
    const { x, y, width, height } = await hoverInline(modelOption(model), true);
    const inset = Math.min(2, width / 4);
    const left = x + inset;
    const right = x + width - inset;
    const centerY = y + height / 2;
    const [from, to] = direction === 'right' ? [left, right] : [right, left];
    await page.mouse.move(from, centerY);
    await page.mouse.down();
    await page.mouse.move(to, centerY, { steps: 8 });
    await page.mouse.up();
    await expect(modelOption(first)).toBeVisible();
    await expect(modelOption(second)).toBeVisible();
    await expectEndpoint(direction === 'right' ? 'max' : 'min');
  }

  async function submit(goal: string, reasoning: NonNullable<(typeof submitted)[number]['reasoning']>) {
    const index = submitted.length;
    await goalInput.fill(goal);
    await page.getByRole('button', { name: 'Start Task' }).click();
    await expect.poll(() => submitted[index]?.goal).toBe(goal);
    expect(submitted[index].reasoning).toEqual(reasoning);
    await expect(page.getByRole('heading', { name: runningTask })).toBeVisible();
  }

  // Load the actual catalog, then check geometry before invoking any effort callback.
  await openList();
  await page.keyboard.press('Escape');
  await expect(modelOption(second)).toBeHidden();
  await goalInput.hover();
  await hoverInline(trigger);
  await expect(page.getByRole('combobox', { name: 'Reasoning effort', exact: true }),
    'POLARIS_LEGACY_REASONING_COMBOBOX: legacy reasoning combobox must be absent').toHaveCount(0);
  await slider.press('Home');
  await expectEndpoint('min');
  await expect(slider).toHaveAttribute('aria-valuetext', 'Low');
  await slider.press('End');
  await expect(slider).toHaveAttribute('aria-valuetext', 'future');
  await expectEndpoint('max');

  await openList();
  await dragEffort(second, 'right');
  await expectPrimary(first);
  expect(selections, 'Dragging an unselected model must not send set_primary_model').toEqual([]);

  // Hold one pointer through both ends. Chromium supports continuous touch
  // via CDP. On desktop WebKit use a mouse and wait for the long press.
  await goalInput.hover();
  const row = (await modelOption(second).boundingBox())!;
  const y = row.y + row.height / 2;
  const finger = browserName === 'chromium' ? await page.context().newCDPSession(page) : undefined;
  const move = (x: number) => finger
    ? finger.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x, y }] })
    : page.mouse.move(x, y);
  const x = row.x + row.width / 2;
  if (finger) {
    await finger.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] });
  } else {
    await page.mouse.move(x, y);
    await page.mouse.down();
  }
  await expect(modelOption(second)).toHaveClass(/\bdragging\b/);
  await expect(slider).toBeVisible();
  await move(row.x + 2);
  await expectEndpoint('min');
  await move(row.x + row.width - 2);
  await expectEndpoint('max');
  if (finger) {
    await finger.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await finger.detach();
  } else {
    await page.mouse.up();
  }
  await expect(modelOption(second)).toBeVisible();
  await expectPrimary(first);
  expect(selections).toEqual([]);

  await goalInput.hover();
  await modelOption(second).click();
  await expect(modelOption(first)).toBeHidden();
  await expectPrimary(second);
  expect(selections).toEqual([second.id]);
  await submit('Use dragged effort for second model', { provider_id: providerId, model: second.id, effort: 'max' });
  await newTask.click();

  await page.reload();
  await expectPrimary(second);
  // Opening the list also waits for the catalog on the fresh page.
  await openList();
  await hoverInline(modelOption(second), true);
  await expectEndpoint('max');
  await goalInput.hover();
  await dragEffort(second, 'left');
  await expectPrimary(second);
  expect(selections).toEqual([second.id]);
  await goalInput.click();
  await submit('Drag back left to first model level', { provider_id: providerId, model: second.id, effort: 'medium' });
  await newTask.click();

  await openList();
  await goalInput.hover();
  await modelOption(first).click();
  await expectPrimary(first);
  expect(selections).toEqual([second.id, first.id]);
  await submit('Preserve first model independent effort after reload', { provider_id: providerId, model: first.id, effort: 'future' });
});

for (const [name, levels, preferred, expected] of [
  ['unreported levels', null, undefined, 'medium'],
  ['empty levels', [], undefined, 'medium'],
  ['a single level', ['future'], undefined, 'future'],
  ['a catalog default', ['medium', 'future'], 'future', 'future'],
  ['a catalog default without levels', null, 'future', 'future'],
  ['medium before the middle level', ['medium', 'xhigh', 'max'], undefined, 'medium'],
  ['an unavailable default', ['low', 'future', 'max', 'ultra'], 'high', 'max'],
] as const) test(`submits an explicit reasoning effort with ${name}`, async ({ page }) => {
  const model = { ...models[0], reasoning_efforts: levels ? [...levels] : null, default_reasoning_effort: preferred };
  const submitted: Extract<Command, { type: 'start_task' }>[] = [];
  await openFixtureApp(page, {
    command(command) {
      switch (command.type) {
        case 'list_providers': return {
          type: 'provider_list', pending_login: null, protocols: ['openai'], providers: [{
            profile: { id: providerId, name: 'Responses', protocol: 'openai', endpoint: 'https://provider.invalid/v1', default_model: model.id },
            ready: true, has_key: true, account: null,
          }],
        };
        case 'list_provider_models': return { type: 'provider_models', provider_id: providerId, models: [model] };
        case 'start_task':
          submitted.push(command);
          return { type: 'task_started', task_id: 'layout-task-0' };
      }
    },
  });
  await page.getByRole('button', { name: /Switch primary model/ }).click();
  await expect(page.getByRole('button', { name: model.name, exact: true })).toBeVisible();
  await expect(page.getByRole('textbox', { name: 'Reasoning effort' })).toHaveCount(0);
  if (!levels || levels.length < 2) {
    await expect(page.locator('input[type="range"][aria-label^="Reasoning effort"]')).toHaveCount(0);
  }
  await page.keyboard.press('Escape');
  await page.getByRole('textbox', { name: 'Task goal' }).fill('Use default effort');
  await page.getByRole('button', { name: 'Start Task' }).click();
  await expect(page.getByRole('heading', { name: runningTask })).toBeVisible();
  expect(submitted[0].reasoning).toEqual({ provider_id: providerId, model: model.id, effort: expected });
});

test('a slow catalog preserves the saved effort and the editor saves and clears its URL', async ({ page }) => {
  let respond!: () => void;
  const url = 'https://provider.invalid/catalog?version=1';
  const saved: (string | undefined)[] = [];
  await page.addInitScript(() => {
    localStorage.setItem('polaris.task-reasoning', JSON.stringify({
      [JSON.stringify(['layout', 'layout-provider', 'layout-model'])]: 'future',
    }));
  });
  await openFixtureApp(page, {
    command(command, _attempt, socket, seq) {
      switch (command.type) {
        case 'list_providers': return {
          type: 'provider_list', pending_login: null, protocols: ['openai'], providers: [{
            profile: { id: providerId, name: 'Gateway', protocol: 'openai', endpoint: 'https://provider.invalid/v1',
              default_model: models[0].id, model_catalog_url: url },
            ready: true, has_key: true, account: null,
          }],
        };
        case 'list_provider_models':
          respond = () => socket.send(JSON.stringify({ seq, correlation: seq, payload: {
            type: 'provider_models', provider_id: providerId, models,
          } }));
          return false;
        case 'upsert_provider':
          saved.push(command.model_catalog_url);
          return { type: 'ok', correlation: seq };
      }
    },
  });
  await page.getByRole('textbox', { name: 'Task goal' }).fill('Use saved effort');
  await expect(page.getByRole('button', { name: /Loading reasoning effort/ })).toBeDisabled();
  await expect(page.getByRole('button', { name: /Switch primary model/ })).toHaveAttribute('data-effort', 'future');
  respond();
  await expect(page.getByRole('button', { name: 'Start Task' })).toBeEnabled();
  await expect(page.getByRole('button', { name: /Switch primary model/ })).toHaveAttribute('data-effort', 'future');
  await page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Models & Accounts', exact: true }).click();
  await page.locator('.provider-main').click();
  await page.getByText('Display Name, Protocol & Model Catalog').click();
  const field = page.getByLabel('Model Catalog URL', { exact: false });
  await expect(field).toHaveValue(url);
  for (const value of [url + '&next=2', '']) {
    await field.fill(value);
    await page.getByRole('button', { name: 'Save API Config' }).click();
    await expect.poll(() => saved.length).toBe(value ? 1 : 2);
    expect(saved.at(-1)).toBe(value || undefined);
  }
});
