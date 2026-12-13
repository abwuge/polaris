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

  const trigger = page.getByRole('button', { name: /切换主模型/ });
  const slider = page.getByRole('slider', { name: /^思考强度/ });
  const goalInput = page.getByRole('textbox', { name: '任务目标' });
  const newTask = page.getByRole('button', { name: /^新建任务/ });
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
    await page.getByRole('button', { name: '开始任务' }).click();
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
  await expect(page.getByRole('combobox', { name: '思考强度', exact: true }),
    'POLARIS_LEGACY_REASONING_COMBOBOX: legacy reasoning combobox must be absent').toHaveCount(0);
  await slider.press('Home');
  await expectEndpoint('min');
  await expect(slider).toHaveAttribute('aria-valuetext', '低');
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
  await submit('使用拖动设置的第二个模型思考强度', { provider_id: providerId, model: second.id, effort: 'max' });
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
  await submit('拖回最左侧使用模型的第一个档位', { provider_id: providerId, model: second.id, effort: 'medium' });
  await newTask.click();

  await openList();
  await goalInput.hover();
  await modelOption(first).click();
  await expectPrimary(first);
  expect(selections).toEqual([second.id, first.id]);
  await submit('刷新后保留第一个模型独立设置的思考强度', { provider_id: providerId, model: first.id, effort: 'future' });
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
  await page.getByRole('button', { name: /切换主模型/ }).click();
  await expect(page.getByRole('button', { name: model.name, exact: true })).toBeVisible();
  await expect(page.getByRole('textbox', { name: '思考强度' })).toHaveCount(0);
  if (!levels || levels.length < 2) {
    await expect(page.locator('input[type="range"][aria-label^="思考强度"]')).toHaveCount(0);
  }
  await page.keyboard.press('Escape');
  await page.getByRole('textbox', { name: '任务目标' }).fill('使用默认强度');
  await page.getByRole('button', { name: '开始任务' }).click();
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
  await page.getByRole('textbox', { name: '任务目标' }).fill('使用已保存的档位');
  await expect(page.getByRole('button', { name: /正在读取思考档位/ })).toBeDisabled();
  await expect(page.getByRole('button', { name: /切换主模型/ })).toHaveAttribute('data-effort', 'future');
  respond();
  await expect(page.getByRole('button', { name: '开始任务' })).toBeEnabled();
  await expect(page.getByRole('button', { name: /切换主模型/ })).toHaveAttribute('data-effort', 'future');
  await page.locator('.sidebar').getByRole('button', { name: '设置', exact: true }).click();
  await page.getByRole('button', { name: '模型与账号', exact: true }).click();
  await page.locator('.provider-main').click();
  await page.getByText('显示名称、接口协议与模型目录').click();
  const field = page.getByLabel('模型目录 URL', { exact: false });
  await expect(field).toHaveValue(url);
  for (const value of [url + '&next=2', '']) {
    await field.fill(value);
    await page.getByRole('button', { name: '保存 API 配置' }).click();
    await expect.poll(() => saved.length).toBe(value ? 1 : 2);
    expect(saved.at(-1)).toBe(value || undefined);
  }
});
