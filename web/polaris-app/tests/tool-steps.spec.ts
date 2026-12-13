import { expect, test } from '@playwright/test';
import type { AgentNode, ChatMessage } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const assistantId = '00000000-0000-4000-8000-000000000001';

const assistantNode: AgentNode = {
  id: assistantId,
  task_id: taskId,
  parent_id: null,
  role: 'assistant',
  title: '助理',
  status: 'running',
  instruction: runningTask,
  model_binding: null,
  result: null,
  verification: { criteria: [], checks: [] },
};

function toolMsg(
  seq: number,
  tool: NonNullable<ChatMessage['tool']>,
  content = 'legacy fallback',
): ChatMessage {
  return {
    id: `00000000-0000-4000-8000-00000000010${seq}`,
    seq,
    task_id: taskId,
    timestamp: `2026-12-12T12:20:0${seq}Z`,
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

test('living phase-rail groups model phases, supports chip quick-peek, and separates intent from command output', async ({ page }) => {
  const messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'inspect',
      phase: '定位任务行组件',
      intent: '查看仓库根目录结构',
      target: '.',
      duration_ms: 12,
      output: 'AGENTS.md\ncrates/\nweb/',
    }),
    toolMsg(2, {
      kind: 'run',
      phase: '定位任务行组件',
      intent: '查找任务行组件、样式及构建验证命令',
      command: "git status -sb; cd web/polaris-app; rg -n 'task-item' src",
      exit_code: 0,
      duration_ms: 340,
      stdout: '## main...origin/main\nsrc/App.svelte:438:class="task-item"',
    }),
    toolMsg(3, {
      kind: 'replace',
      phase: '改写单行滚动样式',
      intent: '将任务标题改为单行溢出滚动',
      target: 'web/polaris-app/src/App.svelte',
      lines_changed: 2,
      duration_ms: 18,
      output: 'wrote 21114 bytes',
      diff: '@@ -437,3 +437,4 @@\n <div class="task-item">\n-  <span class="title">{task.title}</span>\n+  <span class="title single-line">{task.title}</span>\n+  <span class="marquee"></span>\n </div>',
    }),
    toolMsg(4, {
      kind: 'run',
      phase: '验证构建',
      intent: '执行 Svelte 类型检查',
      command: 'cd web/polaris-app && npm run check',
      exit_code: 1,
      duration_ms: 1200,
      stdout: '> svelte-check',
      stderr: 'src/App.svelte:451 Error: Property scrollWidth missing',
    }),
    toolMsg(5, {
      kind: 'run',
      phase: '验证构建',
      intent: '验证类型检查与前端构建通过',
      command: 'cd web/polaris-app && npm run check && npm run build',
      exit_code: 0,
      required: true,
      duration_ms: 1420,
      stdout: 'svelte-check found 0 errors',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: '任务列表单行滚动',
          task_id: taskId,
          status: 'running',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [assistantNode],
          messages,
          recent_events: [
            {
              seq: 10,
              task_id: taskId,
              agent_id: assistantId,
              timestamp: '2026-12-12T12:20:09Z',
              kind: {
                type: 'role_activity',
                role: 'assistant',
                status: 'running',
                model: 'gpt-6.3-astra',
                summary: '打包本地桌面应用',
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: null,
              },
              executor_intent: null,
            },
          ],
          progress: {
            steps: 5,
            tokens_used: 420,
            wall_clock_secs: 38,
            pct_used: 0,
            recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
            subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
          },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();

  // Root opens automatically while running, displaying named phase chapters & live row
  await expect(page.locator('.chapter-title', { hasText: '定位任务行组件' })).toBeVisible();
  await expect(page.locator('.chapter-title', { hasText: '改写单行滚动样式' })).toBeVisible();
  await expect(page.locator('.chapter-title', { hasText: '验证构建' })).toBeVisible();
  await expect(page.locator('.live-step')).toContainText('打包本地桌面应用');
  await expect(page.locator('.live-step')).not.toContainText('Running');

  // Verify self-healed badge on the active verification chapter
  await expect(page.locator('.chapter-item').nth(2)).toContainText('Passed after retry');

  // Earlier completed chapter is folded with clickable mini-chips -> quick-peek command step
  const firstChapter = page.locator('.chapter-item').nth(0);
  await firstChapter.locator('.mini-chip', { hasText: 'git status · rg' }).click();
  const peek = firstChapter.locator('.chapter-peek');
  await expect(peek).toBeVisible();
  await expect(peek.locator('.detail-intent')).toHaveText('查找任务行组件、样式及构建验证命令');
  await expect(peek.locator('.cmd-text')).toHaveText("git status -sb; cd web/polaris-app; rg -n 'task-item' src");
  await expect(peek.locator('.stream-out')).toContainText('src/App.svelte:438');
  await expect(peek.locator('.cmd-text')).not.toContainText('查找任务行组件');

  // Expanding chapter switches cleanly to full vertical Intent Sub-Rail
  await firstChapter.locator('.chapter-title-btn').click();
  await expect(firstChapter.locator('.chapter-peek')).toHaveCount(0);
  await expect(firstChapter.locator('.rail-step-intent', { hasText: '查看仓库根目录结构' })).toBeVisible();
  await expect(firstChapter.locator('.rail-step-intent', { hasText: '查找任务行组件、样式及构建验证命令' })).toBeVisible();

  // Clicking failed step in verification chapter shows separated stderr block
  const verifyChapter = page.locator('.chapter-item').nth(2);
  await verifyChapter.locator('.rail-step-head', { hasText: '执行 Svelte 类型检查' }).click();
  await expect(verifyChapter.locator('.stream-err')).toContainText('Property scrollWidth missing');

  // Expanding replace step renders colored unified diff instead of raw byte receipt
  const editChapter = page.locator('.chapter-item').nth(1);
  await editChapter.locator('.chapter-title-btn').click();
  await expect(editChapter.locator('.step-diff-add')).toHaveText('+2');
  await expect(editChapter.locator('.step-diff-del')).toHaveText('-1');
  await editChapter.locator('.rail-step-head', { hasText: '将任务标题改为单行溢出滚动' }).click();
  await expect(editChapter.locator('.diff-view')).toBeVisible();
  await expect(editChapter.locator('.diff-line[data-kind="del"]')).toContainText('-  <span class="title">{task.title}</span>');
  await expect(editChapter.locator('.diff-line[data-kind="add"]').first()).toContainText('+  <span class="title single-line">{task.title}</span>');
  await expect(editChapter.locator('.code-box')).not.toContainText('wrote 21114 bytes');

  // Reduced motion disables live animations cleanly
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await expect(page.locator('.live-step .pulse-ring')).toHaveCSS('animation-name', 'none');
});

test('unnamed short tasks degrade to flat intent rail without phase chapters', async ({ page }) => {
  const doneAssistant: AgentNode = { ...assistantNode, status: 'succeeded' };
  const messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'read',
      intent: '核对步骤折叠逻辑',
      target: 'web/polaris-app/src/components/ToolStepGroup.svelte',
      duration_ms: 9,
      output: 'line 1',
    }),
    toolMsg(2, {
      kind: 'read',
      intent: '检查后端格式化方法',
      target: 'crates/polaris-runtime/src/executor.rs',
      duration_ms: 11,
      output: 'line 2',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: '快速查询',
          task_id: taskId,
          status: 'succeeded',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [doneAssistant],
          messages,
          recent_events: [],
          progress: {
            steps: 2,
            tokens_used: 120,
            wall_clock_secs: 4,
            pct_used: 0,
            recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
            subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
          },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await expect(page.locator('.rail-summary-bar')).toContainText('2 steps');
  await expect(page.locator('.rail-summary-bar')).not.toContainText('Completed');
  await expect(page.locator('.chapter-item')).toHaveCount(0);
  await page.locator('.rail-summary-bar').click();
  await expect(page.locator('.rail-step-intent', { hasText: '核对步骤折叠逻辑' })).toBeVisible();
  await expect(page.locator('.step-chip', { hasText: 'ToolStepGroup.svelte' })).toBeVisible();
});

test('long unnamed tool runs auto-group into workflow phases', async ({ page }) => {
  const messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'inspect',
      intent: '查看项目结构',
      target: '.',
      duration_ms: 10,
      output: 'AGENTS.md\nweb/',
    }),
    toolMsg(2, {
      kind: 'read',
      intent: '确认项目规范',
      target: 'AGENTS.md',
      duration_ms: 8,
      output: '# Polaris',
    }),
    toolMsg(3, {
      kind: 'run',
      intent: '定位状态映射',
      command: "git status -sb; rg -n 'halted' web/polaris-app/src",
      exit_code: 0,
      duration_ms: 40,
      stdout: 'session.svelte.ts:84',
    }),
    toolMsg(4, {
      kind: 'replace',
      intent: '保存忽略记录',
      target: 'web/polaris-app/src/lib/session.svelte.ts',
      lines_changed: 3,
      duration_ms: 15,
      diff: '@@ -80,1 +80,3 @@\n+ignoreTask(id: string) {}',
    }),
    toolMsg(5, {
      kind: 'run',
      intent: '运行前端测试',
      command: 'cd web/polaris-app && npm test',
      exit_code: 0,
      duration_ms: 800,
      stdout: 'passed',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: '自动分组回归',
          task_id: taskId,
          status: 'running',
          goal_text: runningTask,
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          models: [],
          agents: [assistantNode],
          messages,
          recent_events: [],
          progress: {
            steps: 5,
            tokens_used: 300,
            wall_clock_secs: 12,
            pct_used: 0,
            recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
            subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
          },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await expect(page.locator('.summary-breadcrumbs')).toContainText('Investigation');
  await expect(page.locator('.summary-breadcrumbs')).toContainText('Implementation');
  await expect(page.locator('.summary-breadcrumbs')).toContainText('Verification & Build');
  await page.locator('.rail-summary-bar').click();
  await expect(page.locator('.chapter-title', { hasText: 'Investigation' })).toBeVisible();
  await expect(page.locator('.chapter-title', { hasText: 'Implementation' })).toBeVisible();
  await expect(page.locator('.chapter-title', { hasText: 'Verification & Build' })).toBeVisible();
  await expect(page.locator('.chapter-item').nth(0)).toContainText('3 steps');
});
