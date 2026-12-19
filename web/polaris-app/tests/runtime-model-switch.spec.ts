import { expect, test } from '@playwright/test';
import {
  DEFAULT_SETTINGS,
  type AppSettings,
  type Command,
  type ModelAssignment,
  type ModelOption,
  type PendingModelSwitch,
  type ProviderListItem,
  type ServerEvent,
} from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';
import { expectNoHorizontalOverflow, expectUnobstructed } from './layout';

const taskId = '11111111-1111-1111-1111-111111111111';
const assistantId = '22222222-2222-2222-2222-222222222222';

const providers: ProviderListItem[] = [
  {
    profile: {
      id: 'openai-main',
      name: 'OpenAI Main',
      protocol: 'openai',
      endpoint: 'https://api.openai.com/v1',
      default_model: 'gpt-5.2',
    },
    has_key: true,
    ready: true,
    account: null,
  },
  {
    profile: {
      id: 'anthropic-alt',
      name: 'Anthropic Alt',
      protocol: 'anthropic',
      endpoint: 'https://api.anthropic.com',
      default_model: 'claude-sonnet-4',
    },
    has_key: true,
    ready: true,
    account: null,
  },
];

const catalogs: Record<string, ModelOption[]> = {
  'openai-main': [
    {
      id: 'gpt-5.2',
      name: 'GPT-5.2',
      capabilities: null,
      cost_hint: null,
      reasoning_efforts: ['low', 'medium', 'high'],
      default_reasoning_effort: 'medium',
    },
    {
      id: 'gpt-5.2-mini',
      name: 'GPT-5.2 Mini',
      capabilities: null,
      cost_hint: null,
      reasoning_efforts: ['low', 'medium'],
      default_reasoning_effort: 'medium',
    },
  ],
  'anthropic-alt': [
    {
      id: 'claude-sonnet-4',
      name: 'Claude Sonnet 4',
      capabilities: null,
      cost_hint: null,
      reasoning_efforts: ['medium', 'high'],
      default_reasoning_effort: 'high',
    },
  ],
};

test('runtime model switcher defaults to next request, warns on cross-service switch, and supports permanent ignore', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });

  let settings: AppSettings = { ...DEFAULT_SETTINGS, primary_provider: 'openai-main' };
  const activeModels: ModelAssignment[] = [
    { role: 'assistant', connection_id: 'openai-main', model: 'gpt-5.2', reasoning_effort: 'medium' },
  ];
  let pendingSwitch: PendingModelSwitch | undefined;
  const switchCommands: Extract<Command, { type: 'set_task_model' }>[] = [];
  const ignoreCommands: Extract<Command, { type: 'set_ignore_cross_service_switch_warning' }>[] = [];

  await openFixtureApp(page, {
    command(command, _attempt, socket, seq): ServerEvent | false | void {
      switch (command.type) {
        case 'get_settings':
          return { type: 'settings', settings };
        case 'list_providers':
          return {
            type: 'provider_list',
            pending_login: null,
            protocols: ['openai', 'anthropic'],
            providers,
          };
        case 'list_provider_models':
          return {
            type: 'provider_models',
            provider_id: command.provider_id,
            models: catalogs[command.provider_id] ?? [],
          };
        case 'list_tasks':
          return {
            type: 'task_list',
            tasks: [
              {
                id: taskId,
                temporary: false,
                autonomous: false,
                autonomous_background: false,
                archived_at: null,
                unread: null,
                owner: null,
                title: 'Runtime switch check',
                goal_text: 'Runtime switch check',
                status: 'running',
                workspace: '/workspace/demo',
                updated_at: '2026-12-19T12:00:00Z',
              },
            ],
          };
        case 'subscribe_task':
        case 'get_task_snapshot':
          return {
            type: 'task_snapshot',
            task_id: taskId,
            title: 'Runtime switch check',
            can_resume: false,
            recent_events: [],
            models: activeModels,
            ...(pendingSwitch ? { pending_model_switch: pendingSwitch } : {}),
            agents: [
              {
                id: assistantId,
                task_id: taskId,
                parent_id: null,
                role: 'assistant',
                model_binding: {
                  profile_id: 'openai-main',
                  model_override: 'gpt-5.2',
                  reasoning_effort: 'medium',
                },
                title: 'Assistant',
                instruction: 'Runtime switch check',
                verification: null,
                status: 'running',
                result: '',
              },
            ],
            messages: [],
            use_memory: true,
            decisions: [],
            status: 'running',
            goal_text: 'Runtime switch check',
            initial_images: [],
            progress: {
              steps: 1,
              tokens_used: 120,
              wall_clock_secs: 2,
              pct_used: 0,
              recorded_usage: {
                metered_events: 0,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                input_tokens_without_cache_breakdown: 0,
              },
              subtree_usage: {
                metered_events: 0,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                input_tokens_without_cache_breakdown: 0,
              },
            },
          };
        case 'get_task_models':
          return {
            type: 'task_models',
            task_id: taskId,
            models: activeModels,
            ...(pendingSwitch ? { pending_model_switch: pendingSwitch } : {}),
          };
        case 'set_task_model':
          switchCommands.push(command);
          if (
            command.provider_id === 'openai-main' &&
            command.model === 'gpt-5.2' &&
            command.effort === 'medium'
          ) {
            pendingSwitch = undefined;
          } else {
            pendingSwitch = {
              connection_id: command.provider_id,
              model: command.model,
              reasoning_effort: command.effort,
              timing: command.timing,
              armed: command.timing === 'next_agent_loop',
            };
          }
          queueMicrotask(() => {
            socket.send(
              JSON.stringify({
                seq: 0,
                correlation: null,
                payload: { type: 'task_models_changed', task_id: taskId },
              }),
            );
          });
          return { type: 'ok', correlation: seq };
        case 'set_ignore_cross_service_switch_warning':
          ignoreCommands.push(command);
          settings = { ...settings, ignore_cross_service_switch_warning: command.ignore };
          return { type: 'ok', correlation: seq };
      }
    },
  });

  await page.getByRole('button', { name: /Runtime switch check/ }).first().click();

  const trigger = page.getByRole('button', { name: /Switch assistant model/ });
  await expect(trigger).toContainText('GPT-5.2');
  await expectUnobstructed(trigger);

  // 1. Open popup: default timing is "Next request".
  await trigger.click();
  const popup = page.locator('.runtime-model-popup');
  await expect(popup).toBeVisible();
  await expect(popup.getByRole('radio', { name: 'Next request' })).toHaveAttribute('aria-checked', 'true');
  await expect(popup.getByRole('radio', { name: 'Next loop' })).toHaveAttribute('aria-checked', 'false');

  // 2. Same-service switch sends set_task_model immediately with NO warning dialog.
  await popup.getByRole('button', { name: 'GPT-5.2 Mini' }).click();
  await expect.poll(() => switchCommands.length).toBe(1);
  expect(switchCommands[0]).toMatchObject({
    task_id: taskId,
    provider_id: 'openai-main',
    model: 'gpt-5.2-mini',
    timing: 'next_user_request',
  });
  await expect(page.locator('dialog[open]')).toHaveCount(0);

  // 3. Cross-service switch opens warning dialog; cancelling sends no switch.
  const pendingTrigger = page.getByRole('button', { name: /Assistant model pending switch/ });
  await expect(pendingTrigger).toContainText('GPT-5.2 Mini');
  await pendingTrigger.click();
  await popup.getByRole('radio', { name: 'Next loop' }).click();
  await expect.poll(() => switchCommands.length).toBe(2);
  expect(switchCommands[1].timing).toBe('next_agent_loop');

  await popup.getByRole('button', { name: 'Claude Sonnet 4' }).click();
  const warning = page.locator('dialog[open]');
  await expect(warning).toBeVisible();
  await expect(warning).toContainText('Switch across model services?');
  await warning.getByRole('button', { name: 'Cancel' }).click();
  await expect(warning).toHaveCount(0);
  expect(switchCommands.length).toBe(2);

  // 4. Confirming with permanent ignore checked persists setting and switches model.
  await pendingTrigger.click();
  await popup.getByRole('button', { name: 'Claude Sonnet 4' }).click();
  await expect(warning).toBeVisible();
  await warning.getByRole('checkbox', { name: /Don't warn again/ }).check();
  await warning.getByRole('button', { name: 'Switch model' }).click();

  await expect.poll(() => ignoreCommands.length).toBe(1);
  expect(ignoreCommands[0].ignore).toBe(true);
  await expect.poll(() => switchCommands.length).toBe(3);
  expect(switchCommands[2]).toMatchObject({
    provider_id: 'anthropic-alt',
    model: 'claude-sonnet-4',
    timing: 'next_agent_loop',
  });

  // 5. Reverting to active model and switching cross-service again skips the warning dialog.
  await pendingTrigger.click();
  await popup.getByRole('button', { name: /Keep current/ }).click();
  await expect.poll(() => switchCommands.length).toBe(4);
  await expect(trigger).toContainText('GPT-5.2');

  await trigger.click();
  await popup.getByRole('button', { name: 'Claude Sonnet 4' }).click();
  await expect(page.locator('dialog[open]')).toHaveCount(0);
  await expect.poll(() => switchCommands.length).toBe(5);
  expect(switchCommands[4]).toMatchObject({
    provider_id: 'anthropic-alt',
    model: 'claude-sonnet-4',
    timing: 'next_user_request',
  });

  await expectNoHorizontalOverflow(page);
});
