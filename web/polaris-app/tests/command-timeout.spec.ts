import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import ts from 'typescript';
import { expect, test, type Page } from '@playwright/test';
import type {
  AgentNode,
  ChatMessage,
  Event,
  PluginManifest,
  ToolStep,
} from '../src/lib/protocol/generated';
import { openFixtureApp, respond, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const assistantId = '00000000-0000-4000-8000-000000000001';

function makeAssistant(status: AgentNode['status']): AgentNode {
  return {
    id: assistantId,
    task_id: taskId,
    parent_id: null,
    role: 'assistant',
    title: 'Assistant',
    status,
    instruction: runningTask,
    model_binding: null,
    result: '',
    verification: { criteria: [], checks: [] },
  };
}

function toolMsg(
  seq: number,
  tool: NonNullable<ChatMessage['tool']>,
  content = 'tool receipt',
): ChatMessage {
  const suffix = String(seq).padStart(4, '0');
  const sec = String(seq % 60).padStart(2, '0');
  return {
    id: `00000000-0000-4000-8000-00000000${suffix}`,
    seq,
    task_id: taskId,
    timestamp: `2026-12-20T02:30:${sec}Z`,
    sender: { type: 'role', role: assistantId },
    recipients: [],
    kind: 'tool',
    content,
    tool,
    reply_to: null,
    quote: null,
    private: false,
    deliveries: [],
  };
}

function loadLiveChineseLocalePlugin(): { manifest: PluginManifest; source: string } {
  const repoRoot = resolve(import.meta.dirname, '../../..');
  const manifest = JSON.parse(
    readFileSync(resolve(repoRoot, 'plugins/locale-zh-cn/plugin.json'), 'utf8'),
  ) as PluginManifest;
  const rawTs = readFileSync(resolve(repoRoot, 'plugins/locale-zh-cn/web/locale.ts'), 'utf8');
  const source = ts.transpileModule(rawTs, {
    compilerOptions: {
      module: ts.ModuleKind.ESNext,
      target: ts.ScriptTarget.ES2022,
    },
  }).outputText;
  return { manifest, source };
}

function run(seq: number, command: string, exit: number, detail: Partial<ToolStep> = {}) {
  return toolMsg(seq, { kind: 'run', intent: command, phase: 'Check', command, exit_code: exit, ...detail });
}

async function openCommands(page: Page, messages: ChatMessage[], running = false, chinese = false) {
  const locale = chinese ? loadLiveChineseLocalePlugin() : null;
  const recent_events: Event[] = messages.map(({ seq, timestamp, tool }) => ({
    seq, task_id: taskId, agent_id: assistantId, timestamp, executor_intent: null,
    kind: {
      type: 'tool_call', tool: 'run', file: null, lines_changed: null,
      command: tool!.command!, exit_code: tool!.exit_code!, error: tool!.error ?? null,
      timeout: tool!.timeout, required: tool!.required ?? false,
    },
  }));
  if (running) recent_events.push({
    seq: 20, task_id: taskId, agent_id: assistantId, timestamp: '2026-12-20T02:30:20Z',
    executor_intent: null,
    kind: { type: 'role_activity', role: 'assistant', status: 'running', model: 'layout-model',
      summary: 'Checking workspace state after timeout', input_tokens: 0, output_tokens: 0,
      cached_input_tokens: null },
  });
  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (locale && command.type === 'list_plugins') {
        return { type: 'plugin_list', plugins: [{ manifest: locale.manifest, enabled: true, config: {}, error: null }] };
      }
      if (locale && command.type === 'get_plugin_web' && command.id === locale.manifest.id) {
        return { type: 'plugin_web', source: locale.source };
      }
      if (command.type === 'subscribe_task') {
        const base = respond(command, seq);
        if (base.type !== 'task_snapshot') throw new Error('Missing snapshot fixture');
        return {
          ...base, status: running ? 'running' : 'halted', can_resume: !running,
          agents: [makeAssistant(running ? 'running' : 'failed')], messages, recent_events,
        };
      }
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: taskId, messages };
    },
  });
  await expect(page.locator('html')).toHaveAttribute('lang', chinese ? 'zh-CN' : 'en');
  await page.locator('.task-item').first().click();
}

for (const zh of [false, true]) {
  test(`command deadlines in chat and activity (${zh ? 'zh-CN' : 'en'})`, async ({ page }) => {
    const messages = [
      run(1, 'git status -sb', 0),
      run(2, 'timeout 1 slow-cli', 124, { error: 'program timeout 124', stderr: 'program timeout 124' }),
      run(3, 'npm run check', 0, { required: true }),
      run(4, 'echo started', -2, {
        phase: 'Deploy', timeout: { seconds: 10, shell_exit: 0 }, stdout: 'started',
      }),
      run(5, 'cargo test --workspace', -2, {
        phase: 'Deploy', timeout: { seconds: 30, shell_exit: null },
        stdout: 'step 1 done\n... (output truncated)\nstep 99 done',
        stderr: 'warning: waiting on lock', error: 'warning: waiting on lock',
      }),
    ];
    await openCommands(page, messages, false, zh);
    const timedOut = zh ? '超时' : 'Timed out';
    const deadline = zh ? '命令运行 30 秒后超时' : 'Command timed out after 30s';
    const pipes = zh ? '命令已退出（退出码 0），收集输出时超时（上限 10 秒）'
      : 'Shell exited with code 0. Output collection timed out at 10s.';
    const hint = zh ? '重试前先核对' : 'Check what ran before retrying';
    const summary = page.locator('.rail-summary-bar');
    const check = page.locator('.chapter-item').first();
    const deploy = page.locator('.chapter-item').last();
    const step = (n: number) => page.locator('#chat-message-' + messages[n - 1].id);
    await expect(summary.locator('.summary-status-dot.is-err')).toBeVisible();
    await expect(summary.locator('.step-badge')).toHaveText(timedOut);
    await expect(deploy.locator('.chapter-head .step-badge')).toHaveText(timedOut);
    await expect(step(5).locator('.step-badge')).toHaveText(timedOut);
    await step(5).locator('.rail-step-head').click();
    const detail = step(5).locator('.step-detail');
    await expect(detail).toContainText(deadline);
    await expect(detail).toContainText(hint);
    await expect(detail.locator('.stream-out')).toContainText(/step 1 done[\s\S]*step 99 done/);
    await expect(detail.locator('.stream-err pre')).toHaveText('warning: waiting on lock');
    await expect(detail.getByRole('button', { name: /retry|重试/i })).toHaveCount(0);
    await step(4).locator('.rail-step-head').click();
    await expect(step(4)).toContainText(pipes);
    await expect(step(4).locator('.stream-out')).toHaveText('started');
    await expect(step(4).locator('.stream-err')).toHaveCount(0);
    await deploy.locator('.chapter-title-btn').click();
    await expect(deploy.locator('.mini-chip.is-err')).toHaveCount(2);
    await deploy.locator('.mini-chip', { hasText: 'cargo test --workspace' }).click();
    await expect(deploy.locator('.chapter-peek')).toContainText(deadline);
    await check.locator('.chapter-title-btn').click();
    await expect(step(1).locator('.step-badge')).toHaveText(zh ? '退出码 0' : 'exit 0');
    await expect(step(2).locator('.step-badge')).toHaveText(zh ? '退出码 124' : 'exit 124');
    await expect(step(3).locator('.step-badge')).toHaveText(zh ? '通过' : 'Passed');
    await summary.click();
    await expect(summary).toHaveAttribute('aria-expanded', 'false');
    await expect(summary).toContainText(timedOut);

    await page.getByRole('button', { name: zh ? '运行详情' : 'Run Details', exact: true }).click();
    const feed = page.locator('.activity-feed');
    const event = feed.locator('.event-row', { hasText: 'cargo test --workspace' });
    await expect(event).toContainText(deadline);
    await expect(event).toContainText(hint);
    await expect(event).toContainText('warning: waiting on lock');
    await expect(feed).toContainText(pipes);
    await expect(feed).toContainText('program timeout 124');
    await expect(feed).not.toContainText('-2');
  });
}

test('a live step, a silent timeout and a process exit remain distinct', async ({ page }) => {
  const messages = [
    run(1, 'sleep 60', -2, { timeout: { seconds: 15, shell_exit: null } }),
    run(2, 'npm run lint', -2, { stderr: 'program error' }),
  ];
  await openCommands(page, messages, true);
  const summary = page.locator('.rail-summary-bar');
  await expect(summary.locator('.summary-status-dot.is-live')).toBeVisible();
  await expect(summary).not.toContainText('Timed out');
  await expect(page.locator('.live-step')).toContainText('Checking workspace state after timeout');
  const timeout = page.locator('#chat-message-' + messages[0].id);
  await timeout.locator('.rail-step-head').click();
  await expect(timeout).toContainText('Command timed out after 15s');
  await expect(timeout.locator('.code-empty')).toHaveText('No output was captured before timeout');
  await expect(page.locator('#chat-message-' + messages[1].id + ' .step-badge')).toHaveText('exit -2');
});

test('an unrelated check cannot resolve a timed-out command', async ({ page }) => {
  await openCommands(page, [
    run(1, 'npm run build', -2, { timeout: { seconds: 15, shell_exit: null } }),
    run(2, 'git status', 0),
  ]);
  await expect(page.locator('.rail-summary-bar')).toContainText('Timed out');
});
