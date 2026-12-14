import { DEFAULT_SETTINGS } from "../lib/protocol/generated";
import type {
  AgentNode,
  AppSettings,
  ArtifactRef,
  ChatMessage,
  Command,
  Decision,
  Event,
  MemorySnapshot,
  ModelAssignment,
  PluginInfo,
  ProgressView,
  ProjectTodo,
  ProviderListItem,
  ServerEvent,
  TaskRow,
} from "../lib/protocol/generated";

export type PreviewSceneId = "launchpad" | "workspace" | "archive" | "memory" | "todos" | "settings";

export interface PreviewSceneDescriptor {
  id: PreviewSceneId;
  label: string;
  description: string;
}

export const PREVIEW_SCENES: PreviewSceneDescriptor[] = [
  { id: "launchpad", label: "Launchpad", description: "New task composer and grouped sidebar" },
  { id: "workspace", label: "Workspace", description: "Chat stream, tool rail, attachments, and team inspector" },
  { id: "archive", label: "Archive", description: "Retained conversations and restore actions" },
  { id: "memory", label: "Memory", description: "Memory records, relationship graph, and conflict states" },
  { id: "todos", label: "Todos", description: "Active and completed project follow-ups" },
  { id: "settings", label: "Settings", description: "Models, execution, memory, runtime, plugins, and theme" },
];

const WORKSPACE_PRIMARY = "/Users/dev/project/polaris";
const WORKSPACE_SECONDARY = "/Users/dev/project/design-system";

const SAMPLE_PNG_B64 =
  "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAW0lEQVR4nO3PQQ0AIBDAsO2f9A4cQ0K8k1K6M3vZ6Q8BAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIPB84tQEB9mM4WQAAAABJRU5ErkJggg==";

const SAMPLE_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <style>
    body { margin: 0; font-family: -apple-system, BlinkMacSystemFont, sans-serif; background: #0f172a; color: #e2e8f0; padding: 24px; }
    .card { max-width: 560px; margin: 0 auto; border: 1px solid #334155; border-radius: 12px; padding: 20px; background: #1e293b; }
    h1 { margin: 0 0 8px; font-size: 18px; }
    p { margin: 0 0 16px; color: #94a3b8; font-size: 13px; }
    .row { display: flex; gap: 10px; align-items: center; }
    button { background: #3b82f6; color: #fff; border: 0; border-radius: 8px; padding: 8px 14px; font-weight: 600; cursor: pointer; }
    button:hover { background: #2563eb; }
    .pill { font-size: 12px; padding: 4px 10px; border-radius: 999px; background: rgba(56,189,248,0.16); color: #38bdf8; }
  </style>
</head>
<body>
  <div class="card">
    <h1>Sandboxed Interactive HTML Preview</h1>
    <p>Rendered inside Polaris without leaving the conversation.</p>
    <div class="row">
      <button id="btn" type="button">Clicks: <span id="count">0</span></button>
      <span class="pill" id="state">Ready</span>
    </div>
  </div>
  <script>
    let count = 0;
    document.getElementById('btn').addEventListener('click', () => {
      count += 1;
      document.getElementById('count').textContent = String(count);
      document.getElementById('state').textContent = 'Interactive OK';
    });
  </script>
</body>
</html>`;

const SAMPLE_MARKDOWN = `# Preview Architecture

## Goals

- Keep the Polaris host minimal and secure.
- Isolate untrusted HTML inside \`sandbox="allow-scripts"\` without \`allow-same-origin\`.
- Reuse real Svelte components for fast visual reviews.

| Format | Mode | Isolation |
| --- | --- | --- |
| HTML | Modal (default) | Opaque sandbox + offline CSP |
| SVG | Modal | Scriptless \`sandbox=""\` |
| Markdown / JSON / CSV | Modal | Safe DOM rendering |
`;

const SAMPLE_JSON = JSON.stringify(
  {
    plugin: "artifact-preview",
    version: 3,
    sandbox: { allowScripts: true, allowSameOrigin: false, offlineCsp: true },
    limits: { maxFileMib: 16, maxFiles: 12, maxTotalMib: 64 },
  },
  null,
  2,
);

function utf8ToBase64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i]);
  return btoa(binary);
}

function byteLengthOfBase64(b64: string): number {
  return atob(b64).length;
}

const emptyUsage = {
  metered_events: 14,
  input_tokens: 48_200,
  output_tokens: 6_410,
  cached_input_tokens: 31_000,
  input_tokens_without_cache_breakdown: 0,
};

export interface MockState {
  settings: AppSettings;
  providers: ProviderListItem[];
  plugins: PluginInfo[];
  pluginSources: Record<string, string>;
  tasks: TaskRow[];
  todos: ProjectTodo[];
  memory: MemorySnapshot;
  agents: AgentNode[];
  messages: ChatMessage[];
  events: Event[];
  decisions: Decision[];
  models: ModelAssignment[];
  progress: ProgressView;
  artifactData: Record<string, string>;
}

export function createMockState(previewPluginSource?: string): MockState {
  const settings = structuredClone(DEFAULT_SETTINGS);
  settings.primary_provider = "openai-main";
  settings.model_preference = "gpt-5.2";
  settings.default_workspace = WORKSPACE_PRIMARY;
  settings.context.keep_recent_steps = 4;
  settings.memory.reflection_timeout_secs = 60;

  const providers: ProviderListItem[] = [
    {
      profile: {
        id: "openai-main",
        name: "OpenAI Responses",
        protocol: "openai_responses",
        endpoint: "https://api.openai.com/v1",
        default_model: "gpt-5.2",
      },
      ready: true,
      has_key: true,
      account: null,
    },
  ];

  const plugins: PluginInfo[] = previewPluginSource
    ? [
        {
          manifest: {
            version: 3,
            id: "artifact-preview",
            name: "Artifact Preview",
            description: "Interactive sandboxed preview for HTML, SVG, Markdown, JSON, CSV, text/code, and PDF attachments.",
            kind: "preview",
            account: null,
            embedding_space: null,
            preview: {
              mimes: ["text/html", "image/svg+xml", "text/markdown", "application/json", "text/csv", "application/pdf"],
              extensions: ["html", "svg", "md", "json", "csv", "pdf"],
            },
            locale: null,
            settings: [
              { id: "default-mode", label: "Default preview mode", placeholder: "modal / inline", default: "modal" },
              { id: "inline-max-kib", label: "Auto-inline max size (KiB)", placeholder: "512", default: "512" },
              { id: "html-allow-scripts", label: "Allow scripts in HTML sandbox", placeholder: "true / false", default: "true" },
              { id: "html-allow-network", label: "Allow external network in HTML", placeholder: "false / true", default: "false" },
            ],
            browser_extension: true,
          },
          enabled: true,
          config: {
            "default-mode": "modal",
            "inline-max-kib": "512",
            "html-allow-scripts": "true",
            "html-allow-network": "false",
          },
          error: null,
        },
      ]
    : [];

  const htmlB64 = utf8ToBase64(SAMPLE_HTML);
  const mdB64 = utf8ToBase64(SAMPLE_MARKDOWN);
  const jsonB64 = utf8ToBase64(SAMPLE_JSON);

  const artifacts: ArtifactRef[] = [
    { id: "art-png", name: "preview-card.png", mime: "image/png", size_bytes: byteLengthOfBase64(SAMPLE_PNG_B64), sha256: "" },
    { id: "art-html", name: "polaris-ui-demo.html", mime: "text/html", size_bytes: byteLengthOfBase64(htmlB64), sha256: "" },
    { id: "art-md", name: "architecture.md", mime: "text/markdown", size_bytes: byteLengthOfBase64(mdB64), sha256: "" },
    { id: "art-json", name: "preview-config.json", mime: "application/json", size_bytes: byteLengthOfBase64(jsonB64), sha256: "" },
  ];

  const now = Date.UTC(2026, 11, 13, 18, 0);
  const iso = (offsetMin: number) => new Date(now - offsetMin * 60_000).toISOString();

  const tasks: TaskRow[] = [
    {
      id: "task-preview-main",
      owner: null,
      temporary: false,
      archived_at: null,
      unread: null,
      title: "Artifact preview plugin & UI scaffold",
      goal_text: "Build sandboxed artifact preview plugin and interactive frontend preview workflow",
      status: "running",
      workspace: WORKSPACE_PRIMARY,
      updated_at: iso(1),
    },
    {
      id: "task-settings-polish",
      owner: null,
      temporary: true,
      archived_at: null,
      unread: { revision: "preview-settings-outcome", message_id: null },
      title: "Settings layout refinement",
      goal_text: "Simplify settings views with inline units and InfoHint popovers",
      status: "succeeded",
      workspace: WORKSPACE_PRIMARY,
      updated_at: iso(45),
    },
    {
      id: "task-blocked-check",
      owner: null,
      temporary: false,
      archived_at: null,
      unread: null,
      title: "Cloudflare staging deploy check",
      goal_text: "Verify static bundle CSP headers on staging",
      status: "failed",
      workspace: WORKSPACE_PRIMARY,
      updated_at: iso(130),
    },
    {
      id: "task-design-tokens",
      owner: null,
      temporary: false,
      archived_at: null,
      unread: null,
      title: "Token contrast audit",
      goal_text: "Audit light and dark surface contrast ratios",
      status: "succeeded",
      workspace: WORKSPACE_SECONDARY,
      updated_at: iso(290),
    },
    {
      id: "task-preview-archive",
      owner: null,
      temporary: false,
      archived_at: iso(20),
      unread: null,
      title: "Workspace indexing check",
      goal_text: "Check the temporary workspace after indexing",
      status: "succeeded",
      workspace: WORKSPACE_SECONDARY,
      updated_at: iso(120),
    },
  ];

  const agents: AgentNode[] = [
    {
      id: "agent-root",
      task_id: "task-preview-main",
      parent_id: null,
      role: "assistant",
      model_binding: { profile_id: "openai-main", model_override: "gpt-5.2" },
      title: "Assistant",
      instruction: "Coordinate preview plugin and frontend scaffold",
      verification: null,
      status: "running",
      result: "",
    },
    {
      id: "agent-exec",
      task_id: "task-preview-main",
      parent_id: "agent-root",
      role: "executor",
      model_binding: { profile_id: "openai-main", model_override: "gpt-5.2" },
      title: "Plugin Executor",
      instruction: "Implement sandboxed HTML/SVG/Markdown/JSON/CSV/PDF renderers",
      verification: { criteria: ["Sandbox isolates storage and DOM"], checks: ["npm test"] },
      status: "succeeded",
      result: "Implemented plugins/artifact-preview and verified Playwright tests.",
    },
  ];

  const messages: ChatMessage[] = [
    {
      id: "msg-1",
      task_id: "task-preview-main",
      seq: 1,
      timestamp: iso(12),
      sender: { type: "user" },
      recipients: ["agent-root"],
      kind: "message",
      content: "Optimize the frontend preview workflow and support interactive HTML preview via a plugin.",
      reply_to: null,
      quote: null,
      images: [],
      private: false,
      artifacts: [],
      deliveries: [{ role: "agent-root", status: "delivered", error: null }],
    },
    {
      id: "msg-2",
      task_id: "task-preview-main",
      seq: 2,
      timestamp: iso(8),
      sender: { type: "role", role: "agent-root" },
      recipients: [],
      kind: "tool",
      content: "Built artifact-preview.zip (12 KiB) and ran 5 Playwright sandbox tests.",
      tool: {
        kind: "run",
        intent: "Build and verify preview plugin",
        phase: "Verification",
        target: "bash scripts/build-plugins.sh artifact-preview",
        command: "bash scripts/build-plugins.sh artifact-preview && npm test",
        exit_code: 0,
        required: true,
        output: "5 passed (3.7s)",
      },
      reply_to: "msg-1",
      quote: null,
      images: [],
      private: false,
      artifacts: [],
      deliveries: [],
    },
    {
      id: "msg-3",
      task_id: "task-preview-main",
      seq: 3,
      timestamp: iso(2),
      sender: { type: "role", role: "agent-root" },
      recipients: [],
      kind: "delivery",
      content:
        "Implemented the **artifact-preview** plugin and real-component preview bundle. Click the eye icon on `polaris-ui-demo.html`, `architecture.md`, or `preview-config.json` below to inspect them interactively.",
      reply_to: "msg-1",
      quote: null,
      images: [],
      private: false,
      artifacts,
      deliveries: [],
    },
  ];

  const events: Event[] = [
    {
      seq: 1,
      timestamp: iso(11),
      task_id: "task-preview-main",
      agent_id: "agent-root",
      executor_intent: null,
      kind: {
        type: "role_activity",
        role: "assistant",
        model: "gpt-5.2",
        status: "running",
        summary: "Building workerless preview plugin infrastructure",
        input_tokens: 10_200,
        output_tokens: 2_200,
        cached_input_tokens: 6_000,
      },
    },
    {
      seq: 2,
      timestamp: iso(4),
      task_id: "task-preview-main",
      agent_id: "agent-exec",
      executor_intent: null,
      kind: {
        type: "role_activity",
        role: "quality_gate",
        model: "gpt-5.2",
        status: "completed",
        summary: "Verified HTML sandbox isolation and file delivery limits",
        input_tokens: 4_100,
        output_tokens: 700,
        cached_input_tokens: 2_400,
      },
    },
  ];

  const decisions: Decision[] = [
    {
      id: "dec-1",
      task_id: "task-preview-main",
      agent_id: "agent-exec",
      applies_at: 2,
      deviation: "none",
      level: "allow",
      rationale: "All sandbox isolation and multi-format checks passed.",
      instruction: null,
      confidence: 0.96,
    },
  ];

  const models: ModelAssignment[] = [
    { role: "assistant", connection_id: "openai-main", model: "gpt-5.2", reasoning_effort: "high" },
    { role: "executor", connection_id: "openai-main", model: "gpt-5.2", reasoning_effort: "medium" },
  ];

  const progress: ProgressView = {
    steps: 14,
    tokens_used: 54_610,
    wall_clock_secs: 186,
    pct_used: 28,
    recorded_usage: emptyUsage,
    subtree_usage: emptyUsage,
  };

  const todos: ProjectTodo[] = [
    {
      id: "todo-1",
      workspace: WORKSPACE_PRIMARY,
      title: "Add SVG pan-and-zoom keyboard shortcuts",
      description: "Support +/- and 0 shortcuts inside the SVG preview modal.",
      closed: false,
      source: null,
    },
    {
      id: "todo-2",
      workspace: WORKSPACE_PRIMARY,
      title: "Audit WKWebView navigation handler for blob PDFs",
      description: "Verify allow_navigation permits about:srcdoc and blob: without opening top-level external pages.",
      closed: true,
      source: { task_id: "task-preview-main", message_id: "msg-1" },
    },
  ];

  const memory: MemorySnapshot = {
    records: [
      {
        id: "mem-1",
        scope: WORKSPACE_PRIMARY,
        scope_reason: "Polaris preview plugin architecture",
        paths: [{ uri: "architecture/preview-sandbox", disclosure: "on_demand", priority: 10 }],
        purpose: "design_decision",
        title: "HTML preview uses opaque sandbox without allow-same-origin",
        content: "Always render HTML artifacts inside <iframe sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\"> with offline CSP by default.",
        confidence: 0.96,
        status: "active",
        source_ids: ["msg-1"],
        inference: false,
        valid_from: null,
        valid_until: null,
        supersedes: [],
        roles: ["assistant"],
        locked: true,
        version: 2,
        related_ids: ["mem-2", "mem-3"],
        created_at: iso(600),
        updated_at: iso(30),
      },
      {
        id: "mem-2",
        scope: WORKSPACE_PRIMARY,
        scope_reason: "macOS desktop WKWebView navigation behavior",
        paths: [{ uri: "desktop/webview-navigation", disclosure: "on_demand", priority: 8 }],
        purpose: "causal_lesson",
        title: "WKWebView navigation_handler intercepts iframe srcdoc",
        content: "Allow about:srcdoc, about:blank, and blob: in polaris-ui allow_navigation so sandboxed HTML and PDF previews load cleanly.",
        confidence: 0.88,
        status: "tentative",
        source_ids: ["msg-2"],
        inference: false,
        valid_from: null,
        valid_until: null,
        supersedes: [],
        roles: ["assistant", "executor"],
        locked: false,
        version: 1,
        related_ids: ["mem-1"],
        created_at: iso(120),
        updated_at: iso(20),
      },
      {
        id: "mem-3",
        scope: WORKSPACE_PRIMARY,
        scope_reason: "User confirmed default collapsed preview mode",
        paths: [{ uri: "ui/preview-default-mode", disclosure: "always", priority: 9 }],
        purpose: "user_preference",
        title: "Keep HTML attachments collapsed by default",
        content: "Show a compact attachment card with an eye icon button; open the full modal on click unless inline mode is explicitly enabled.",
        confidence: 0.9,
        status: "conflict",
        source_ids: ["msg-3"],
        inference: false,
        valid_from: null,
        valid_until: null,
        supersedes: [],
        roles: ["assistant"],
        locked: false,
        version: 1,
        related_ids: ["mem-1"],
        created_at: iso(90),
        updated_at: iso(10),
      },
    ],
    revisions: [],
    changes: [],
    usages: [],
    evidence: [],
    index_status: "ready",
    jobs: [],
  };

  return {
    settings,
    providers,
    plugins,
    pluginSources: previewPluginSource ? { "artifact-preview": previewPluginSource } : {},
    tasks,
    todos,
    memory,
    agents,
    messages,
    events,
    decisions,
    models,
    progress,
    artifactData: {
      "art-png": SAMPLE_PNG_B64,
      "art-html": htmlB64,
      "art-md": mdB64,
      "art-json": jsonB64,
    },
  };
}

export function createMockResponder(state: MockState) {
  return function respond(command: Command, seq: number): ServerEvent {
    switch (command.type) {
      case "hello":
        return { type: "hello_accepted", server_version: "preview", server_id: "polaris-preview" };
      case "list_tasks":
        return { type: "task_list", tasks: state.tasks };
      case "mark_task_read": {
        const task = state.tasks.find((t) => t.id === command.task_id);
        if (task?.unread?.revision === command.revision) task.unread = null;
        return { type: "ok", correlation: seq };
      }
      case "set_task_archived": {
        const task = state.tasks.find((t) => t.id === command.task_id);
        if (task) {
          task.archived_at = command.archived ? new Date().toISOString() : null;
          if (!command.archived) task.temporary = false;
        }
        return { type: "ok", correlation: seq };
      }
      case "get_settings":
        return { type: "settings", settings: state.settings };
      case "save_settings": {
        const { type: _, ...settings } = command;
        state.settings = settings;
        return { type: "ok", correlation: seq };
      }
      case "restore_default_settings":
        state.settings = structuredClone(DEFAULT_SETTINGS);
        return { type: "settings", settings: state.settings };
      case "list_providers":
        return { type: "provider_list", providers: state.providers, pending_login: null, protocols: ["openai_responses"] };
      case "list_provider_models":
        return {
          type: "provider_models",
          provider_id: command.provider_id,
          models: [
            { id: "gpt-5.2", name: "GPT-5.2", capabilities: "reasoning", cost_hint: null, reasoning_efforts: ["low", "medium", "high"], default_reasoning_effort: "medium" },
          ],
        };
      case "list_plugins":
        return { type: "plugin_list", plugins: state.plugins };
      case "get_plugin_web":
        return { type: "plugin_web", source: state.pluginSources[command.id] ?? "" };
      case "set_plugin_enabled": {
        const plugin = state.plugins.find((p) => p.manifest.id === command.id);
        if (plugin) plugin.enabled = command.enabled;
        return { type: "ok", correlation: seq };
      }
      case "set_plugin_config": {
        const plugin = state.plugins.find((p) => p.manifest.id === command.id);
        if (plugin) plugin.config = command.config;
        return { type: "ok", correlation: seq };
      }
      case "list_project_todos":
        return { type: "project_todos", todos: state.todos };
      case "create_project_todo":
        state.todos = [command.todo, ...state.todos];
        return { type: "project_todo_saved", todo: command.todo };
      case "update_project_todo": {
        const todo = state.todos.find((t) => t.id === command.id);
        if (todo) {
          todo.title = command.title;
          todo.description = command.description;
          todo.closed = command.closed;
          return { type: "project_todo_saved", todo };
        }
        return { type: "ok", correlation: seq };
      }
      case "get_memories":
        return { type: "memory_snapshot", snapshot: state.memory };
      case "subscribe_task": {
        const task = state.tasks.find((t) => t.id === command.task_id) ?? state.tasks[0];
        const isMain = task.id === "task-preview-main";
        return {
          type: "task_snapshot",
          task_id: task.id,
          title: task.title,
          goal_text: task.goal_text,
          status: task.status,
          can_resume: task.status === "failed",
          recent_events: isMain ? state.events : [],
          models: state.models,
          agents: isMain ? state.agents : [],
          messages: isMain ? state.messages : [],
          use_memory: true,
          initial_images: [],
          decisions: isMain ? state.decisions : [],
          progress: state.progress,
        };
      }
      case "get_task_chat":
        return {
          type: "task_chat",
          task_id: command.task_id,
          messages: command.task_id === "task-preview-main" ? state.messages : [],
        };
      case "get_task_models":
        return { type: "task_models", task_id: command.task_id, models: state.models };
      case "get_artifact_chunk": {
        const data = state.artifactData[command.artifact_id];
        if (!data) return { type: "err", correlation: seq, message: "Artifact not found in preview scene" };
        return {
          type: "artifact_chunk",
          task_id: command.task_id,
          artifact_id: command.artifact_id,
          offset: 0,
          data,
          eof: true,
        };
      }
      case "send_message": {
        const nextSeq = (state.messages.at(-1)?.seq ?? 0) + 1;
        state.messages = [
          ...state.messages,
          {
            id: command.message_id,
            task_id: command.task_id,
            seq: nextSeq,
            timestamp: new Date().toISOString(),
            sender: { type: "user" },
            recipients: command.recipients,
            kind: "message",
            content: command.content,
            reply_to: null,
            quote: command.quote ?? null,
            images: command.images ?? [],
            private: Boolean(command.private),
            artifacts: [],
            deliveries: [{ role: "agent-root", status: "delivered", error: null }],
          },
        ];
        return { type: "task_chat", task_id: command.task_id, messages: state.messages };
      }
      case "unsubscribe_task":
      case "stop_task":
      case "ping":
        return { type: "ok", correlation: seq };
      default:
        return { type: "ok", correlation: seq };
    }
  };
}
