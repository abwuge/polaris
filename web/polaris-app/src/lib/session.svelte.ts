import { untrack } from "svelte";
import { SvelteMap, SvelteSet } from "svelte/reactivity";
import {
  AGENT_USAGE_POLL_MS,
  AGENT_USAGE_STALE_MS,
  isAgentUsageStale,
} from "./agent-usage";
import { rootAssistant } from "./chat";
import {
  clearChatDraft,
  clearTaskChatDrafts,
  clearTaskDraft,
  pruneChatDrafts,
  readChatDraft,
  readTaskDraft,
  temporaryTaskIds,
  writeChatDraft,
  writeTaskDraft,
} from "./draft-storage";
import { formatDuration } from "./format";
import { ClipboardImages } from "./clipboard-images.svelte";
import {
  DEFAULT_SETTINGS,
  type ArtifactRef,
  type ConversationSearchHit,
  type ImageAttachment,
  type TaskStatus,
} from "./protocol/generated";
import { backgroundReconnectDelayMs, reconnectDelayMs } from "./runtime-settings";
import { appendTaskEvent, recentEvents } from "./task-events";
import { RecentRunTracker } from "./recent-runs.svelte";
import {
  conversationId,
  normalizeConversationTitle,
  type ConversationMatch,
} from "./conversation-link";
import { sanitizeTaskGoal, taskDisplayTitle } from "./sidebar-tasks";
import {
  isTerminalTaskStatus,
  shouldNotifyTaskCompletion,
  TaskNotificationPrefs,
  type TaskCompletionAlert,
} from "./task-notifications.svelte";
import { restoreTransportPlugins } from "./protocol/wire";
import { clearPreviewPlugins, syncPreviewPlugins } from "./preview-plugins.svelte";
import type { PendingAccountLogin, PluginInfo } from "./protocol/generated";
import { ConnectionLost, PolarisClient } from "./protocol/client";
import { readProfiles, type ConnectionProfile } from "./profile";
import {
  connectionDetailLabel,
  roleLabel,
  syncServerLocalePlugins,
  t,
  taskStatusLabel,
} from "./i18n";
import type {
  AccountLoginMode,
  AgentId,
  AgentUsageGroup,
  AppSettings,
  AgentNode,
  AutonomousFeedbackKind,
  AutonomousItem,
  AutonomousLaunchpadStyle,
  AutonomousSnapshot,
  BehaviorProfileSnapshot,
  CalibrationRevision,
  Command,
  ChatMessage,
  ChatQuote,
  Decision,
  Event,
  ExecutionKnobOverrides,
  GitCommitSummary,
  MemorySettings,
  MemorySnapshot,
  ModelAssignment,
  ModelOption,
  ModelSwitchTiming,
  PendingModelSwitch,
  ProfileScopeKey,
  ProgressView,
  ProjectTodo,
  ProviderListItem,
  ServerEvent,
  TaskRow,
} from "./protocol/generated";

export type AgentUsageState = {
  status: "idle" | "loading" | "ready" | "failed";
  groups: AgentUsageGroup[];
  error?: string;
  updatedAt?: number;
  attemptedAt?: number;
};

export type AutonomousBannerAlert = {
  id: string;
  kind: "arrival" | "catchup";
  count: number;
  itemId?: string;
  itemKind?: AutonomousItem["kind"];
  title: string;
  summary: string;
};

export type BrowserNotificationSupport =
  | "unsupported"
  | "insecure"
  | "default"
  | "granted"
  | "denied";

export function readNotificationSupport(): BrowserNotificationSupport {
  if (typeof window === "undefined" || !("Notification" in window)) {
    return "unsupported";
  }
  if (window.isSecureContext === false) {
    return "insecure";
  }
  const perm = Notification.permission;
  if (perm === "granted" || perm === "denied") return perm;
  return "default";
}

type WorkCommand = Extract<Command, {
  type: "start_task" | "start_project_todo" | "retry_task" | "resume_task" | "send_message" | "act_on_autonomous_item";
}>;
type UnconfirmedWork = {
  command: WorkCommand;
  resolve: (event: ServerEvent) => void;
  reject: (error: unknown) => void;
};

const MODEL_CATALOG_STALE_MS = 60_000;

type ModelCatalog = {
  key: string;
  revision: number;
  status: "loading" | "ready" | "failed";
  models: ModelOption[];
  error?: string;
  updatedAt?: number;
  attemptedAt?: number;
  refreshing?: boolean;
};

function catalogKey(provider: ProviderListItem): string {
  const { protocol, endpoint } = provider.profile;
  return JSON.stringify([protocol, endpoint, provider.profile.model_catalog_url, provider.has_key]);
}

function isModelCatalogStale(
  entry: ModelCatalog | undefined,
  key: string,
  nowMs = Date.now(),
  ttlMs = MODEL_CATALOG_STALE_MS,
): boolean {
  if (!entry || entry.key !== key) return true;
  if (entry.status === "loading" || entry.refreshing) return false;
  if (entry.status === "failed") {
    return entry.attemptedAt === undefined || nowMs - entry.attemptedAt >= ttlMs;
  }
  if (entry.updatedAt === undefined) return true;
  const lastCheck = Math.max(entry.updatedAt, entry.attemptedAt ?? 0);
  return nowMs - lastCheck >= ttlMs;
}

export class TaskDraft {
  #goal = $state("");
  readonly clipboard = new ClipboardImages();
  useMemory = $state(true);
  #temporary = $state(false);
  allRoles = $state(false);
  busy = $state(false);
  readonly #onPersist: (goal: string, temporary: boolean) => void;

  constructor(
    initialGoal = "",
    onPersist: (goal: string, temporary: boolean) => void = () => {},
  ) {
    this.#goal = initialGoal;
    this.#onPersist = onPersist;
  }

  get goal(): string {
    return this.#goal;
  }

  set goal(value: string) {
    if (this.#goal === value) return;
    this.#goal = value;
    this.#onPersist(value, this.#temporary);
  }

  get temporary(): boolean {
    return this.#temporary;
  }

  set temporary(value: boolean) {
    if (this.#temporary === value) return;
    this.#temporary = value;
    this.#onPersist(this.#goal, value);
  }

  clear(): void {
    this.#goal = "";
    this.clipboard.clear();
    this.useMemory = true;
    this.#temporary = false;
    this.allRoles = false;
    this.#onPersist("", false);
  }
}

export type View = "tasks" | "todos" | "memory" | "settings";
export type SettingsTab =
  | "models"
  | "execution"
  | "memory"
  | "autonomous"
  | "runtime"
  | "plugins"
  | "connection";

export class MiniChatState {
  readonly taskId: string;
  status = $state("running");
  goal = $state("");
  agents = $state<AgentNode[]>([]);
  messages = $state<ChatMessage[]>([]);
  readonly generations = new SvelteMap<AgentId, Extract<ServerEvent, { type: "task_generation" }>>();
  loading = $state(true);
  sending = $state(false);
  error = $state("");

  constructor(taskId: string) {
    this.taskId = taskId;
  }
}

export class ChatDraft {
  #text = $state("");
  readonly clipboard = new ClipboardImages();
  quote = $state.raw<ChatQuote | null>(null);
  recipients = $state.raw<AgentId[]>([]);
  broadcast = $state(false);
  busy = $state(false);
  error = $state("");
  failed = $state.raw<Extract<Command, { type: "send_message" }> | null>(null);
  failedRecipients = $state.raw<AgentId[]>([]);
  editingFailed: Extract<Command, { type: "send_message" }> | null = null;
  readonly #onPersist: (text: string) => void;

  constructor(
    initialText = "",
    onPersist: (text: string) => void = () => {},
  ) {
    this.#text = initialText;
    this.#onPersist = onPersist;
  }

  get text(): string {
    return this.#text;
  }

  set text(value: string) {
    if (this.#text === value) return;
    this.#text = value;
    this.#onPersist(value);
  }

  // A deep link can open before the first task list establishes its
  // lifetime. Keep anything typed in the meantime.
  attachStorage(saved: string): void {
    if (this.#text) this.#onPersist(this.#text);
    else this.#text = saved;
  }

  clearComposer(): void {
    this.#text = "";
    this.clipboard.clear();
    this.quote = null;
    this.recipients = [];
    this.broadcast = false;
    this.#onPersist("");
  }

  clearFailed(): void {
    this.error = "";
    this.failed = null;
    this.failedRecipients = [];
  }

  clear(): void {
    this.clearComposer();
    this.clearFailed();
    this.editingFailed = null;
  }
}

export class TodoDraft {
  title = $state("");
  description = $state("");
  showDescription = $state(false);
  editing = $state.raw<Pick<ProjectTodo, "id" | "closed"> | null>(null);
  submission: ProjectTodo | null = null;
  busy = $state(false);
  error = $state("");

  reset(): void {
    this.title = "";
    this.description = "";
    this.editing = null;
    this.showDescription = false;
    this.submission = null;
    this.error = "";
  }

  startEdit(todo: ProjectTodo): void {
    this.editing = { id: todo.id, closed: todo.closed };
    this.title = todo.title;
    this.description = todo.description;
    this.showDescription = true;
    this.submission = null;
    this.error = "";
  }
}

// Only presentation choices live here. Messages and tool output stay in the
// subscribed task stream. An absent choice still allows the live default.
export class ToolGroupState {
  root = $state<boolean>();
  readonly chapters = new SvelteMap<string, boolean>();
  readonly steps = new SvelteSet<string>();
  readonly peek = new SvelteMap<string, string>();

  constructor(private readonly key: string) {
    try {
      const raw = sessionStorage.getItem(key);
      if (!raw) return;
      const { root, chapters, steps, peek } = JSON.parse(raw);
      const validPairs = (pairs: unknown, type: "boolean" | "string") =>
        Array.isArray(pairs) && pairs.every((pair) => Array.isArray(pair) &&
          pair.length === 2 && typeof pair[0] === "string" && typeof pair[1] === type);
      if ((root !== undefined && typeof root !== "boolean") ||
          !Array.isArray(steps) || !steps.every((id) => typeof id === "string") ||
          !validPairs(chapters, "boolean") || !validPairs(peek, "string")) return;
      this.root = root;
      for (const [id, open] of chapters) this.chapters.set(id, open);
      for (const id of steps) this.steps.add(id);
      for (const [id, step] of peek) this.peek.set(id, step);
    } catch {
      // Malformed data or blocked tab storage leaves the normal defaults.
    }
  }

  save(): void {
    try {
      if (this.root === undefined && !this.chapters.size && !this.steps.size && !this.peek.size) {
        sessionStorage.removeItem(this.key);
        return;
      }
      sessionStorage.setItem(this.key, JSON.stringify({
        root: this.root, chapters: [...this.chapters], steps: [...this.steps], peek: [...this.peek],
      }));
    } catch {
      // In-memory choices still work when the browser refuses storage.
    }
  }
}

export class Session {
  #view = $state<View>("tasks");
  settingsTab = $state<SettingsTab>("models");
  connection = $state<"idle" | "connecting" | "connected" | "failed">("idle");
  connectionName = $state("");
  connectionProfileId = $state("");
  reconnectPhase = $state<"idle" | "fast" | "background" | "manual">("idle");
  reconnectAttempt = $state(0);
  reconnectNextAt = $state<number | null>(null);
  hasConnectedOnce = $state(false);
  detail = $state("");
  error = $state("");
  notice = $state("");
  profiles = $state<ConnectionProfile[]>([]);
  plugins = $state<PluginInfo[]>([]);
  enabledProtocols = $state<string[]>([]);
  providers = $state<ProviderListItem[]>([]);
  modelCatalogs = $state<Record<string, ModelCatalog>>({});
  agentUsage = $state<Record<string, AgentUsageState>>({});
  usageNow = $state(Date.now());
  settings = $state<AppSettings | null>(null);
  behaviorProfiles = $state<BehaviorProfileSnapshot | null>(null);
  behaviorProfilesLoading = $state(false);
  behaviorProfilesError = $state("");
  settingsError = $state("");
  #workspaceChoice = $state<{ profile: string; path: string } | null>(null);
  #rows = $state<TaskRow[]>([]);
  #status = $state("");
  #ignored = new SvelteMap<string, string>();
  selected = $state<string | null>(null);
  #archiveOpen = $state(false);
  #navigationRevision = 0;
  sourceMessage = $state<string | null>(null);
  pendingFindQuery = $state<string | null>(null);
  focusTaskGoal = $state(false);
  updating = $state(false);

  get view(): View {
    return this.#view;
  }
  set view(next: View) {
    if (this.#view !== next) {
      this.#view = next;
      this.#navigationRevision++;
    }
  }

  get archiveOpen(): boolean {
    return this.#archiveOpen;
  }
  set archiveOpen(next: boolean) {
    if (this.#archiveOpen !== next) {
      this.#archiveOpen = next;
      this.#navigationRevision++;
    }
  }

  get navigationRevision(): number {
    return this.#navigationRevision;
  }

  // Only project the current outcome as completed; never change execution history.
  tasks = $derived(this.#rows.map((row): TaskRow =>
    this.#ignored.get(row.id) === row.status ? { ...row, status: "succeeded" } : row));
  conversationTitles = $derived.by(() => {
    const titles = new Map<string, string>();
    for (const row of this.tasks) {
      const label = normalizeConversationTitle(taskDisplayTitle(row));
      if (label) titles.set(row.id.toLowerCase(), label);
    }
    if (this.selected) {
      const selectedKey = this.selected.toLowerCase();
      if (!titles.has(selectedKey)) {
        const label = normalizeConversationTitle(
          this.taskTitle?.trim() || sanitizeTaskGoal(this.goal),
        );
        if (label) titles.set(selectedKey, label);
      }
    }
    return titles;
  });
  status = $derived(this.selected && this.#ignored.get(this.selected) === this.#status
    ? "succeeded" : this.#status);

  conversationTitle(id: string): string | null {
    return this.conversationTitles.get(id.toLowerCase()) ?? null;
  }

  conversationPrefixIndex = $derived.by(() => {
    const index = new Map<string, string | null>();
    for (const id of this.conversationTitles.keys()) {
      if (!conversationId(id)) continue;
      const prefix = id.slice(0, 8);
      if (index.has(prefix)) {
        index.set(prefix, null);
      } else {
        index.set(prefix, id);
      }
    }
    return index;
  });

  resolveConversationReference(ref: string): ConversationMatch | null {
    const key = ref.trim().toLowerCase();
    if (!key) return null;
    if (conversationId(key)) {
      const title = this.conversationTitles.get(key);
      return title ? { id: key, title, matchedBy: "uuid" } : null;
    }
    if (key.length === 8 && /^[0-9a-f]{8}$/.test(key)) {
      const fullId = this.conversationPrefixIndex.get(key);
      if (typeof fullId === "string") {
        const title = this.conversationTitles.get(fullId);
        return title ? { id: fullId, title, matchedBy: "prefix" } : null;
      }
    }
    return null;
  }

  activeWorkspace = $derived.by(() => {
    const selectedTask = this.selected
      ? this.tasks.find((task) => task.id === this.selected)
      : undefined;
    return selectedTask?.workspace?.trim() || this.projectWorkspace;
  });

  #gitCommits = new SvelteMap<string, GitCommitSummary | null>();
  #gitCommitMissAt = new Map<string, number>();
  #gitCommitPending = new Map<string, Set<string>>();
  #gitCommitInflight = new Set<string>();
  #gitCommitTimer = 0;

  #gitCommitKey(workspace: string, hash: string): string {
    return `${workspace}\0${hash}`;
  }

  #clearGitCommitCache(): void {
    if (this.#gitCommitTimer) {
      window.clearTimeout(this.#gitCommitTimer);
      this.#gitCommitTimer = 0;
    }
    this.#gitCommits.clear();
    this.#gitCommitMissAt.clear();
    this.#gitCommitPending.clear();
    this.#gitCommitInflight.clear();
  }

  getGitCommit(workspace: string, hash: string): GitCommitSummary | null | undefined {
    const ws = workspace.trim();
    const normalized = hash.trim().toLowerCase();
    if (!ws || !normalized) return undefined;
    return this.#gitCommits.get(this.#gitCommitKey(ws, normalized));
  }

  requestGitCommits(workspace: string, hashes: string[]): void {
    const ws = workspace.trim();
    if (!ws || !this.connected || !this.client || hashes.length === 0) return;
    const now = Date.now();
    let queued = false;
    for (const raw of hashes) {
      const normalized = raw.trim().toLowerCase();
      if (!normalized) continue;
      const key = this.#gitCommitKey(ws, normalized);
      if (this.#gitCommitInflight.has(key)) continue;
      const cached = untrack(() => this.#gitCommits.get(key));
      if (cached) continue;
      if (cached === null) {
        const seenAt = this.#gitCommitMissAt.get(key) ?? 0;
        if (now - seenAt < 30_000) continue;
      }
      let set = this.#gitCommitPending.get(ws);
      if (!set) {
        set = new Set();
        this.#gitCommitPending.set(ws, set);
      }
      if (!set.has(normalized)) {
        set.add(normalized);
        queued = true;
      }
    }
    if (queued && !this.#gitCommitTimer) {
      this.#gitCommitTimer = window.setTimeout(() => {
        this.#gitCommitTimer = 0;
        this.#flushGitCommitQueue();
      }, 15);
    }
  }

  #flushGitCommitQueue(): void {
    const client = this.client;
    if (!client || !this.connected) {
      this.#gitCommitPending.clear();
      return;
    }
    const generation = this.#generation;
    const entries = [...this.#gitCommitPending.entries()];
    this.#gitCommitPending.clear();
    for (const [workspace, hashSet] of entries) {
      const all = [...hashSet];
      for (let i = 0; i < all.length; i += 64) {
        const batch = all.slice(i, i + 64);
        const keys = batch.map((hash) => this.#gitCommitKey(workspace, hash));
        for (const key of keys) this.#gitCommitInflight.add(key);
        void client
          .request({ type: "resolve_git_commits", workspace, hashes: batch })
          .then((event) => {
            if (generation !== this.#generation) return;
            if (event.type !== "git_commits_resolved") return;
            const fetchedAt = Date.now();
            for (const hash of batch) {
              const key = this.#gitCommitKey(workspace, hash);
              const resolved = event.commits[hash];
              if (resolved) {
                this.#gitCommitMissAt.delete(key);
                this.#gitCommits.set(key, resolved);
              } else {
                this.#gitCommitMissAt.set(key, fetchedAt);
                this.#gitCommits.set(key, null);
              }
            }
          })
          .catch(() => {
            // Silently ignore transient lookup errors; raw hash remains readable.
          })
          .finally(() => {
            for (const key of keys) this.#gitCommitInflight.delete(key);
          });
      }
    }
  }

  notifyCommitCopied(shortHash: string): void {
    this.notice = t("markdown.commitCopied", { hash: shortHash });
  }

  // A conversation has one place in the sidebar, including when a linked
  // child is opened directly. Keep all tasks available to the workspace.
  selectedRoot = $derived.by(() => {
    let row = this.tasks.find((task) => task.id === this.selected);
    const visited = new Set<string>();
    while (row?.owner && !visited.has(row.id)) {
      visited.add(row.id);
      const parent: string = row.owner.task_id;
      row = this.tasks.find((task) => task.id === parent);
    }
    return row;
  });

  get temporaryHint(): string {
    const seconds = this.settings?.tuning.temporary_archive_secs;
    if (!seconds) return t("app.temporaryTask");
    const delay = seconds % 60 ? `${seconds}s` : formatDuration(seconds);
    return t("app.temporaryHint", { delay });
  }

  canIgnore(status: string): boolean {
    return status === "failed" || status === "halted";
  }

  #ignoreKey(id: string): string {
    return `polaris.ignored.${this.connectionProfileId}.${id}`;
  }

  ignoreTask(id: string): void {
    const row = this.#rows.find((item) => item.id === id);
    if (!row || !this.canIgnore(row.status)) return;
    this.#ignored.set(id, row.status);
    try {
      localStorage.setItem(this.#ignoreKey(id), `${row.status}:${row.updated_at}`);
    } catch {
      this.fail(t("session.error.ignoreSaveFailed"));
    }
  }

  #updateRow(id: string, status: TaskRow["status"]): void {
    const row = this.#rows.find((item) => item.id === id);
    if (row) {
      row.status = status;
      if (status === "running" || status === "pending") row.unread = null;
    }
    if (this.#ignored.get(id) !== status && this.#ignored.delete(id)) {
      try { localStorage.removeItem(this.#ignoreKey(id)); } catch { /* Session only. */ }
    }
  }

  #restoreIgnored(rows: TaskRow[]): void {
    for (const row of rows) {
      try {
        const key = this.#ignoreKey(row.id);
        const saved = localStorage.getItem(key);
        if (saved === null) continue;
        if (this.canIgnore(row.status) && saved === `${row.status}:${row.updated_at}`) {
          this.#ignored.set(row.id, row.status);
        } else {
          this.#ignored.delete(row.id);
          localStorage.removeItem(key);
        }
      } catch { /* Storage may be disabled. */ }
    }
  }
  goal = $state("");
  taskTitle = $state<string | null>(null);
  initialImages = $state<ImageAttachment[]>([]);
  initialArtifacts = $state<ArtifactRef[]>([]);
  events = $state.raw<Event[]>([]);
  #eventLimit = DEFAULT_SETTINGS.tuning.recent_events_limit;
  agents = $state<AgentNode[]>([]);
  readonly generations = new SvelteMap<AgentId, Extract<ServerEvent, { type: "task_generation" }>>();
  readonly recentRuns = new RecentRunTracker();
  taskModels = $state<ModelAssignment[]>([]);
  pendingModelSwitch = $state<PendingModelSwitch | null>(null);
  messages = $state<ChatMessage[]>([]);
  decisions = $state<Decision[]>([]);
  progress = $state<ProgressView>({
    steps: 0,
    tokens_used: 0,
    wall_clock_secs: 0,
    pct_used: 0,
    recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
    subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
  });
  taskMemory = $state<boolean | null>(null);
  todoList = $state.raw<{ workspace: string; todos: ProjectTodo[]; loading: boolean; error: string } | null>(null);
  openTodoCount = $derived(this.todoList?.workspace === this.projectWorkspace
    ? this.todoList.todos.filter((todo) => !todo.closed).length : 0);
  memory = $state<MemorySnapshot | null>(null);
  autonomous = $state<AutonomousSnapshot | null>(null);
  autonomousAlert = $state<AutonomousBannerAlert | null>(null);
  taskCompletionAlert = $state<TaskCompletionAlert | null>(null);
  readonly taskNotifications = new TaskNotificationPrefs();
  pendingAutonomousModalItemId = $state<string | null>(null);
  notificationStatus = $state<BrowserNotificationSupport>(readNotificationSupport());
  autonomousUnreadItems = $derived(
    (this.autonomous?.items ?? []).filter((item) => item.status === "active" && item.unread),
  );
  autonomousUnreadCount = $derived(this.autonomousUnreadItems.length);
  miniChat = $state<MiniChatState | null>(null);
  pendingLogin = $state<PendingAccountLogin | null>(null);
  // Keep the launch draft through a trip to settings and reloads, never across servers.
  taskDraft = $state(new TaskDraft());
  readonly #taskViews = new Map<string, {
    tools: Map<string, ToolGroupState>;
    drafts: Map<string, ChatDraft>;
  }>();
  #todoDrafts = $state.raw(new Map<string, TodoDraft>());

  #createTaskDraft(profileId: string): TaskDraft {
    return new TaskDraft(readTaskDraft(profileId), (goal, temporary) => {
      if (temporary || !goal.trim()) {
        clearTaskDraft(profileId);
      } else {
        writeTaskDraft(profileId, goal);
      }
    });
  }

  #knownTaskIds = new Set<string>();
  #temporaryTaskIds = new Set<string>();

  #taskView(taskId: string) {
    let view = this.#taskViews.get(taskId);
    if (!view) {
      view = { tools: new Map(), drafts: new Map() };
      this.#taskViews.set(taskId, view);
    }
    return view;
  }

  get #toolPrefix(): string {
    return `polaris.tools/${encodeURIComponent(this.connectionProfileId)}/`;
  }

  #pruneStoredTools(ids: Set<string>): void {
    try {
      const prefix = this.#toolPrefix;
      for (let i = sessionStorage.length - 1; i >= 0; i--) {
        const key = sessionStorage.key(i);
        if (key?.startsWith(prefix) && !ids.has(key.slice(prefix.length).split("/", 1)[0])) {
          sessionStorage.removeItem(key);
        }
      }
    } catch {
      // Storage is optional, including during initial list reconciliation.
    }
  }

  toolGroup(first: ChatMessage): ToolGroupState {
    const { tools } = this.#taskView(first.task_id);
    let group = tools.get(first.id);
    if (!group) {
      group = new ToolGroupState(`${this.#toolPrefix}${first.task_id}/${first.id}`);
      tools.set(first.id, group);
    }
    return group;
  }

  chatDraft(taskId: string, channel: string): ChatDraft {
    const { drafts } = this.#taskView(taskId);
    let draft = drafts.get(channel);
    if (!draft) {
      const profileId = this.connectionProfileId;
      const persistable = () => this.#knownTaskIds.has(taskId) && !this.#temporaryTaskIds.has(taskId);
      const saved = persistable() ? readChatDraft(profileId, taskId, channel) : "";
      draft = new ChatDraft(saved, (text) => {
        if (!text.trim()) {
          clearChatDraft(profileId, taskId, channel);
          return;
        }
        if (this.connectionProfileId === profileId && persistable()) {
          writeChatDraft(profileId, taskId, channel, text);
        }
      });
      drafts.set(channel, draft);
    }
    return draft;
  }

  todoDraft(workspace: string): TodoDraft {
    let draft = this.#todoDrafts.get(workspace);
    if (!draft) {
      draft = new TodoDraft();
      this.#todoDrafts.set(workspace, draft);
    }
    return draft;
  }

  client: PolarisClient | null = null;
  #generation = 0;
  #catalogRevision = 0;
  #usageRevision = 0;
  #usageRevisions = new Map<string, number>();
  #usageInflight = new Map<string, Promise<void>>();
  #usageClockTimer = 0;
  #usageTaskTimer = 0;
  #taskAlertTimer = 0;
  #taskAlertPaused = false;
  #usageVisibilityHandler: (() => void) | null = null;
  memoryHistoryRows = $state(0);
  memoryPageRows(): number {
    const style=window.getComputedStyle(document.documentElement);
    const line=Number.parseFloat(style.lineHeight)||Number.parseFloat(style.fontSize);
    return Math.max(1,Math.ceil(window.innerHeight/line));
  }
  #chatRefresh: { task: string; again: boolean } | null = null;
  #inflight = new Map<string, { promise: Promise<void>; again: boolean }>();
  #reconnectTimer = 0;
  #reconnectAttempts = 0;
  #retryTuning = DEFAULT_SETTINGS.tuning;
  get #clientTuning() {
    return this.settings?.tuning ?? this.#retryTuning;
  }
  #resuming = false;
  #lastProfile: ConnectionProfile | null = null;
  #reconnectPendingCatchup = false;
  #seenAutonomousProfile = "";
  #seenAutonomousIds = new Set<string>();
  #seenAutonomousSeeded = false;
  #notificationPermissionRequested = false;
  #unconfirmedWork = new Set<UnconfirmedWork>();
  // Project selection is a user preference, not a side effect of a task
  // arriving, completing, or being opened. Child/test workspaces stay local
  // to their tasks.
  get projectWorkspace(): string {
    return this.#workspaceChoice?.profile === this.connectionProfileId
      ? this.#workspaceChoice.path
      : this.settings?.default_workspace || "";
  }
  chooseProjectWorkspace(path: string): void {
    if (path.trim()) this.#workspaceChoice = { profile: this.connectionProfileId, path: path.trim() };
  }
  get connected(): boolean {
    return this.connection === "connected";
  }
  get ready(): boolean {
    return Boolean(this.connected && this.settings && this.primaryProvider?.ready &&
      this.primaryProvider.profile.default_model);
  }
  get primaryProvider(): ProviderListItem | undefined {
    if (!this.settings) return undefined;
    const id = this.settings.primary_provider;
    return id
      ? this.providers.find((p) => p.profile.id === id)
      : this.providers.find((p) => p.ready && p.profile.default_model);
  }
  isAgent(protocol: string): boolean {
    return this.plugins.some(({ enabled, incompatible, manifest }) =>
      !incompatible && enabled && manifest.kind === "agent" && (manifest.agent?.protocol ?? manifest.account?.protocol) === protocol);
  }
  supportsAgentUsage(protocol: string): boolean {
    return this.plugins.some(({ enabled, incompatible, manifest }) =>
      !incompatible && enabled && manifest.kind === "agent" && manifest.account !== null
      && (manifest.agent?.protocol ?? manifest.account.protocol) === protocol);
  }
  get primaryIsAgent(): boolean {
    const primary = this.primaryProvider;
    return Boolean(primary && this.isAgent(primary.profile.protocol));
  }
  #agentProfile(id: string): boolean {
    const provider = this.providers.find((item) => item.profile.id === id);
    return Boolean(provider && this.isAgent(provider.profile.protocol));
  }
  // Automatic selection already excludes agents under a hard task limit.
  // Only manually assigned roles can still be affected. Reflection is metered separately.
  cappedAgentRoles(settings: AppSettings | null): string {
    if (settings?.task_budget.max_tokens == null) return "";
    return (["tech_director", "executor"] as const)
      .filter((role) => this.#agentProfile(settings[role].profile_id))
      .map(roleLabel).join(t("common.listSeparator"));
  }
  reflectionBudgetConflict(memory: MemorySettings): boolean {
    if (!memory.enabled || memory.maintenance_paused || memory.reflection_daily_tokens === 0 ||
      (memory.reflection_max_tokens === null && memory.reflection_daily_tokens === null)) return false;
    // Task pinning overrides even an explicit reflection connection.
    const id = memory.reflection.profile_id;
    if (!id || this.taskDraft.allRoles) return this.primaryIsAgent;
    return this.#agentProfile(id);
  }
  async init(): Promise<void> {
    await restoreTransportPlugins();
    this.profiles = readProfiles();
    if (this.profiles[0]) await this.connect(this.profiles[0]);
  }
  #scheduleReconnect(profile: ConnectionProfile, generation: number, resume: { task: string | null }): void {
    const fastDelay = reconnectDelayMs(this.#reconnectAttempts, this.#clientTuning);
    let delay: number;
    if (fastDelay !== null) {
      delay = fastDelay;
      this.reconnectPhase = "fast";
    } else {
      const bgDelay = backgroundReconnectDelayMs(this.#clientTuning);
      if (bgDelay === null) {
        this.reconnectPhase = "manual";
        this.reconnectNextAt = null;
        this.#resuming = false;
        this.#rejectUnconfirmedWork();
        this.error = t("session.error.disconnected");
        return;
      }
      // Transitioning from fast retries to low-frequency background polling:
      // surface any unconfirmed sends immediately while continuing to probe.
      if (this.reconnectPhase !== "background") {
        this.#rejectUnconfirmedWork();
      }
      delay = bgDelay;
      this.reconnectPhase = "background";
    }
    this.#resuming = true;
    this.#reconnectAttempts++;
    this.reconnectAttempt = this.#reconnectAttempts;
    this.reconnectNextAt = Date.now() + delay;
    this.#reconnectTimer = window.setTimeout(() => {
      if (generation === this.#generation) void this.connect(profile, resume);
    }, delay);
  }
  reconnectNow(): void {
    if (!this.#lastProfile) return;
    if (this.connected) {
      void this.client?.probeHealth(3_500);
      return;
    }
    this.#reconnectAttempts = 0;
    this.reconnectAttempt = 0;
    this.reconnectNextAt = null;
    void this.connect(this.#lastProfile, { task: this.selected });
  }
  async connect(profile: ConnectionProfile, resume?: { task: string | null }): Promise<boolean> {
    this.#lastProfile = profile;
    const sameProfile = this.connectionProfileId === profile.id;
    const preserveView = Boolean(resume && sameProfile && this.hasConnectedOnce);
    if (!resume) {
      this.#reconnectAttempts = 0;
      this.reconnectAttempt = 0;
      this.reconnectPhase = "idle";
      this.reconnectNextAt = null;
      this.#resuming = false;
      this.#reconnectPendingCatchup = false;
      this.#rejectUnconfirmedWork();
      if (!sameProfile) this.hasConnectedOnce = false;
    } else {
      this.#reconnectPendingCatchup = true;
      this.reconnectNextAt = null;
    }
    const generation = ++this.#generation;
    window.clearTimeout(this.#reconnectTimer);
    this.#reconnectTimer = 0;
    this.#inflight.clear();
    this.client?.close();
    this.client = null;
    // Retries keep the last working policy, but a new profile starts clean.
    this.#retryTuning = resume ? this.#clientTuning : DEFAULT_SETTINGS.tuning;
    this.#usageInflight.clear();
    this.#usageRevisions.clear();
    this.#stopUsageLifecycle();
    if (!preserveView) {
      this.settings = null;
      this.settingsError = "";
      this.providers = [];
      this.modelCatalogs = {};
      this.agentUsage = {};
      this.enabledProtocols = [];
      this.plugins = [];
      clearPreviewPlugins();
      this.pendingLogin = null;
      this.#rows = [];
      this.#ignored.clear();
      this.todoList = null;
      if (!resume) {
        this.clearTask();
        this.miniChat = null;
      }
      this.memory = null;
      this.autonomous = null;
    }
    this.connection = "connecting";
    this.updating = false;
    this.connectionName = profile.label;
    if (!sameProfile) {
      this.taskDraft = this.#createTaskDraft(profile.id);
      this.focusTaskGoal = false;
      this.#taskViews.clear();
      this.#knownTaskIds.clear();
      this.#temporaryTaskIds.clear();
      this.#todoDrafts = new Map();
      this.#clearGitCommitCache();
      this.archiveOpen = false;
    }
    this.connectionProfileId = profile.id;
    this.error = "";
    try {
      const client = await PolarisClient.connect({
        url: profile.ws,
        token: profile.token,
        transport: profile.transport,
        openTimeoutMs: this.#clientTuning.reconnect_open_secs * 1000,
        clientKind: window.__POLARIS_BOOTSTRAP__ ? "desktop_native" : "web",
        onStatus: (_stage, detail) => {
          if (generation === this.#generation)
            this.detail = connectionDetailLabel(detail);
        },
        onEvent: (event) => {
          if (generation === this.#generation) this.handle(event);
        },
        onClose: () => {
          if (generation !== this.#generation || !this.client) return;
          this.generations.clear();
          this.miniChat?.generations.clear();
          this.client = null;
          this.connection = "failed";
          this.#stopUsageLifecycle();
          if (this.#clientTuning.reconnect_attempts <= 0) {
            this.error = t("session.error.disconnected");
          }
          this.#scheduleReconnect(profile, generation, { task: this.selected });
        },
      }, () => this.#clientTuning);
      if (generation !== this.#generation) {
        client.close();
        return false;
      }
      this.#reconnectAttempts = 0;
      this.reconnectAttempt = 0;
      this.reconnectPhase = "idle";
      this.reconnectNextAt = null;
      this.hasConnectedOnce = true;
      this.client = client;
      this.#resuming = false;
      this.connection = "connected";
      this.detail = "";
      this.error = "";
      if (preserveView) {
        this.notice = t("connection.notice.reconnected");
      }
      this.#startUsageLifecycle();
      this.#refreshState();
      if (this.selected) this.#subscribeTask(this.selected);
      if (this.miniChat && this.miniChat.taskId !== this.selected) {
        this.#subscribeMiniChat(this.miniChat);
      }
      for (const work of this.#unconfirmedWork) void this.#transmitWork(client, work);
      return true;
    } catch (error) {
      if (generation === this.#generation) {
        this.connection = "failed";
        if (!preserveView) {
          this.fail(error);
        }
        if (resume) this.#scheduleReconnect(profile, generation, resume);
      }
      return false;
    }
  }
  close(): void {
    this.generations.clear();
    this.recentRuns.clear();
    this.dismissTaskCompletionAlert();
    this.#resuming = false;
    this.reconnectPhase = "idle";
    this.reconnectAttempt = 0;
    this.reconnectNextAt = null;
    this.#rejectUnconfirmedWork();
    ++this.#generation;
    window.clearTimeout(this.#reconnectTimer);
    this.#reconnectTimer = 0;
    this.#inflight.clear();
    this.#usageInflight.clear();
    this.#usageRevisions.clear();
    this.#stopUsageLifecycle();
    this.client?.close();
    this.client = null;
  }
  #coalesce(key: string, run: () => Promise<unknown>): Promise<void> {
    const existing = this.#inflight.get(key);
    if (existing) {
      existing.again = true;
      return existing.promise;
    }
    const generation = this.#generation;
    const entry = { again: false, promise: Promise.resolve() };
    entry.promise = (async () => {
      try {
        do {
          entry.again = false;
          await run();
        } while (entry.again && generation === this.#generation && this.client);
      } finally {
        if (this.#inflight.get(key) === entry) this.#inflight.delete(key);
      }
    })();
    this.#inflight.set(key, entry);
    return entry.promise;
  }
  #refreshState(): void {
    this.#refreshCommand({ type: "list_tasks" });
    this.#refreshCommand({ type: "list_providers" });
    this.#refreshCommand({ type: "list_plugins" });
    this.#refreshCommand({ type: "get_settings" });
    this.#refreshCommand({ type: "get_autonomous_snapshot" });
    if (this.view === "memory") void this.perform(() => this.refreshMemory());
    if (this.view === "todos" && this.projectWorkspace) {
      void this.refreshTodos(this.projectWorkspace);
    }
  }
  #refreshCommand(command: Extract<Command, { type: "list_tasks" | "list_providers" | "list_plugins" | "get_settings" | "get_autonomous_snapshot" }>): void {
    void this.#coalesce(command.type, () => this.request(command)).catch((error) => {
      if (command.type === "get_settings")
        this.settingsError =
          error instanceof Error ? error.message : String(error);
      if (command.type !== "get_autonomous_snapshot") this.fail(error);
    });
  }
  send(command: Command): void {
    void this.request(command).catch((error) => {
      if (command.type === "get_settings")
        this.settingsError =
          error instanceof Error ? error.message : String(error);
      this.fail(error);
    });
  }
  #rejectUnconfirmedWork(error = new ConnectionLost(t("session.error.lostUnconfirmed"))): void {
    for (const work of this.#unconfirmedWork) work.reject(error);
    this.#unconfirmedWork.clear();
  }
  async #transmitWork(client: PolarisClient, work: UnconfirmedWork): Promise<void> {
    try {
      const result = await client.request(work.command);
      if (this.#unconfirmedWork.delete(work)) work.resolve(result);
    } catch (error) {
      if (error instanceof ConnectionLost && (this.#resuming || (this.client && this.client !== client))) return;
      if (this.#unconfirmedWork.delete(work)) work.reject(error);
    }
  }
  async request(command: Command): Promise<ServerEvent> {
    const cardResponse = command.type === "act_on_autonomous_item" && command.request_id != null &&
      (command.action === "reply" || command.action === "accept");
    if (command.type === "start_task" || command.type === "start_project_todo" || command.type === "retry_task" || command.type === "resume_task" || command.type === "send_message" || cardResponse) {
      if (this.updating) throw new Error(t("session.error.updating"));
      if (!this.client && !this.#resuming) throw new Error(t("session.error.connectFirst"));
      return new Promise((resolve, reject) => {
        const work = { command, resolve, reject };
        this.#unconfirmedWork.add(work);
        if (this.client) void this.#transmitWork(this.client, work);
      });
    }
    if (!this.client) throw new Error(t("session.error.connectFirst"));
    const client = this.client;
    const result = await client.request(command);
    if (client !== this.client) return result;
    if (command.type === "set_api_key") {
      delete this.modelCatalogs[command.provider_id];
    } else if (command.type === "delete_task" && result.type === "ok") {
      this.#taskViews.delete(command.task_id);
      this.#knownTaskIds.delete(command.task_id);
      clearTaskChatDrafts(this.connectionProfileId, command.task_id);
    } else if (command.type === "set_primary_model" && result.type === "ok" && this.settings) {
      // A fast submit can precede the settings and providers broadcasts.
      const chosen = this.providers.find((item) => item.profile.id === command.provider_id);
      if (chosen) chosen.profile.default_model = command.model;
      this.settings.primary_provider = command.provider_id;
    }
    return result;
  }
  async refreshModelCatalog(
    provider: ProviderListItem,
    options?: { background?: boolean },
  ): Promise<void> {
    const { id } = provider.profile;
    const key = catalogKey(provider);
    const prev = this.modelCatalogs[id];
    if (prev?.key === key && (prev.status === "loading" || prev.refreshing)) return;
    const generation = this.#generation;
    const revision = ++this.#catalogRevision;
    const keepModels = Boolean(
      options?.background && prev?.key === key && prev.status === "ready" && prev.models.length > 0,
    );
    if (keepModels && prev) {
      this.modelCatalogs[id] = { ...prev, revision, refreshing: true };
    } else {
      this.modelCatalogs[id] = { key, revision, status: "loading", models: [], refreshing: false };
    }
    try {
      const response = await this.request({ type: "list_provider_models", provider_id: id });
      if (generation === this.#generation && this.modelCatalogs[id]?.revision === revision &&
          response.type === "provider_models") {
        const now = Date.now();
        this.modelCatalogs[id] = {
          key,
          revision,
          status: "ready",
          models: response.models,
          updatedAt: now,
          attemptedAt: now,
          refreshing: false,
        };
      }
    } catch (error) {
      if (generation === this.#generation && this.modelCatalogs[id]?.revision === revision) {
        const now = Date.now();
        if (keepModels && prev) {
          this.modelCatalogs[id] = {
            ...prev,
            revision,
            attemptedAt: now,
            refreshing: false,
          };
        } else {
          this.modelCatalogs[id] = {
            key,
            revision,
            status: "failed",
            models: [],
            error: error instanceof Error ? connectionDetailLabel(error.message) : t("session.error.catalogFailed"),
            attemptedAt: now,
            refreshing: false,
          };
        }
      }
    }
  }
  refreshModelCatalogIfStale(
    provider: ProviderListItem,
    ttlMs = MODEL_CATALOG_STALE_MS,
  ): Promise<void> {
    if (!this.connected || !provider.ready) return Promise.resolve();
    const { id } = provider.profile;
    const key = catalogKey(provider);
    if (!isModelCatalogStale(this.modelCatalogs[id], key, Date.now(), ttlMs)) {
      return Promise.resolve();
    }
    return this.refreshModelCatalog(provider, { background: true });
  }
  refreshAllModelCatalogs(options?: { force?: boolean; ttlMs?: number }): void {
    if (!this.connected) return;
    const ttlMs = options?.ttlMs ?? MODEL_CATALOG_STALE_MS;
    for (const provider of this.providers) {
      if (!provider.ready) continue;
      if (options?.force) {
        void this.refreshModelCatalog(provider, { background: true });
      } else {
        void this.refreshModelCatalogIfStale(provider, ttlMs);
      }
    }
  }
  fail(error: unknown): void {
    this.error = connectionDetailLabel(
      error instanceof Error ? error.message : String(error),
    );
    this.notice = "";
  }
  async perform(
    action: () => Promise<unknown>,
    message: string | (() => string) = "",
  ): Promise<boolean> {
    this.error = "";
    this.notice = "";
    try {
      await action();
      this.notice = typeof message === "function" ? message() : message;
      return true;
    } catch (error) {
      this.fail(error);
      return false;
    }
  }
  clearTask(): void {
    if (this.selected !== null) {
      this.#navigationRevision++;
    }
    this.selected = null;
    this.taskMemory = null;
    this.#chatRefresh = null;
    this.#status = "";
    this.goal = "";
    this.taskTitle = null;
    this.initialImages = [];
    this.initialArtifacts = [];
    this.events = [];
    this.agents = [];
    this.generations.clear();
    this.recentRuns.clear();
    this.taskModels = [];
    this.pendingModelSwitch = null;
    this.messages = [];
    this.decisions = [];
    this.progress = {
      steps: 0,
      tokens_used: 0,
      wall_clock_secs: 0,
      pct_used: 0,
    recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
    subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
    };
  }
  openSettings(tab?: SettingsTab): void {
    if (tab) this.settingsTab = tab;
    this.view = "settings";
  }
  newTask(): void {
    this.#navigationRevision++;
    this.archiveOpen = false;
    if (this.selected) {
      this.send({ type: "unsubscribe_task", task_id: this.selected });
    }
    this.clearTask();
    this.view = "tasks";
  }
  openTask(
    id: string,
    message: string | null = null,
    findQuery: string | null = null,
  ): void {
    this.#navigationRevision++;
    this.view = "tasks";
    if (this.selected === id && message && this.sourceMessage === message) {
      this.sourceMessage = null;
      queueMicrotask(() => {
        if (this.selected === id) this.sourceMessage = message;
      });
    } else {
      this.sourceMessage = message;
    }
    this.pendingFindQuery = findQuery?.trim() ? findQuery.trim() : null;
    this.focusTaskGoal = false;
    if (this.miniChat) {
      this.closeMiniChat(undefined, this.miniChat.taskId !== id);
    }
    if (this.selected === id) return;
    if (this.selected)
      this.send({ type: "unsubscribe_task", task_id: this.selected });
    this.clearTask();
    this.selected = id;
    if (this.selectedRoot) this.archiveOpen = Boolean(this.selectedRoot.archived_at);
    this.#subscribeTask(id);
  }
  async searchConversations(params: {
    query: string;
    workspace?: string | null;
    status?: TaskStatus | null;
    archived?: boolean | null;
    limit?: number;
  }): Promise<{
    query: string;
    hits: ConversationSearchHit[];
    total_matches: number;
    elapsed_ms: number;
  }> {
    const response = await this.request({
      type: "search_conversations",
      query: params.query,
      ...(params.workspace ? { workspace: params.workspace } : {}),
      ...(params.status ? { status: params.status } : {}),
      ...(params.archived !== undefined && params.archived !== null
        ? { archived: params.archived }
        : {}),
      ...(params.limit ? { limit: params.limit } : {}),
    });
    if (response.type !== "conversation_search_results") {
      throw new Error("Unexpected search response");
    }
    return {
      query: response.query,
      hits: response.hits,
      total_matches: response.total_matches,
      elapsed_ms: response.elapsed_ms,
    };
  }
  #subscribeTask(id: string): void {
    void this.request({ type: "subscribe_task", task_id: id })
      .catch((error) => {
        if (this.selected === id) this.fail(error);
      });
  }
  markTaskRead(taskId: string, revision: string): void {
    const key = `read:${revision}`;
    if (this.#inflight.has(key) || !this.connected || this.selected !== taskId) return;
    void this.#coalesce(key, async () => {
      const result = await this.request({ type: "mark_task_read", task_id: taskId, revision });
      const row = this.#rows.find((item) => item.id === taskId);
      // An old acknowledgement may arrive after a new turn has finished.
      if (result.type === "ok" && row?.unread?.revision === revision) row.unread = null;
    }).catch((error) => {
      if (!(error instanceof ConnectionLost)) this.fail(error);
    });
  }
  async setTaskMemory(taskId: string, enabled: boolean): Promise<void> {
    const previous = this.taskMemory;
    this.taskMemory = enabled;
    try {
      await this.request({ type: "set_task_memory", task_id: taskId, enabled });
    } catch (error) {
      if (this.selected === taskId) this.taskMemory = previous;
      this.fail(error);
    }
  }
  async setTaskModel(
    taskId: string,
    providerId: string,
    model: string,
    effort: string,
    timing: ModelSwitchTiming,
  ): Promise<boolean> {
    return this.perform(() =>
      this.request({
        type: "set_task_model",
        task_id: taskId,
        provider_id: providerId,
        model,
        effort,
        timing,
      }),
    );
  }
  async setIgnoreCrossServiceSwitchWarning(ignore: boolean): Promise<boolean> {
    const ok = await this.perform(() =>
      this.request({
        type: "set_ignore_cross_service_switch_warning",
        ignore,
      }),
    );
    if (ok && this.settings) {
      this.settings = {
        ...this.settings,
        ignore_cross_service_switch_warning: ignore,
      };
    }
    return ok;
  }
  async refreshTaskChat(task: string): Promise<void> {
    if (this.selected !== task) return;
    if (this.#chatRefresh?.task === task) {
      this.#chatRefresh.again = true;
      return;
    }
    const refresh = { task, again: false };
    this.#chatRefresh = refresh;
    try {
      do {
        refresh.again = false;
        const result = await this.request({
          type: "get_task_chat",
          task_id: task,
          after_seq: this.messages.at(-1)?.seq ?? 0,
          pending: this.messages
            .filter((message) => message.deliveries.some((d) => d.status !== "delivered"))
            .map((message) => message.id),
        });
        if (this.#chatRefresh !== refresh || result.type !== "task_chat") return;
      } while (refresh.again);
    } catch (error) {
      if (this.#chatRefresh === refresh) this.fail(error);
    } finally {
      if (this.#chatRefresh === refresh) this.#chatRefresh = null;
    }
  }
  // Use the pending list itself to reject stale replies, even when the
  // reader left this workspace and returned before a response arrived.
  async refreshTodos(workspace: string): Promise<void> {
    if (workspace !== this.projectWorkspace) return;
    if (!this.client || !workspace) {
      this.todoList = null;
      return;
    }
    const todos = this.todoList?.workspace === workspace ? this.todoList.todos : [];
    const pending = { workspace, todos, loading: true, error: "" };
    this.todoList = pending;
    try {
      const result = await this.request({ type: "list_project_todos", workspace });
      if (this.todoList === pending && result.type === "project_todos") {
        this.todoList = { workspace, todos: result.todos, loading: false, error: "" };
      }
    } catch (error) {
      if (this.todoList === pending) {
        this.todoList = { workspace, todos, loading: false, error: String(error) };
      }
    }
  }
  async refreshMemory(more = false): Promise<void> {
    if (!this.memoryHistoryRows) this.memoryHistoryRows = this.memoryPageRows();
    if (more) this.memoryHistoryRows += this.memoryPageRows();
    await this.#coalesce("get_memories", () =>
      this.request({
        type: "get_memories",
        history_limit: this.memoryHistoryRows,
        workspace: null,
      }),
    );
  }
  async saveSettings(settings: AppSettings): Promise<void> {
    const client = this.client;
    const newlyEnabled = Boolean(settings.autonomous.enabled && !this.settings?.autonomous.enabled);
    await this.request({ type: "save_settings", ...settings });
    // The editor reads the confirmed value before the refresh broadcast.
    if (client === this.client) {
      this.settings = settings;
      if (newlyEnabled) this.#requestNotificationPermissionLazily();
      this.#refreshCommand({ type: "get_autonomous_snapshot" });
    }
  }
  async loadBehaviorProfiles(workspace?: string | null): Promise<BehaviorProfileSnapshot | null> {
    if (!this.connected) return null;
    this.behaviorProfilesLoading = true;
    this.behaviorProfilesError = "";
    try {
      const res = await this.request({
        type: "get_model_behavior_profiles",
        ...(workspace ? { workspace } : {}),
      });
      if (res.type === "model_behavior_profiles") {
        this.behaviorProfiles = res.snapshot;
        return res.snapshot;
      }
      return this.behaviorProfiles;
    } catch (error) {
      this.behaviorProfilesError = error instanceof Error ? error.message : String(error);
      return null;
    } finally {
      this.behaviorProfilesLoading = false;
    }
  }
  async applyProfileCalibration(
    scope: ProfileScopeKey,
    overrides: ExecutionKnobOverrides,
    reason: string,
  ): Promise<CalibrationRevision | null> {
    this.behaviorProfilesError = "";
    const res = await this.request({
      type: "apply_profile_calibration",
      scope,
      overrides,
      reason,
    });
    if (res.type === "profile_calibration_updated") {
      this.behaviorProfiles = res.snapshot;
      this.#refreshCommand({ type: "get_settings" });
      return res.revision;
    }
    return null;
  }
  async rollbackProfileCalibration(
    revisionId: string,
    reason?: string,
  ): Promise<CalibrationRevision | null> {
    this.behaviorProfilesError = "";
    const res = await this.request({
      type: "rollback_profile_calibration",
      revision_id: revisionId,
      ...(reason ? { reason } : {}),
    });
    if (res.type === "profile_calibration_updated") {
      this.behaviorProfiles = res.snapshot;
      this.#refreshCommand({ type: "get_settings" });
      return res.revision;
    }
    return null;
  }
  refreshNotificationStatus(): BrowserNotificationSupport {
    const status = readNotificationSupport();
    this.notificationStatus = status;
    return status;
  }
  async requestNotificationPermission(): Promise<BrowserNotificationSupport> {
    const current = this.refreshNotificationStatus();
    if (current !== "default") return current;
    this.#notificationPermissionRequested = true;
    try {
      await Notification.requestPermission();
    } catch {
      // Ignore environments that reject permission prompts.
    }
    return this.refreshNotificationStatus();
  }
  #requestNotificationPermissionLazily(): void {
    if (this.#notificationPermissionRequested) return;
    this.#notificationPermissionRequested = true;
    try {
      if (this.refreshNotificationStatus() === "default") {
        void Notification.requestPermission()
          .then(() => this.refreshNotificationStatus())
          .catch(() => {});
      }
    } catch {
      // Ignore unsupported notification environments.
    }
  }
  #seenAutonomousStorageKey(profileId: string): string {
    return `polaris.autonomous.seen/${encodeURIComponent(profileId)}`;
  }
  #ensureSeenAutonomousLoaded(): void {
    const profileId = this.connectionProfileId;
    if (!profileId || this.#seenAutonomousProfile === profileId) return;
    this.#seenAutonomousProfile = profileId;
    this.#seenAutonomousIds = new Set();
    this.#seenAutonomousSeeded = false;
    try {
      const raw = localStorage.getItem(this.#seenAutonomousStorageKey(profileId));
      if (raw !== null) {
        const parsed: unknown = JSON.parse(raw);
        if (Array.isArray(parsed)) {
          for (const entry of parsed) {
            if (typeof entry === "string" && entry) this.#seenAutonomousIds.add(entry);
          }
          this.#seenAutonomousSeeded = true;
        }
      }
    } catch {
      // Storage is optional.
    }
  }
  #saveSeenAutonomousIds(): void {
    const profileId = this.#seenAutonomousProfile || this.connectionProfileId;
    if (!profileId) return;
    this.#seenAutonomousProfile = profileId;
    this.#seenAutonomousSeeded = true;
    try {
      const list = [...this.#seenAutonomousIds].slice(-200);
      localStorage.setItem(this.#seenAutonomousStorageKey(profileId), JSON.stringify(list));
    } catch {
      // Storage is optional.
    }
  }
  #markAutonomousIdsSeen(ids: Iterable<string>): void {
    this.#ensureSeenAutonomousLoaded();
    let changed = false;
    for (const id of ids) {
      if (id && !this.#seenAutonomousIds.has(id)) {
        this.#seenAutonomousIds.add(id);
        changed = true;
      }
    }
    if (changed || !this.#seenAutonomousSeeded) {
      this.#saveSeenAutonomousIds();
    }
  }
  #shouldShowInAppBanner(isCatchup: boolean): boolean {
    if (isCatchup) return true;
    if (this.view !== "tasks" || this.selected !== null) return true;
    if (this.autonomous?.settings.launchpad_style === "tray") return true;
    if (typeof document !== "undefined" && document.hidden) return true;
    return false;
  }
  #reconcileAutonomousSnapshot(snapshot: AutonomousSnapshot): void {
    this.#ensureSeenAutonomousLoaded();
    const active = snapshot.items.filter((item) => item.status === "active");
    if (
      this.autonomousAlert?.itemId &&
      !active.some((item) => item.id === this.autonomousAlert?.itemId)
    ) {
      this.autonomousAlert = null;
    }
    const unread = active.filter((item) => item.unread);
    const isReconnect = this.#reconnectPendingCatchup;
    this.#reconnectPendingCatchup = false;

    const unseenUnread = unread.filter((item) => !this.#seenAutonomousIds.has(item.id));
    const shouldCatchup = (this.#seenAutonomousSeeded || isReconnect) && unseenUnread.length > 0;

    if (shouldCatchup) {
      const first = unseenUnread[0];
      if (this.#shouldShowInAppBanner(true)) {
        this.autonomousAlert = unseenUnread.length === 1
          ? {
              id: first.id,
              kind: "catchup",
              count: 1,
              itemId: first.id,
              itemKind: first.kind,
              title: first.title || t("autonomous.alert.title"),
              summary: first.summary || t("autonomous.alert.ready"),
            }
          : {
              id: `catchup:${first.id}:${unseenUnread.length}`,
              kind: "catchup",
              count: unseenUnread.length,
              itemId: first.id,
              itemKind: first.kind,
              title: t("autonomous.alert.catchupTitle", { count: unseenUnread.length }),
              summary: unseenUnread.slice(0, 2).map((item) => item.title).filter(Boolean).join(" · ")
                || t("autonomous.alert.ready"),
            };
      }
      if (isReconnect && unseenUnread.length > 0) {
        const title = unseenUnread.length === 1
          ? (first.title || t("autonomous.alert.title"))
          : t("autonomous.alert.catchupTitle", { count: unseenUnread.length });
        const body = unseenUnread.length === 1
          ? (first.summary || t("autonomous.alert.ready"))
          : (unseenUnread.slice(0, 2).map((item) => item.title).filter(Boolean).join(" · ")
              || t("autonomous.alert.ready"));
        this.#showBrowserNotification(title, body, first.id);
      }
    }

    this.#markAutonomousIdsSeen(active.map((item) => item.id));
  }
  dismissAutonomousAlert(): void {
    this.autonomousAlert = null;
  }
  openAutonomousItem(itemId?: string | null): void {
    this.#navigationRevision++;
    this.autonomousAlert = null;
    this.view = "tasks";
    this.archiveOpen = false;
    if (this.selected !== null) {
      this.newTask();
    }
    this.pendingAutonomousModalItemId = itemId ?? null;
    if (itemId && !this.autonomous?.items.some((item) => item.id === itemId && item.status === "active")) {
      this.#refreshCommand({ type: "get_autonomous_snapshot" });
    }
  }
  handleForegroundResume(): void {
    this.refreshNotificationStatus();
    if (this.connected && this.client) {
      const client = this.client;
      void client.probeHealth(3_500).then((healthy) => {
        if (healthy && this.client === client) {
          this.#refreshCommand({ type: "get_autonomous_snapshot" });
          this.#refreshCommand({ type: "list_tasks" });
        }
      });
      return;
    }
    if (this.#lastProfile && this.connection !== "connecting") {
      this.reconnectNow();
    }
  }
  dismissTaskCompletionAlert(): void {
    if (this.#taskAlertTimer) {
      window.clearTimeout(this.#taskAlertTimer);
      this.#taskAlertTimer = 0;
    }
    this.#taskAlertPaused = false;
    this.taskCompletionAlert = null;
  }
  pauseTaskCompletionAlert(paused: boolean): void {
    this.#taskAlertPaused = paused;
    if (paused) {
      if (this.#taskAlertTimer) {
        window.clearTimeout(this.#taskAlertTimer);
        this.#taskAlertTimer = 0;
      }
      return;
    }
    if (this.taskCompletionAlert) {
      this.#scheduleTaskAlertDismiss(this.taskCompletionAlert.id, 3500);
    }
  }
  #scheduleTaskAlertDismiss(alertId: string, delayMs = 8000): void {
    if (this.#taskAlertTimer) {
      window.clearTimeout(this.#taskAlertTimer);
      this.#taskAlertTimer = 0;
    }
    if (this.#taskAlertPaused || typeof window === "undefined") return;
    this.#taskAlertTimer = window.setTimeout(() => {
      this.#taskAlertTimer = 0;
      if (this.taskCompletionAlert?.id === alertId && !this.#taskAlertPaused) {
        this.taskCompletionAlert = null;
      }
    }, delayMs);
  }
  openCompletedTask(taskId: string): void {
    this.dismissTaskCompletionAlert();
    if (!taskId) return;
    this.archiveOpen = false;
    this.view = "tasks";
    this.openTask(taskId);
  }
  #showBrowserNotification(
    title: string,
    body: string,
    target?: string | { itemId?: string; taskId?: string; bounceDock?: boolean },
  ): void {
    const resolved = typeof target === "string" ? { itemId: target } : (target ?? {});
    const { itemId, taskId, bounceDock = false } = resolved;
    try {
      if (typeof window !== "undefined" && typeof window.__POLARIS_DESKTOP_NOTIFY__ === "function") {
        window.__POLARIS_DESKTOP_NOTIFY__({
          title,
          body,
          taskId: taskId ?? null,
          itemId: itemId ?? null,
          bounceDock,
        });
        return;
      }
      if (this.refreshNotificationStatus() !== "granted") {
        return;
      }
      const tag = taskId
        ? `polaris-task-${taskId}`
        : itemId
          ? `polaris-autonomous-${itemId}`
          : "polaris-autonomous";
      const sw = typeof navigator !== "undefined" ? navigator.serviceWorker : undefined;
      if (sw && typeof sw.getRegistration === "function") {
        void sw.getRegistration().then((reg) => {
          if (reg?.active && typeof reg.showNotification === "function") {
            return reg.showNotification(title, {
              body,
              tag,
              data: { itemId: itemId ?? null, taskId: taskId ?? null },
            });
          }
          this.#showWindowNotification(title, body, tag, { itemId, taskId });
        }).catch(() => {
          this.#showWindowNotification(title, body, tag, { itemId, taskId });
        });
        return;
      }
      this.#showWindowNotification(title, body, tag, { itemId, taskId });
    } catch {
      // Gracefully ignore unsupported browser or WebView notification APIs.
    }
  }
  #showWindowNotification(
    title: string,
    body: string,
    tag: string,
    target: { itemId?: string; taskId?: string },
  ): void {
    try {
      const notification = new Notification(title, { body, tag });
      notification.onclick = () => {
        try {
          window.focus();
        } catch {
          // Ignore focus restrictions.
        }
        if (target.taskId) {
          this.openCompletedTask(target.taskId);
        } else {
          this.openAutonomousItem(target.itemId);
        }
        notification.close();
      };
    } catch {
      // Ignore environments where direct Notification constructor is restricted.
    }
  }
  #notifyTaskCompleted(alertId: string, payload: unknown): void {
    const record = payload && typeof payload === "object" ? (payload as Record<string, unknown>) : null;
    const rawStatus = typeof record?.status === "string" ? record.status : "";
    if (!isTerminalTaskStatus(rawStatus)) return;
    if (record?.is_autonomous === true) return;

    const taskId = typeof record?.task_id === "string" ? record.task_id : "";
    const row = taskId ? this.tasks.find((item) => item.id === taskId) : undefined;
    const payloadTitle = typeof record?.title === "string" ? record.title.trim() : "";
    const resolvedTitle =
      payloadTitle ||
      (row ? taskDisplayTitle(row) : "") ||
      t("taskNotify.alert.untitled");

    const windowActive =
      typeof document === "undefined"
        ? true
        : !document.hidden && (typeof document.hasFocus !== "function" || document.hasFocus());
    const viewingSameTask =
      Boolean(taskId) && windowActive && this.view === "tasks" && this.selected === taskId;

    if (!shouldNotifyTaskCompletion(this.taskNotifications, { viewingSameTask, windowActive })) {
      return;
    }

    const id = alertId || `${taskId}:${rawStatus}:${Date.now()}`;
    this.taskCompletionAlert = {
      id,
      taskId,
      status: rawStatus,
      title: resolvedTitle,
    };
    this.#scheduleTaskAlertDismiss(id);

    this.taskNotifications.play(rawStatus === "succeeded" ? "succeeded" : "failed");

    if (!windowActive || this.taskNotifications.policy === "always") {
      const heading = t("session.notice.taskStatus", { status: taskStatusLabel(rawStatus) });
      this.#showBrowserNotification(heading, resolvedTitle, {
        taskId: taskId || undefined,
        bounceDock: this.taskNotifications.dockBounce,
      });
    }
  }
  #notifyAutonomousItemReady(payload: unknown): void {
    const record = payload && typeof payload === "object" ? (payload as Record<string, unknown>) : null;
    const title = typeof record?.title === "string" && record.title.trim()
      ? record.title.trim()
      : t("autonomous.alert.title");
    const body = typeof record?.summary === "string" && record.summary.trim()
      ? record.summary.trim()
      : t("autonomous.alert.ready");
    const itemId = typeof record?.item_id === "string"
      ? record.item_id
      : typeof record?.id === "string"
        ? record.id
        : undefined;
    const rawKind = record?.kind;
    const itemKind: AutonomousItem["kind"] | undefined =
      rawKind === "ask" || rawKind === "preview" || rawKind === "topic" || rawKind === "done"
        ? rawKind
        : undefined;

    if (itemId) {
      this.#markAutonomousIdsSeen([itemId]);
    }
    if (this.#shouldShowInAppBanner(false)) {
      this.autonomousAlert = {
        id: itemId ?? crypto.randomUUID(),
        kind: "arrival",
        count: 1,
        itemId,
        itemKind,
        title,
        summary: body,
      };
    }
    this.#showBrowserNotification(title, body, itemId);
  }
  async refreshAutonomous(): Promise<void> {
    await this.#coalesce("get_autonomous_snapshot", () =>
      this.request({ type: "get_autonomous_snapshot" }),
    );
  }
  async startAutonomousOnboarding(initialMessage?: string): Promise<string | null> {
    try {
      const workspace = this.projectWorkspace.trim();
      const message = initialMessage?.trim();
      const result = await this.request({
        type: "start_autonomous_onboarding",
        request_id: crypto.randomUUID(),
        ...(workspace ? { workspace } : {}),
        ...(message ? { initial_message: message } : {}),
      });
      void this.refreshAutonomous().catch(() => {});
      return result.type === "task_started" ? result.task_id : null;
    } catch (error) {
      this.fail(error);
      return null;
    }
  }
  async dismissAutonomousOnboarding(): Promise<boolean> {
    try {
      await this.request({ type: "dismiss_autonomous_onboarding" });
      if (this.autonomous) {
        this.autonomous = {
          ...this.autonomous,
          needs_onboarding: false,
          settings: { ...this.autonomous.settings, onboarding_dismissed: true },
        };
      }
      if (this.settings) {
        this.settings = {
          ...this.settings,
          autonomous: { ...this.settings.autonomous, onboarding_dismissed: true },
        };
      }
      void this.refreshAutonomous().catch(() => {});
      return true;
    } catch (error) {
      this.fail(error);
      return false;
    }
  }
  async retryPendingIntegrations(taskIds: string[] = []): Promise<{ queued: string[] } | { error: string }> {
    try {
      const result = await this.request({
        type: "retry_pending_integrations",
        task_ids: taskIds,
      });
      void this.refreshAutonomous().catch(() => {});
      return {
        queued: result.type === "pending_integrations_queued" ? result.task_ids : [],
      };
    } catch (error) {
      return { error: connectionDetailLabel(error instanceof Error ? error.message : String(error)) };
    }
  }
  async setAutonomousLaunchpadStyle(style: AutonomousLaunchpadStyle): Promise<boolean> {
    const prevAutonomous = this.autonomous;
    const prevSettings = this.settings;
    if (this.autonomous) {
      this.autonomous = {
        ...this.autonomous,
        settings: { ...this.autonomous.settings, launchpad_style: style },
      };
    }
    if (this.settings) {
      this.settings = {
        ...this.settings,
        autonomous: { ...this.settings.autonomous, launchpad_style: style },
      };
    }
    try {
      await this.request({ type: "set_autonomous_launchpad_style", style });
      return true;
    } catch (error) {
      if (prevAutonomous) this.autonomous = prevAutonomous;
      if (prevSettings) this.settings = prevSettings;
      this.fail(error);
      return false;
    }
  }
  async actOnAutonomousItem(
    id: string,
    action: AutonomousFeedbackKind,
    note?: string,
    requestId?: string,
  ): Promise<{ taskId: string | null } | { error: string }> {
    try {
      const result = await this.request({
        type: "act_on_autonomous_item",
        id,
        action,
        ...(note !== undefined ? { note } : {}),
        ...(requestId !== undefined ? { request_id: requestId } : {}),
      });
      if (this.autonomous) {
        if (result.type === "autonomous_item_updated") {
          const updated = result.item;
          const idx = this.autonomous.items.findIndex((item) => item.id === updated.id);
          const nextItems = idx >= 0
            ? this.autonomous.items.map((item, i) => (i === idx ? updated : item))
            : [updated, ...this.autonomous.items];
          this.autonomous = { ...this.autonomous, items: nextItems };
          if (
            this.autonomousAlert?.itemId === updated.id &&
            (updated.status !== "active" || !updated.unread)
          ) {
            this.autonomousAlert = null;
          }
        } else if (action === "open") {
          this.autonomous = {
            ...this.autonomous,
            items: this.autonomous.items.map((item) =>
              item.id === id ? { ...item, unread: false } : item,
            ),
          };
          if (this.autonomousAlert?.itemId === id) {
            this.autonomousAlert = null;
          }
        } else if (result.type === "task_started") {
          this.autonomous = {
            ...this.autonomous,
            items: this.autonomous.items.filter((item) => item.id !== id),
          };
          if (this.autonomousAlert?.itemId === id) {
            this.autonomousAlert = null;
          }
        }
      }
      void this.refreshAutonomous().catch(() => {});
      return { taskId: result.type === "task_started" ? result.task_id : null };
    } catch (error) {
      return { error: connectionDetailLabel(error instanceof Error ? error.message : String(error)) };
    }
  }
  async resolveAutonomousItem(
    id: string,
    params: {
      reason: string;
      evidence?: string;
      commit_sha?: string;
      superseded_by_task_id?: string;
    },
  ): Promise<{ item: AutonomousItem | null } | { error: string }> {
    try {
      const result = await this.request({
        type: "resolve_autonomous_item",
        id,
        reason: params.reason,
        ...(params.evidence !== undefined ? { evidence: params.evidence } : {}),
        ...(params.commit_sha !== undefined ? { commit_sha: params.commit_sha } : {}),
        ...(params.superseded_by_task_id !== undefined
          ? { superseded_by_task_id: params.superseded_by_task_id }
          : {}),
      });
      let updated: AutonomousItem | null = null;
      if (result.type === "autonomous_item_updated") {
        updated = result.item;
        if (this.autonomous) {
          const idx = this.autonomous.items.findIndex((item) => item.id === updated!.id);
          const nextItems = idx >= 0
            ? this.autonomous.items.map((item, i) => (i === idx ? updated! : item))
            : this.autonomous.items;
          this.autonomous = { ...this.autonomous, items: nextItems };
        }
        if (
          this.autonomousAlert?.itemId === updated.id &&
          (updated.status !== "active" || !updated.unread)
        ) {
          this.autonomousAlert = null;
        }
      }
      void this.refreshAutonomous().catch(() => {});
      return { item: updated };
    } catch (error) {
      return { error: connectionDetailLabel(error instanceof Error ? error.message : String(error)) };
    }
  }
  #subscribeMiniChat(state: MiniChatState): void {
    void this.request({ type: "subscribe_task", task_id: state.taskId })
      .then((event) => {
        if (this.miniChat === state && event.type !== "task_snapshot") {
          state.loading = false;
        }
      })
      .catch((error) => {
        if (this.miniChat === state) {
          state.loading = false;
          state.error = connectionDetailLabel(error instanceof Error ? error.message : String(error));
        }
      });
  }
  openMiniChat(taskId: string): void {
    untrack(() => {
      if (this.miniChat?.taskId === taskId) return;
      if (this.miniChat) this.closeMiniChat();
      const state = new MiniChatState(taskId);
      this.miniChat = state;
      this.#subscribeMiniChat(state);
    });
  }
  closeMiniChat(taskId?: string, unsubscribe = true): void {
    untrack(() => {
      const current = this.miniChat;
      if (!current || (taskId && current.taskId !== taskId)) return;
      this.miniChat = null;
      if (unsubscribe && this.selected !== current.taskId && this.connected) {
        this.send({ type: "unsubscribe_task", task_id: current.taskId });
      }
    });
  }
  async sendMiniChatMessage(taskId: string, content: string): Promise<boolean> {
    const trimmed = content.trim();
    if (!trimmed || !this.connected || this.updating) return false;
    const current = this.miniChat?.taskId === taskId ? this.miniChat : null;
    const assistant = current ? rootAssistant(current.agents) : undefined;
    if (current) {
      current.sending = true;
      current.error = "";
    }
    try {
      await this.request({
        type: "send_message",
        task_id: taskId,
        message_id: crypto.randomUUID(),
        content: trimmed,
        recipients: assistant ? [assistant.id] : [],
        broadcast: false,
        confirmation: null,
      });
      return true;
    } catch (error) {
      const msg = connectionDetailLabel(error instanceof Error ? error.message : String(error));
      if (current) current.error = msg;
      else this.fail(error);
      return false;
    } finally {
      if (current) current.sending = false;
    }
  }
  #isTerminalTaskStatus(status: string): boolean {
    return (
      status === "succeeded" ||
      status === "failed" ||
      status === "aborted" ||
      status === "halted"
    );
  }
  #startUsageLifecycle(): void {
    this.#stopUsageLifecycle();
    this.usageNow = Date.now();
    this.#usageClockTimer = window.setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState !== "visible") {
        return;
      }
      this.usageNow = Date.now();
      if (this.connected) {
        this.refreshAllAgentUsage({ ttlMs: AGENT_USAGE_POLL_MS });
      }
    }, 30_000);
    if (typeof document !== "undefined") {
      this.#usageVisibilityHandler = () => {
        if (document.visibilityState !== "visible") return;
        this.usageNow = Date.now();
        if (this.connected) {
          this.refreshAllAgentUsage({ ttlMs: AGENT_USAGE_STALE_MS });
          this.refreshAllModelCatalogs();
        }
      };
      document.addEventListener("visibilitychange", this.#usageVisibilityHandler);
    }
  }
  #stopUsageLifecycle(): void {
    window.clearInterval(this.#usageClockTimer);
    this.#usageClockTimer = 0;
    window.clearTimeout(this.#usageTaskTimer);
    this.#usageTaskTimer = 0;
    if (this.#usageVisibilityHandler && typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", this.#usageVisibilityHandler);
    }
    this.#usageVisibilityHandler = null;
  }
  #scheduleAgentUsageRefresh(delayMs = 300): void {
    if (!this.connected) return;
    window.clearTimeout(this.#usageTaskTimer);
    const generation = this.#generation;
    this.#usageTaskTimer = window.setTimeout(() => {
      this.#usageTaskTimer = 0;
      if (generation !== this.#generation || !this.connected) return;
      this.refreshAllAgentUsage({ force: true });
    }, delayMs);
  }
  #readyAgentProviders(): ProviderListItem[] {
    return this.providers.filter(
      (provider) => provider.ready && this.supportsAgentUsage(provider.profile.protocol),
    );
  }
  #syncAgentUsage(): void {
    const readyAgents = this.#readyAgentProviders();
    const readyIds = new Set(readyAgents.map((provider) => provider.profile.id));
    for (const id of Object.keys(this.agentUsage)) {
      if (!readyIds.has(id)) {
        delete this.agentUsage[id];
        this.#usageInflight.delete(id);
        this.#usageRevisions.delete(id);
      }
    }
    for (const provider of readyAgents) {
      const { id } = provider.profile;
      if (!this.agentUsage[id] || this.agentUsage[id].status === "idle") {
        void this.refreshAgentUsage(id);
      }
    }
  }
  refreshAgentUsageIfStale(
    providerId: string,
    ttlMs = AGENT_USAGE_STALE_MS,
  ): Promise<void> {
    if (!this.connected) return Promise.resolve();
    const provider = this.providers.find(
      (item) =>
        item.profile.id === providerId &&
        item.ready &&
        this.supportsAgentUsage(item.profile.protocol),
    );
    if (!provider) return Promise.resolve();
    if (!isAgentUsageStale(this.agentUsage[providerId], Date.now(), ttlMs)) {
      return Promise.resolve();
    }
    return this.refreshAgentUsage(providerId);
  }
  refreshAllAgentUsage(options?: { force?: boolean; ttlMs?: number }): void {
    if (!this.connected) return;
    const ttlMs = options?.ttlMs ?? AGENT_USAGE_STALE_MS;
    for (const provider of this.#readyAgentProviders()) {
      const { id } = provider.profile;
      if (options?.force) {
        void this.refreshAgentUsage(id);
      } else {
        void this.refreshAgentUsageIfStale(id, ttlMs);
      }
    }
  }
  refreshAgentUsage(providerId: string): Promise<void> {
    const provider = this.providers.find((item) => item.profile.id === providerId);
    if (provider && !this.supportsAgentUsage(provider.profile.protocol)) {
      return Promise.resolve();
    }
    const existing = this.#usageInflight.get(providerId);
    if (existing) return existing;
    const generation = this.#generation;
    const revision = ++this.#usageRevision;
    this.#usageRevisions.set(providerId, revision);
    const prev = this.agentUsage[providerId];
    this.agentUsage[providerId] = {
      status: "loading",
      groups: prev?.groups ?? [],
      updatedAt: prev?.updatedAt,
      attemptedAt: prev?.attemptedAt,
    };
    const promise = (async () => {
      try {
        const result = await this.request({
          type: "get_agent_usage",
          provider_id: providerId,
        });
        if (
          generation !== this.#generation ||
          this.#usageRevisions.get(providerId) !== revision
        ) {
          return;
        }
        if (result.type !== "agent_usage" || result.provider_id !== providerId) {
          throw new Error(t("usage.error.unconfirmed"));
        }
        const groups = result.groups.filter((group) => group.buckets.length > 0);
        const now = Date.now();
        this.usageNow = now;
        this.agentUsage[providerId] = {
          status: "ready",
          groups,
          updatedAt: now,
          attemptedAt: now,
        };
      } catch (error) {
        if (
          generation !== this.#generation ||
          this.#usageRevisions.get(providerId) !== revision
        ) {
          return;
        }
        this.agentUsage[providerId] = {
          status: "failed",
          groups: prev?.groups ?? [],
          error:
            error instanceof Error
              ? connectionDetailLabel(error.message)
              : t("usage.error.loadFailed"),
          updatedAt: prev?.updatedAt,
          attemptedAt: Date.now(),
        };
      } finally {
        if (this.#usageRevisions.get(providerId) === revision) {
          this.#usageInflight.delete(providerId);
        }
      }
    })();
    this.#usageInflight.set(providerId, promise);
    return promise;
  }
  usageGroupForModel(
    providerId: string,
    modelName: string,
    modelId?: string,
  ): AgentUsageGroup | undefined {
    const groups = this.agentUsage[providerId]?.groups;
    if (!groups?.length) return undefined;
    const stripParens = (value: string): string =>
      value.replace(/\s*\([^)]*\)/g, "").trim().toLowerCase();
    const normalize = (value: string): string =>
      stripParens(value).replace(/[-_]+/g, " ").replace(/\s+/g, " ");
    const rawCandidates = [modelName, modelId]
      .filter((value): value is string => Boolean(value?.trim()))
      .map(stripParens);
    const normCandidates = rawCandidates.map(normalize);

    for (const group of groups) {
      const models = group.models?.map(stripParens).filter(Boolean) ?? [];
      const normModels = models.map(normalize);
      if (
        models.some((entry) => rawCandidates.some((cand) => entry === cand)) ||
        normModels.some((entry) => normCandidates.some((cand) => entry === cand))
      ) {
        return group;
      }
    }
    for (const group of groups) {
      const models = group.models?.map(stripParens).filter(Boolean) ?? [];
      const normModels = models.map(normalize);
      if (
        models.some((entry) =>
          rawCandidates.some((cand) => cand.startsWith(entry) || entry.startsWith(cand)),
        ) ||
        normModels.some((entry) =>
          normCandidates.some((cand) => cand.startsWith(entry) || entry.startsWith(cand)),
        )
      ) {
        return group;
      }
    }
    const tokenize = (value: string): string[] =>
      normalize(value)
        .split(/[^a-z0-9]+/)
        .filter((token) => token.length >= 3 && !/^\d+$/.test(token));
    const candidateTokens = Array.from(new Set(normCandidates.flatMap(tokenize)));
    if (candidateTokens.length > 0) {
      let bestGroup: AgentUsageGroup | undefined;
      let bestScore = 0;
      for (const group of groups) {
        const groupTokens = new Set(tokenize(group.name));
        let score = 0;
        for (const token of candidateTokens) {
          if (groupTokens.has(token)) score += 2;
          else if (group.name.toLowerCase().includes(token)) score += 1;
        }
        if (score > bestScore) {
          bestScore = score;
          bestGroup = group;
        }
      }
      if (bestGroup) return bestGroup;
    }
    if (groups.length === 1) return groups[0];
    return undefined;
  }
  async login(
    protocol: string,
    providerId: string | null = null,
    mode?: AccountLoginMode,
  ): Promise<void> {
    await this.perform(async () => {
      const command: Extract<Command, { type: "begin_account_login" }> = mode
        ? { type: "begin_account_login", protocol, provider_id: providerId, mode }
        : { type: "begin_account_login", protocol, provider_id: providerId };
      const result = await this.request(command);
      if (result.type === "account_login_started") {
        this.pendingLogin = {
          protocol,
          url: result.url,
          needs_code: result.needs_code,
          detected_email: result.detected_email,
        };
        if (result.url && !result.needs_code) openExternal(result.url);
      }
    });
  }
  async submitLoginCode(code: string): Promise<boolean> {
    const trimmed = code.trim();
    if (!trimmed) return false;
    return this.perform(async () => {
      await this.request({
        type: "submit_account_login_code",
        code: trimmed,
      });
    });
  }
  async cancelLogin(): Promise<void> {
    await this.perform(async () => {
      await this.request({ type: "cancel_account_login" });
      this.pendingLogin = null;
    });
  }
  handle(event: ServerEvent): void {
    switch (event.type) {
      case "hello_accepted":
        break;
      case "refresh_state":
      case "update_status":
        if (event.type === "refresh_state") {
          for (const catalog of Object.values(this.modelCatalogs)) {
            catalog.updatedAt = undefined;
            catalog.attemptedAt = undefined;
          }
          this.#refreshState();
          if (this.selected) this.#subscribeTask(this.selected);
          if (this.miniChat && this.miniChat.taskId !== this.selected) {
            this.#subscribeMiniChat(this.miniChat);
          }
        }
        this.updating = event.updating;
        if (event.updating) this.#rejectUnconfirmedWork(new Error(t("session.error.updatingUnconfirmed")));
        break;
      case "hello_rejected":
        this.connection = "failed";
        this.fail(event.reason);
        break;
      case "err":
        this.fail(event.message);
        break;
      case "task_list": {
        // A deep link may subscribe before the first task list arrives.
        // Later metadata changes must not switch views underneath the reader.
        const linked = this.selected && !this.selectedRoot;
        const previous = this.#rows;
        this.#rows = event.tasks;
        const selectedRow = this.selected ? event.tasks.find((row) => row.id === this.selected) : undefined;
        if (selectedRow && selectedRow.title !== null) this.taskTitle = selectedRow.title;
        if (linked && this.selectedRoot?.archived_at) this.archiveOpen = true;
        this.#restoreIgnored(event.tasks);
        // Only a complete server list can confirm deletion. A reconnect can
        // temporarily empty #rows, and archived conversations still exist.
        const ids = new Set(event.tasks.map((task) => task.id));
        const pruned = !previous.length || previous.some((row) => !ids.has(row.id));
        if (pruned) this.#pruneStoredTools(ids);
        const previousIds = this.#knownTaskIds;
        const temporary = temporaryTaskIds(event.tasks);
        if (pruned || [...temporary].some((id) => !this.#temporaryTaskIds.has(id))) {
          pruneChatDrafts(this.connectionProfileId, ids, temporary);
        }
        this.#knownTaskIds = ids;
        this.#temporaryTaskIds = temporary;
        for (const [id, view] of this.#taskViews) {
          if (!ids.has(id)) {
            this.#taskViews.delete(id);
          } else if (!previousIds.has(id) && !temporary.has(id)) {
            for (const [channel, draft] of view.drafts) {
              draft.attachStorage(readChatDraft(this.connectionProfileId, id, channel));
            }
          }
        }
        if (this.selected && !ids.has(this.selected)) {
          this.send({ type: "unsubscribe_task", task_id: this.selected });
          this.clearTask();
        }
        break;
      }
      case "provider_list":
        this.providers = event.providers;
        const connected = event.providers.filter((provider) => provider.ready);
        for (const id of Object.keys(this.modelCatalogs)) {
          if (!connected.some((provider) => provider.profile.id === id)) delete this.modelCatalogs[id];
        }
        for (const provider of connected) {
          const { id } = provider.profile;
          if (this.modelCatalogs[id]?.key !== catalogKey(provider)) {
            void this.refreshModelCatalog(provider);
          } else {
            void this.refreshModelCatalogIfStale(provider);
          }
        }
        this.#syncAgentUsage();
        this.enabledProtocols = event.protocols;
        this.pendingLogin = event.pending_login;
        break;
      case "settings":
        if (this.settings && this.settings.default_workspace !== event.settings.default_workspace) {
          this.#workspaceChoice = null;
        }
        this.settings = event.settings;
        this.settingsError = "";
        break;
      case "model_behavior_profiles":
        this.behaviorProfiles = event.snapshot;
        this.behaviorProfilesError = "";
        break;
      case "profile_calibration_updated":
        this.behaviorProfiles = event.snapshot;
        this.behaviorProfilesError = "";
        break;
      case "plugin_list":
        this.plugins = event.plugins;
        this.#syncAgentUsage();
        void syncPreviewPlugins(this);
        void syncServerLocalePlugins(event.plugins, async (id) => {
          const res = await this.request({ type: "get_plugin_web", id });
          if (res.type !== "plugin_web") throw new Error(t("plugins.error.loadWeb"));
          return res.source;
        });
        break;
      case "plugins_changed":
        this.#refreshCommand({ type: "list_plugins" });
        break;
      case "providers_changed":
        this.#refreshCommand({ type: "list_providers" });
        this.#refreshCommand({ type: "get_autonomous_snapshot" });
        break;
      case "settings_changed":
        this.#refreshCommand({ type: "get_settings" });
        this.#refreshCommand({ type: "get_autonomous_snapshot" });
        break;
      case "tasks_changed":
        this.#refreshCommand({ type: "list_tasks" });
        break;
      case "autonomous_snapshot": {
        const wasEnabled = this.autonomous?.settings.enabled;
        this.autonomous = event.snapshot;
        this.#reconcileAutonomousSnapshot(event.snapshot);
        if (wasEnabled === false && event.snapshot.settings.enabled) {
          this.#requestNotificationPermissionLazily();
        }
        break;
      }
      case "autonomous_item_updated": {
        if (!this.autonomous) {
          this.#refreshCommand({ type: "get_autonomous_snapshot" });
          break;
        }
        const items = this.autonomous.items;
        const idx = items.findIndex((item) => item.id === event.item.id);
        const next = idx >= 0
          ? items.map((item, i) => (i === idx ? event.item : item))
          : [event.item, ...items];
        this.autonomous = { ...this.autonomous, items: next };
        if (this.autonomousAlert?.itemId === event.item.id && (event.item.status !== "active" || !event.item.unread)) {
          this.autonomousAlert = null;
        }
        break;
      }
      case "autonomous_changed":
        this.#refreshCommand({ type: "get_autonomous_snapshot" });
        break;
      case "task_started":
        this.#refreshCommand({ type: "list_tasks" });
        break;
      case "task_snapshot":
        if (this.selected === event.task_id) {
          this.generations.clear();
          this.#eventLimit = this.#clientTuning.recent_events_limit;
          this.events = recentEvents(event.recent_events, this.#eventLimit);
          this.agents = event.agents;
          this.taskModels = event.models;
          this.pendingModelSwitch = event.pending_model_switch ?? null;
          this.messages = event.messages;
          this.decisions = event.decisions;
          this.#updateRow(event.task_id, event.status);
          this.#status = event.status;
          this.goal = event.goal_text;
          this.taskTitle = event.title;
          this.initialImages = event.initial_images ?? [];
          this.initialArtifacts = event.initial_artifacts ?? [];
          this.progress = event.progress;
          this.taskMemory = event.use_memory;
        }
        if (this.miniChat?.taskId === event.task_id) {
          this.miniChat.generations.clear();
          this.miniChat.agents = event.agents;
          this.miniChat.messages = event.messages;
          this.miniChat.status = event.status;
          this.miniChat.goal = event.goal_text;
          this.miniChat.loading = false;
          this.miniChat.error = "";
        }
        break;
      case "task_event":
        if (this.selected === event.task_id) {
          const incoming = event.event;
          const next = appendTaskEvent(this.events, incoming, this.#eventLimit);
          if (next !== this.events) {
            this.events = next;
            if (incoming.kind.type === 'task_title_changed') {
              this.taskTitle = incoming.kind.title;
            } else if (incoming.kind.type === 'agent_changed') {
              const node = incoming.kind.node;
              if (node.status === "succeeded" || node.status === "failed" || node.status === "cancelled") {
                this.generations.delete(node.id);
              }
              const idx = this.agents.findIndex(n => n.id === node.id);
              if (idx >= 0) {
                const nextAgents = [...this.agents];
                nextAgents[idx] = node;
                this.agents = nextAgents;
              } else {
                this.agents = [...this.agents, node];
              }
            }
          }
        }
        if (this.miniChat?.taskId === event.task_id && event.event.kind.type === "agent_changed") {
          const node = event.event.kind.node;
          if (node.status === "succeeded" || node.status === "failed" || node.status === "cancelled") {
            this.miniChat.generations.delete(node.id);
          }
          const idx = this.miniChat.agents.findIndex((n) => n.id === node.id);
          if (idx >= 0) {
            const nextAgents = [...this.miniChat.agents];
            nextAgents[idx] = node;
            this.miniChat.agents = nextAgents;
          } else {
            this.miniChat.agents = [...this.miniChat.agents, node];
          }
        }
        break;
      case "task_decision":
        if (this.selected === event.task_id) {
          const index = this.decisions.findIndex((d) => d.id === event.decision.id);
          if (index < 0) this.decisions.push(event.decision);
          else this.decisions[index] = event.decision;
        }
        break;
      case "task_status_changed": {
        this.#updateRow(event.task_id, event.status);
        if (this.selected === event.task_id) {
          this.#status = event.status;
          if (event.status !== "running") this.generations.clear();
        }
        if (this.miniChat?.taskId === event.task_id) {
          this.miniChat.status = event.status;
          if (event.status !== "running") this.miniChat.generations.clear();
        }
        if (this.#isTerminalTaskStatus(event.status)) {
          this.#scheduleAgentUsageRefresh();
        }
        break;
      }
      case "task_generation":
        if (this.selected === event.task_id) {
          if (event.status || event.text || event.detail) this.generations.set(event.agent_id, event);
          else this.generations.delete(event.agent_id);
        }
        if (this.miniChat?.taskId === event.task_id) {
          if (event.status || event.text || event.detail) this.miniChat.generations.set(event.agent_id, event);
          else this.miniChat.generations.delete(event.agent_id);
        }
        break;
      case "task_progress":
        if (this.selected === event.task_id) this.progress = event.progress;
        break;
      case "task_models_changed":
        if (this.selected === event.task_id) {
          void this.#coalesce(`models:${event.task_id}`, () =>
            this.request({ type: "get_task_models", task_id: event.task_id }),
          ).catch((error) => this.fail(error));
        }
        break;
      case "task_models":
        if (this.selected === event.task_id) {
          this.taskModels = event.models;
          this.pendingModelSwitch = event.pending_model_switch ?? null;
        }
        break;
      case "task_chat":
        if (this.selected === event.task_id && event.messages.length) {
          const existingIds = new Set(this.messages.map((message) => message.id));
          let lastSeq = this.messages.at(-1)?.seq ?? -1;
          let appendOnly = true;
          for (const message of event.messages) {
            if (message.seq <= lastSeq) {
              appendOnly = false;
              break;
            }
            lastSeq = message.seq;
          }
          if (appendOnly) {
            this.messages = [...this.messages, ...event.messages];
          } else {
            const merged = new Map(this.messages.map((message) => [message.id, message]));
            for (const message of event.messages) merged.set(message.id, message);
            this.messages = [...merged.values()].sort((a, b) => a.seq - b.seq);
          }
          for (const message of event.messages) {
            if (!existingIds.has(message.id) && message.kind === "tool" && message.tool?.kind === "run") {
              this.recentRuns.mark(message.id);
            }
          }
        }
        if (this.miniChat?.taskId === event.task_id && event.messages.length) {
          const existing = this.miniChat.messages;
          let lastSeq = existing.at(-1)?.seq ?? -1;
          let appendOnly = true;
          for (const message of event.messages) {
            if (message.seq <= lastSeq) {
              appendOnly = false;
              break;
            }
            lastSeq = message.seq;
          }
          if (appendOnly) {
            this.miniChat.messages = [...existing, ...event.messages];
          } else {
            const merged = new Map(existing.map((message) => [message.id, message]));
            for (const message of event.messages) merged.set(message.id, message);
            this.miniChat.messages = [...merged.values()].sort((a, b) => a.seq - b.seq);
          }
        }
        break;
      case "memory_snapshot":
        this.memory = event.snapshot;
        break;
      case "memory_saved": {
        const records = this.memory?.records;
        if (!records) break;
        const index = records.findIndex((item) => item.id === event.record.id);
        if (index < 0) records.push(event.record);
        else if (event.record.version > records[index].version) records[index] = event.record;
        break;
      }
      case "memory_changed":
        if (this.view === "memory")
          void this.refreshMemory().catch((e) =>
            this.fail(e),
          );
        break;
      case "account_login_finished":
        this.pendingLogin = null;
        if (event.error) this.fail(event.error);
        else if (event.provider_id) {
          delete this.modelCatalogs[event.provider_id];
          delete this.agentUsage[event.provider_id];
          this.#usageInflight.delete(event.provider_id);
          this.#usageRevisions.delete(event.provider_id);
          const existing = this.providers.find((p) => p.profile.id === event.provider_id && p.ready);
          if (existing) {
            void this.refreshModelCatalog(existing);
            if (this.supportsAgentUsage(existing.profile.protocol)) {
              void this.refreshAgentUsage(event.provider_id);
            }
          }
        }
        break;
      case "alert":
        if (event.kind === "task_completed") {
          this.#notifyTaskCompleted(event.alert_id, event.payload);
          this.#scheduleAgentUsageRefresh();
        } else if (event.kind === "autonomous_item_ready") {
          this.#notifyAutonomousItemReady(event.payload);
          this.#refreshCommand({ type: "get_autonomous_snapshot" });
        }
        break;
    }
  }
}
export function openExternal(url: string): void {
  if (window.__POLARIS_OPEN_EXTERNAL__) window.__POLARIS_OPEN_EXTERNAL__(url);
  else window.open(url, "_blank", "noopener,noreferrer");
}
