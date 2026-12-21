import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ChatMessage, Frame, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';
import { loadLiveChineseLocalePlugin } from './live-locale';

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
  const suffix = String(seq).padStart(4, '0');
  const sec = String(seq % 60).padStart(2, '0');
  const min = String(20 + Math.floor(seq / 60)).padStart(2, '0');
  return {
    id: `00000000-0000-4000-8000-00000000${suffix}`,
    seq,
    task_id: taskId,
    timestamp: `2026-12-12T12:${min}:${sec}Z`,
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

function pushEvent(socket: WebSocketRoute, seq: number, payload: ServerEvent): void {
  const frame: Frame<ServerEvent> = { seq, correlation: null, payload };
  socket.send(JSON.stringify(frame));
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

test('investigative shell commands merge into Investigation instead of fragmenting into Run Commands', async ({ page }) => {
  const messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'inspect',
      intent: '列出工作区根目录结构',
      target: '.',
      duration_ms: 8,
      output: 'plugins/\nweb/',
    }),
    toolMsg(2, {
      kind: 'run',
      intent: '检查本机 agy CLI 路径与版本',
      command: 'which agy && agy --version',
      exit_code: 1,
      duration_ms: 15,
      stdout: '',
    }),
    toolMsg(3, {
      kind: 'read',
      intent: '查看 antigravity-agent 模型获取逻辑',
      target: 'plugins/antigravity-agent/src/account.rs',
      duration_ms: 9,
      output: 'pub fn list_models()',
    }),
    toolMsg(4, {
      kind: 'run',
      intent: '检查 ~/.local/bin/agy 版本与存在性',
      command: '~/.local/bin/agy --version; ls -la ~/.local/bin/agy 2>&1 || true',
      exit_code: 0,
      duration_ms: 21,
      stdout: '1.6.1',
    }),
    toolMsg(5, {
      kind: 'run',
      intent: '通过只读 ACP 探测本机 agy 实际返回的模型与 thought_level 列表',
      command: "python3 -c '\nimport json, subprocess\n(profile / \"settings.json\").write_text(…",
      exit_code: 1,
      duration_ms: 58,
      stderr: 'SyntaxError',
    }),
    toolMsg(6, {
      kind: 'run',
      intent: '查看 agy usage --json 输出的模型分组',
      command: '~/.local/bin/agy usage --json 2>&1 || true',
      exit_code: 0,
      duration_ms: 42,
      stdout: '{"status":"SUCCESS"}',
    }),
    toolMsg(7, {
      kind: 'run',
      intent: '检查 PATH 中是否存在多个 agy 可执行文件',
      command: 'echo "$PATH"; which -a agy 2>&1 || true',
      exit_code: 0,
      duration_ms: 11,
      stdout: '/usr/local/bin',
    }),
    toolMsg(8, {
      kind: 'run',
      intent: '核对工作区状态并搜索关键字',
      command: "git -C ../other status -sb && rg -n 'foo|bar' src >/dev/null 2>&1 || true",
      exit_code: 0,
      duration_ms: 16,
      stdout: '',
    }),
    toolMsg(9, {
      kind: 'run',
      intent: '清理旧构建目录',
      command: 'rm -rf dist',
      exit_code: 0,
      duration_ms: 12,
      stdout: '',
    }),
    toolMsg(10, {
      kind: 'run',
      intent: '运行前端测试',
      command: 'cd web/polaris-app && npm test',
      exit_code: 0,
      duration_ms: 820,
      stdout: 'passed',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: '排查命令归类回归',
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
            steps: messages.length,
            tokens_used: 500,
            wall_clock_secs: 20,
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

  // All 8 investigative steps (inspect + read + probe/readonly run commands) collapse into one Investigation chapter
  const crumbs = page.locator('.summary-breadcrumbs .crumb-item');
  await expect(crumbs).toHaveCount(3);
  await expect(crumbs.nth(0)).toContainText('Investigation');
  await expect(crumbs.nth(0)).toContainText('(8)');
  await expect(crumbs.nth(1)).toContainText('Run Commands');
  await expect(crumbs.nth(1)).toContainText('(1)');
  await expect(crumbs.nth(2)).toContainText('Verification & Build');
  await expect(crumbs.nth(2)).toContainText('(1)');
});

test('overflowing summary breadcrumbs keep each title intact, scroll horizontally, and auto-pin to the right on updates', async ({ page }) => {
  let wsSocket: WebSocketRoute | undefined;
  let serverSeq = 600;
  const phaseNames = [
    '排查工作区根目录结构',
    '阅读模型注册表配置',
    '定位前端状态缓存逻辑',
    '检查插件协议响应字段',
    '核对会话订阅刷新时机',
    '调整组件横向滚动样式',
    '补充交互状态边界处理',
    '编写前端回归测试用例',
    '执行类型检查与静态分析',
  ];
  let messages: ChatMessage[] = phaseNames.map((phase, idx) =>
    toolMsg(idx + 1, {
      kind: 'inspect',
      phase,
      intent: `${phase}步骤`,
      target: `src/step-${idx + 1}.ts`,
      duration_ms: 10,
      output: 'ok',
    }),
  );

  await openFixtureApp(page, {
    connect(socket) {
      wsSocket = socket;
    },
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: '多阶段小标题横向滚动',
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
              seq: 20,
              task_id: taskId,
              agent_id: assistantId,
              timestamp: '2026-12-12T12:20:30Z',
              kind: {
                type: 'role_activity',
                role: 'assistant',
                status: 'running',
                model: 'gpt-6.3-astra',
                summary: '继续运行测试',
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: null,
              },
              executor_intent: null,
            },
          ],
          progress: {
            steps: messages.length,
            tokens_used: 600,
            wall_clock_secs: 25,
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

  const summaryBar = page.locator('.rail-summary-bar');
  const breadcrumbs = page.locator('.summary-breadcrumbs');
  const crumbItems = breadcrumbs.locator('.crumb-item');

  await expect(crumbItems).toHaveCount(phaseNames.length);

  // Every breadcrumb item renders completely without shrinking or truncating, and the strip overflows horizontally
  const initialMetrics = await breadcrumbs.evaluate((el) => {
    const items = Array.from(el.querySelectorAll<HTMLElement>('.crumb-item'));
    return {
      clientWidth: el.clientWidth,
      scrollWidth: el.scrollWidth,
      scrollLeft: el.scrollLeft,
      maxScroll: Math.max(0, el.scrollWidth - el.clientWidth),
      allUnclipped: items.every(
        (item) =>
          item.scrollWidth <= item.clientWidth + 1 &&
          getComputedStyle(item).flexShrink === '0',
      ),
      fadeLeft: el.classList.contains('fade-left'),
      fadeRight: el.classList.contains('fade-right'),
    };
  });

  expect(initialMetrics.scrollWidth).toBeGreaterThan(initialMetrics.clientWidth);
  expect(initialMetrics.allUnclipped).toBe(true);
  expect(Math.abs(initialMetrics.scrollLeft - initialMetrics.maxScroll)).toBeLessThanOrEqual(2);
  expect(initialMetrics.fadeLeft).toBe(true);
  expect(initialMetrics.fadeRight).toBe(false);

  // User can scroll horizontally to the left to inspect earlier sub-titles
  await breadcrumbs.evaluate((el) => {
    el.scrollLeft = 0;
    el.dispatchEvent(new Event('scroll'));
  });

  await expect(breadcrumbs).not.toHaveClass(/fade-left/);
  await expect(breadcrumbs).toHaveClass(/fade-right/);

  const scrolledLeft = await breadcrumbs.evaluate((el) => el.scrollLeft);
  expect(scrolledLeft).toBe(0);

  // Dragging horizontally scrolls without toggling the summary bar open/closed state
  const expandedBeforeDrag = await summaryBar.getAttribute('aria-expanded');
  const box = await breadcrumbs.boundingBox();
  expect(box).not.toBeNull();
  await page.mouse.move(box!.x + box!.width - 20, box!.y + box!.height / 2);
  await page.mouse.down();
  await page.mouse.move(box!.x + 20, box!.y + box!.height / 2, { steps: 6 });
  await page.mouse.up();

  await expect(summaryBar).toHaveAttribute('aria-expanded', expandedBeforeDrag!);
  const afterDragLeft = await breadcrumbs.evaluate((el) => el.scrollLeft);
  expect(afterDragLeft).toBeGreaterThan(0);

  // Scroll back to the far left, then push a new chapter update -> auto-scrolls to the rightmost edge
  await breadcrumbs.evaluate((el) => {
    el.scrollLeft = 0;
    el.dispatchEvent(new Event('scroll'));
  });
  expect(await breadcrumbs.evaluate((el) => el.scrollLeft)).toBe(0);

  const nextStep = toolMsg(phaseNames.length + 1, {
    kind: 'run',
    phase: '最终回归验证与收尾',
    intent: '运行最终验证',
    command: 'npm run check',
    exit_code: 0,
    required: true,
    duration_ms: 420,
    stdout: '0 errors',
  });
  messages = [...messages, nextStep];
  pushEvent(wsSocket!, ++serverSeq, {
    type: 'task_chat',
    task_id: taskId,
    messages: [nextStep],
  });

  await expect(crumbItems).toHaveCount(phaseNames.length + 1);
  await expect(crumbItems.last()).toContainText('最终回归验证与收尾');

  const updatedMetrics = await breadcrumbs.evaluate((el) => ({
    scrollLeft: el.scrollLeft,
    maxScroll: Math.max(0, el.scrollWidth - el.clientWidth),
    fadeLeft: el.classList.contains('fade-left'),
    fadeRight: el.classList.contains('fade-right'),
  }));
  expect(Math.abs(updatedMetrics.scrollLeft - updatedMetrics.maxScroll)).toBeLessThanOrEqual(2);
  expect(updatedMetrics.fadeLeft).toBe(true);
  expect(updatedMetrics.fadeRight).toBe(false);
});

test('long tool group supports inline category filtering, keyword search, expand/collapse all, and preserves manual collapse priority', async ({ page }) => {
  const doneAssistant: AgentNode = { ...assistantNode, status: 'succeeded' };
  const messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'inspect',
      phase: 'Discovery',
      intent: 'Scan workspace tree',
      target: 'web/polaris-app/src',
      duration_ms: 14,
      output: 'components/\nlib/',
    }),
    toolMsg(2, {
      kind: 'read',
      phase: 'Discovery',
      intent: 'Read step group component',
      target: 'web/polaris-app/src/components/ToolStepGroup.svelte',
      duration_ms: 12,
      output: '<script lang="ts">...</script>',
    }),
    toolMsg(3, {
      kind: 'replace',
      phase: 'Implementation',
      intent: 'Add inline filter toolbar',
      target: 'web/polaris-app/src/components/ToolStepGroup.svelte',
      lines_changed: 3,
      duration_ms: 19,
      diff: '@@ -10,2 +10,3 @@\n <div class="rail">\n+  <div class="rail-filter-bar"></div>\n </div>',
    }),
    toolMsg(4, {
      kind: 'run',
      phase: 'Verification',
      intent: 'Run type diagnostics',
      command: 'cd web/polaris-app && npm run check',
      exit_code: 1,
      duration_ms: 680,
      stdout: '> svelte-check',
      stderr: 'TS2339: Property missing',
      error: 'TypeCheckFailure: missing prop',
    }),
    toolMsg(5, {
      kind: 'run',
      phase: 'Verification',
      intent: 'Run production bundle',
      command: 'cd web/polaris-app && npm run build',
      exit_code: 0,
      duration_ms: 920,
      stdout: 'built in 2.1s',
    }),
    toolMsg(6, {
      kind: 'run',
      phase: 'Verification',
      intent: 'Run e2e verification',
      command: 'cd web/polaris-app && npx playwright test',
      exit_code: 0,
      required: true,
      duration_ms: 1400,
      stdout: 'all passed',
    }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Long tool filter & search',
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
            steps: messages.length,
            tokens_used: 510,
            wall_clock_secs: 24,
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

  // Open root group (completed group with healed error starts folded)
  const summaryBar = page.locator('.rail-summary-bar');
  await summaryBar.locator('.summary-count').click();
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');

  const filterBar = page.locator('.rail-filter-bar');
  await expect(filterBar).toBeVisible();

  // Category chips reflect exact counts and soft error state
  await expect(filterBar.locator('[data-filter-category="all"]')).toContainText('All');
  await expect(filterBar.locator('[data-filter-category="all"]')).toContainText('6');
  const errChip = filterBar.locator('[data-filter-category="errors"]');
  await expect(errChip).toHaveClass(/is-err/);
  await expect(errChip).toContainText('1');
  await expect(filterBar.locator('[data-filter-category="edits"]')).toContainText('1');
  await expect(filterBar.locator('[data-filter-category="commands"]')).toContainText('3');
  await expect(filterBar.locator('[data-filter-category="reads"]')).toContainText('2');

  // Manually expand Discovery, keep Implementation explicitly collapsed to test restore after filtering
  const discoveryChapter = page.locator('.chapter-item').nth(0);
  const implChapter = page.locator('.chapter-item').nth(1);
  const verifyChapter = page.locator('.chapter-item').nth(2);
  await discoveryChapter.locator('.chapter-title-btn').click();
  await expect(discoveryChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(implChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');

  // Filter by Edits -> only Implementation chapter shown and auto-expanded
  await filterBar.locator('[data-filter-category="edits"]').click();
  await expect(page.locator('.chapter-item')).toHaveCount(1);
  await expect(page.locator('.chapter-title')).toHaveText('Implementation');
  await expect(page.locator('.chapter-item .chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator('.rail-step-intent')).toHaveText('Add inline filter toolbar');

  // Reset to All -> original chapter states restored (Discovery open, Implementation still folded)
  await filterBar.locator('[data-filter-category="all"]').click();
  await expect(page.locator('.chapter-item')).toHaveCount(3);
  await expect(discoveryChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(implChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');

  // Keyword search matches error text case-insensitively and auto-expands Verification chapter
  const searchInput = filterBar.locator('.filter-search-input');
  await searchInput.fill('typecheckfailure');
  await expect(page.locator('.chapter-item')).toHaveCount(1);
  await expect(page.locator('.chapter-title')).toHaveText('Verification');
  await expect(page.locator('.chapter-count')).toHaveText('1/3');
  await expect(page.locator('.rail-step-intent')).toHaveText('Run type diagnostics');

  // Expand all / Collapse all operates on currently filtered visible steps
  const expandAllBtn = filterBar.locator('.filter-expand-btn');
  await expect(expandAllBtn).toContainText('Expand all');
  await expandAllBtn.click();
  await expect(expandAllBtn).toContainText('Collapse all');
  await expect(page.locator(`#chat-message-${messages[3].id} .stream-err`)).toContainText('TS2339: Property missing');

  await expandAllBtn.click();
  await expect(expandAllBtn).toContainText('Expand all');
  await expect(page.locator(`#chat-message-${messages[3].id}`)).toHaveCount(0);

  // Non-matching query displays empty state with Reset filter button
  await searchInput.fill('nonexistent-xyz-token');
  await expect(page.locator('.filter-empty')).toBeVisible();
  await expect(page.locator('.filter-empty')).toContainText('No tool steps match the current filter');
  await expect(expandAllBtn).toBeDisabled();

  // Reset filter clears query & restores original expansion semantics
  await page.locator('.filter-reset-btn').click();
  await expect(searchInput).toHaveValue('');
  await expect(page.locator('.chapter-item')).toHaveCount(3);
  await expect(discoveryChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(implChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(verifyChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');

  // Expand all & Collapse all across the full unfiltered group
  await expandAllBtn.click();
  await expect(expandAllBtn).toContainText('Collapse all');
  await expect(discoveryChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(implChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(verifyChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator('.step-detail')).toHaveCount(6);

  await expandAllBtn.click();
  await expect(expandAllBtn).toContainText('Expand all');
  await expect(discoveryChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(implChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(verifyChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
});

test('clicking a phase breadcrumb expands root and jumps directly to the target chapter with highlight feedback', async ({ page }) => {
  const doneAssistant: AgentNode = { ...assistantNode, status: 'succeeded' };
  const messages: ChatMessage[] = [
    toolMsg(1, { kind: 'inspect', phase: 'Locate Files', intent: 'Locate source', target: 'src/', output: 'a.ts' }),
    toolMsg(2, { kind: 'replace', phase: 'Edit Logic', intent: 'Update logic', target: 'src/a.ts', lines_changed: 1, diff: '@@ -1,1 +1,1 @@\n-old\n+new' }),
    toolMsg(3, { kind: 'run', phase: 'Verify Suite', intent: 'Run tests', command: 'npm test', exit_code: 0, stdout: 'ok' }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Breadcrumb jump test',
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
            steps: messages.length,
            tokens_used: 200,
            wall_clock_secs: 8,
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

  const summaryBar = page.locator('.rail-summary-bar');
  await expect(summaryBar).toHaveAttribute('aria-expanded', 'false');

  // Clicking the second breadcrumb directly expands root + target chapter and highlights it
  const editCrumb = page.locator('.summary-breadcrumbs button.crumb-item', { hasText: 'Edit Logic' });
  await editCrumb.click();

  await expect(summaryBar).toHaveAttribute('aria-expanded', 'true');
  // Short 3-step group with no errors stays clean without a filter toolbar
  await expect(page.locator('.rail-filter-bar')).toHaveCount(0);

  const locateChapter = page.locator('.chapter-item').nth(0);
  const editChapter = page.locator('.chapter-item').nth(1);
  const verifyChapter = page.locator('.chapter-item').nth(2);
  await expect(locateChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(editChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(verifyChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'false');
  await expect(editChapter.locator('.chapter-shell')).toHaveClass(/is-highlighted/);

  // Clicking another breadcrumb while expanded opens and highlights that chapter too
  await page.locator('.summary-breadcrumbs button.crumb-item', { hasText: 'Verify Suite' }).click();
  await expect(verifyChapter.locator('.chapter-title-btn')).toHaveAttribute('aria-expanded', 'true');
  await expect(verifyChapter.locator('.chapter-shell')).toHaveClass(/is-highlighted/);
});

test('tool step details support per-region copy, word wrap toggles, unified diff line-number gutters, and graceful fallback without hunks', async ({ page }) => {
  await page.addInitScript(() => {
    const writes: string[] = [];
    Object.assign(window, { __copiedTexts: writes });
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          writes.push(text);
        },
      },
    });
  });

  const doneAssistant: AgentNode = { ...assistantNode, status: 'succeeded' };
  const longLine = 'segment-'.repeat(30) + 'end';
  const messages: ChatMessage[] = [
    toolMsg(1, {
      kind: 'run',
      phase: 'Inspect & Copy',
      intent: 'Run command with stdout and stderr',
      command: 'cargo test --lib',
      exit_code: 1,
      stdout: `stdout line 1\n${longLine}`,
      stderr: `stderr stack trace line 1\n${longLine}`,
    }),
    toolMsg(2, {
      kind: 'read',
      phase: 'Inspect & Copy',
      intent: 'Read configuration snippet',
      target: 'web/polaris-app/vite.config.ts',
      output: `export default { base: './', note: '${longLine}' };`,
    }),
    toolMsg(3, {
      kind: 'replace',
      phase: 'Inspect & Copy',
      intent: 'Update component with unified diff hunks',
      target: 'src/components/Demo.svelte',
      lines_changed: 3,
      diff: [
        '--- a/src/components/Demo.svelte',
        '+++ b/src/components/Demo.svelte',
        '@@ -12,3 +12,4 @@',
        ' const header = "demo";',
        '-const oldVal = 1;',
        '+const newVal = 2;',
        `+const wide = "${longLine}";`,
        ' export { header };',
      ].join('\n'),
    }),
    toolMsg(4, {
      kind: 'edit',
      phase: 'Inspect & Copy',
      intent: 'Patch without hunk header',
      target: 'src/components/Fallback.svelte',
      lines_changed: 1,
      diff: '-old plain line\n+new plain line',
    }),
    {
      ...toolMsg(5, { kind: 'read', intent: 'placeholder' }, 'raw fallback content line'),
      tool: undefined,
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: 'Detail copy, wrap & diff gutters',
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
            steps: messages.length,
            tokens_used: 320,
            wall_clock_secs: 15,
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

  // Open root & Expand all to inspect all 5 details cleanly
  await page.locator('.rail-summary-bar .summary-count').click();
  await page.locator('.filter-expand-btn').click();

  // 1. Run step: independent copy for stdout and stderr + independent wrap toggles
  const runStep = page.locator(`#chat-message-${messages[0].id}`);
  const stdoutCopy = runStep.locator('[data-copy-region="stdout"]');
  const stderrCopy = runStep.locator('[data-copy-region="stderr"]');
  await stdoutCopy.click();
  await expect(stdoutCopy).toHaveClass(/copied/);
  await expect(stderrCopy).not.toHaveClass(/copied/);

  await stderrCopy.click();
  await expect(stdoutCopy).toHaveClass(/copied/);
  await expect(stderrCopy).toHaveClass(/copied/);

  const stdoutWrapBtn = runStep.locator('[data-wrap-target="stdout"]');
  const stdoutPre = runStep.locator('.stream-out');
  await expect(stdoutWrapBtn).toHaveAttribute('aria-pressed', 'true');
  await expect(stdoutPre).toHaveCSS('white-space', 'pre-wrap');
  await stdoutWrapBtn.click();
  await expect(stdoutWrapBtn).toHaveAttribute('aria-pressed', 'false');
  await expect(stdoutPre).toHaveCSS('white-space', 'pre');
  // stderr wrap stayed independent
  await expect(runStep.locator('[data-wrap-target="stderr"]')).toHaveAttribute('aria-pressed', 'true');

  // 2. Non-run output copy & wrap toggle
  const readStep = page.locator(`#chat-message-${messages[1].id}`);
  await readStep.locator('[data-copy-region="output"]').click();
  await expect(readStep.locator('[data-copy-region="output"]')).toHaveClass(/copied/);
  await readStep.locator('[data-wrap-target="output"]').click();
  await expect(readStep.locator('.stream-out')).toHaveCSS('white-space', 'pre');

  // 3. Unified diff with @@ hunk headers renders aligned old/new line numbers with user-select: none + wrap toggle
  const diffStep = page.locator(`#chat-message-${messages[2].id}`);
  const diffView = diffStep.locator('.diff-view');
  await expect(diffView).toHaveClass(/has-gutter/);
  const ctxFirst = diffView.locator('.diff-line[data-kind="ctx"]').first();
  await expect(ctxFirst.locator('.diff-ln-old')).toHaveText('12');
  await expect(ctxFirst.locator('.diff-ln-new')).toHaveText('12');
  await expect(ctxFirst.locator('.diff-ln-old')).toHaveCSS('user-select', 'none');

  const delLine = diffView.locator('.diff-line[data-kind="del"]');
  await expect(delLine.locator('.diff-ln-old')).toHaveText('13');
  await expect(delLine.locator('.diff-ln-new')).toHaveText('');

  const addLines = diffView.locator('.diff-line[data-kind="add"]');
  await expect(addLines.nth(0).locator('.diff-ln-old')).toHaveText('');
  await expect(addLines.nth(0).locator('.diff-ln-new')).toHaveText('13');
  await expect(addLines.nth(1).locator('.diff-ln-new')).toHaveText('14');

  const ctxLast = diffView.locator('.diff-line[data-kind="ctx"]').last();
  await expect(ctxLast.locator('.diff-ln-old')).toHaveText('14');
  await expect(ctxLast.locator('.diff-ln-new')).toHaveText('15');

  const diffWrapBtn = diffStep.locator('[data-wrap-target="diff"]');
  await expect(diffWrapBtn).toHaveAttribute('aria-pressed', 'true');
  await expect(addLines.nth(1).locator('.diff-code')).toHaveCSS('white-space', 'pre-wrap');
  await diffWrapBtn.click();
  await expect(diffWrapBtn).toHaveAttribute('aria-pressed', 'false');
  await expect(addLines.nth(1).locator('.diff-code')).toHaveCSS('white-space', 'pre');

  await diffStep.locator('[data-copy-region="diff"]').click();
  await expect(diffStep.locator('[data-copy-region="diff"]')).toHaveClass(/copied/);

  // 4. Diff without @@ hunk headers degrades cleanly with no line-number gutter
  const noHunkStep = page.locator(`#chat-message-${messages[3].id}`);
  await expect(noHunkStep.locator('.diff-view')).not.toHaveClass(/has-gutter/);
  await expect(noHunkStep.locator('.diff-gutter')).toHaveCount(0);

  // 5. Fallback message without structured tool still provides output copy & wrap controls
  const fallbackStep = page.locator(`#chat-message-${messages[4].id}`);
  await fallbackStep.locator('[data-copy-region="fallback"]').click();
  await expect(fallbackStep.locator('[data-copy-region="fallback"]')).toHaveClass(/copied/);

  const copiedTexts = await page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts);
  expect(copiedTexts[0]).toBe(`stdout line 1\n${longLine}`);
  expect(copiedTexts[1]).toBe(`stderr stack trace line 1\n${longLine}`);
  expect(copiedTexts[2]).toContain("export default { base: './'");
  expect(copiedTexts[3]).toContain('@@ -12,3 +12,4 @@');
  expect(copiedTexts[4]).toBe('raw fallback content line');
});

test('new tool inspector controls render localized Simplified Chinese labels with zh-CN plugin', async ({ page }) => {
  const locale = loadLiveChineseLocalePlugin();
  const doneAssistant: AgentNode = { ...assistantNode, status: 'succeeded' };
  const messages: ChatMessage[] = [
    toolMsg(1, { kind: 'read', phase: '排查', intent: '读取源码', target: 'src/a.ts', output: 'hello' }),
    toolMsg(2, { kind: 'replace', phase: '修改', intent: '更新代码', target: 'src/a.ts', diff: '@@ -1,1 +1,1 @@\n-a\n+b' }),
    toolMsg(3, { kind: 'run', phase: '验证', intent: '运行校验', command: 'npm run check', exit_code: 1, stderr: 'err' }),
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') {
        return {
          type: 'plugin_list',
          plugins: [{ manifest: locale.manifest, enabled: true, incompatible: false, config: {}, error: null }],
        };
      }
      if (command.type === 'get_plugin_web' && command.id === locale.manifest.id) {
        return { type: 'plugin_web', source: locale.source };
      }
      if (command.type === 'subscribe_task') {
        return {
          type: 'task_snapshot',
          title: '工具中文文案核验',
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
            steps: messages.length,
            tokens_used: 180,
            wall_clock_secs: 6,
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

  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
  await page.locator('.task-item').first().click();

  const filterBar = page.locator('.rail-filter-bar');
  await expect(filterBar).toBeVisible();
  await expect(filterBar.locator('[data-filter-category="all"]')).toContainText('全部');
  await expect(filterBar.locator('[data-filter-category="errors"]')).toContainText('失败');
  await expect(filterBar.locator('[data-filter-category="edits"]')).toContainText('编辑');
  await expect(filterBar.locator('[data-filter-category="commands"]')).toContainText('命令');
  await expect(filterBar.locator('[data-filter-category="reads"]')).toContainText('读取');
  await expect(filterBar.locator('.filter-expand-btn')).toContainText('全部展开');
});
