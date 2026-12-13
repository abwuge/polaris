import type { Page, WebSocketRoute } from '@playwright/test';
import type { AppSettings, Command, Frame, ServerEvent, TaskRow } from '../src/lib/protocol/generated';

const roles = { profile_id: '', model_override: '' };
const settings: AppSettings = {
  executor: roles, quality_gate: roles, tech_director: roles,
  primary_provider: 'layout-provider', model_preference: '', default_workspace: '/workspace/layout',
  task_budget: { max_steps: null, max_tokens: null, max_wall_clock_secs: null },
  default_max_revisions: null,
  context: { enabled: true, trigger_bytes: null, keep_recent_steps: 6 },
  files: { max_file_mib: 16, max_files: 12, max_total_mib: 64 },
  memory: {
    enabled: true, maintenance_paused: false, reflection: roles,
    recall_max_chars: null, reflection_max_tokens: null, reflection_daily_tokens: null,
    reflection_timeout_secs: 60,
    embedding: { provider: null, remote: { credential_id: '', endpoint: '', model: '' } },
  },
};

export const runningTask = '检查前端布局 / Check frontend layout';
const tasks: TaskRow[] = Array.from({ length: 5 }, (_, index) => ({
  id: `layout-task-${index}`, owner: null, status: index ? 'succeeded' : 'running',
  title: null,
  goal_text: index ? `Previous layout task ${index}` : runningTask,
  workspace: '/workspace/layout',
  updated_at: new Date(Date.UTC(2026, 11, 12, 12, 0 - index * 5)).toISOString(),
}));

export function respond(command: Command, seq: number): ServerEvent {
  switch (command.type) {
    case 'hello': return { type: 'hello_accepted', server_version: 'fixture', server_id: 'layout' };
    case 'list_tasks': return { type: 'task_list', tasks };
    case 'get_settings': return { type: 'settings', settings };
    case 'list_plugins': return { type: 'plugin_list', plugins: [] };
    case 'list_providers': return {
      type: 'provider_list', pending_login: null, protocols: ['openai_responses'], providers: [{
        profile: { id: 'layout-provider', name: 'Layout test provider', protocol: 'openai_responses', endpoint: 'https://provider.invalid/v1', default_model: 'layout-model' },
        ready: true, has_key: true, account: null,
      }],
    };
    case 'list_provider_models': return { type: 'provider_models', provider_id: command.provider_id, models: [] };
    case 'subscribe_task': return {
      type: 'task_snapshot', title: null, task_id: command.task_id, recent_events: [], models: [], agents: [], messages: [],
      use_memory: true, initial_images: [], can_resume: false, decisions: [], status: 'running', goal_text: runningTask,
      progress: { steps: 3, tokens_used: 420, wall_clock_secs: 38, pct_used: 0, recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 }, subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 } },
    };
    case 'get_task_chat': return { type: 'task_chat', task_id: command.task_id, messages: [] };
    case 'get_memories': return { type: 'memory_snapshot', snapshot: {
      records: [], revisions: [], changes: [], usages: [], evidence: [], index_status: 'disabled',
      jobs: [{ id: 'layout-job', task_id: tasks[0].id, status: 'failed', attempts: 1, message: 'Fixture job failed', tokens_used: 0, input_tokens: null, output_tokens: null, cached_input_tokens: null, unconfirmed_tokens: 0 }],
    } };
    case 'unsubscribe_task':
    case 'stop_task': return { type: 'ok', correlation: seq };
    default: return { type: 'err', correlation: seq, message: `Unexpected fixture request: ${command.type}` };
  }
}

export async function openFixtureApp(page: Page, hooks?: {
  connect?: (socket: WebSocketRoute, attempt: number) => boolean | void;
  command?: (command: Command, attempt: number, socket: WebSocketRoute, seq: number) => ServerEvent | false | void;
}) {
  const ws = 'ws://layout-fixture.invalid/ws';
  let connections = 0;
  await page.routeWebSocket(ws, (socket) => {
    const attempt = ++connections;
    if (hooks?.connect?.(socket, attempt) === false) return;
    socket.onMessage((message) => {
      const request = JSON.parse(String(message)) as Frame<Command>;
      const override = hooks?.command?.(request.payload, attempt, socket, request.seq);
      if (override === false) return;
      const response: Frame<ServerEvent> = {
        seq: request.seq, correlation: request.seq, payload: override ?? respond(request.payload, request.seq),
      };
      socket.send(JSON.stringify(response));
    });
  });
  await page.addInitScript((address) => {
    localStorage.setItem('polaris.profiles', JSON.stringify([{
      id: 'layout', label: 'Layout fixture', url: address, ws: address, token: 'fixture', transport: 'websocket',
    }]));
  }, ws);
  await page.goto('/');
}
