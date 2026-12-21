import { DEFAULT_SETTINGS, type TaskRow, type TaskStatus } from "./protocol/generated";
import { t, tDynamic } from "./i18n";

const AUTONOMOUS_ONBOARDING_MARKER = "[AUTONOMOUS_ONBOARDING]";
const AUTONOMOUS_CYCLE_MARKER = "[AUTONOMOUS_CYCLE]";
const LEGACY_ONBOARDING_NOTE_PREFIX = "The user started this alignment conversation with:\n> ";
const LEGACY_ONBOARDING_NOTE_SUFFIX = "\n\nRespond directly and naturally";

export type SidebarStatusFilter = "running" | "unread" | "attention" | "pinned";

export interface SidebarStatusCounts {
  running: number;
  unread: number;
  attention: number;
  pinned: number;
}

export interface SidebarTaskEntry {
  task: TaskRow;
  children: TaskRow[];
  effectiveUpdatedMs: number;
  pinnedAtMs: number;
  unread: boolean;
  hasRunning: boolean;
  hasAttention: boolean;
  hasFocus: boolean;
  focusRank: number;
}

export interface WorkspaceTaskGroup {
  workspace: string;
  label: string;
  isTemp: boolean;
  runningCount: number;
  items: SidebarTaskEntry[];
}

export interface SidebarTaskSections {
  pinned: SidebarTaskEntry[];
  recent: SidebarTaskEntry[];
  recentFocusBoundary: number;
  projects: WorkspaceTaskGroup[];
  all: SidebarTaskEntry[];
  totalRootCount: number;
  matchedRootCount: number;
  statusCounts: SidebarStatusCounts;
}

export function isRunningStatus(status: TaskStatus): boolean {
  return status === "running" || status === "pending";
}

export function isAttentionStatus(status: TaskStatus): boolean {
  return status === "failed" || status === "halted";
}

export function matchesSidebarStatusFilter(
  entry: SidebarTaskEntry,
  filter: SidebarStatusFilter | null,
): boolean {
  if (!filter) return true;
  if (filter === "running") return entry.hasRunning;
  if (filter === "unread") return entry.unread;
  if (filter === "attention") return entry.hasAttention;
  if (filter === "pinned") return entry.pinnedAtMs > 0;
  return true;
}

export function isFocusStatus(status: TaskStatus): boolean {
  return (
    status === "running" ||
    status === "pending" ||
    status === "failed" ||
    status === "halted"
  );
}

function statusFocusRank(status: TaskStatus): number {
  if (status === "running" || status === "pending") return 0;
  if (status === "failed") return 1;
  if (status === "halted") return 2;
  return 3;
}

export function sanitizeTaskGoal(goal: string | null | undefined): string {
  const raw = goal ?? "";
  const trimmed = raw.trimStart();
  if (trimmed.startsWith(AUTONOMOUS_ONBOARDING_MARKER)) {
    const start = raw.indexOf(LEGACY_ONBOARDING_NOTE_PREFIX);
    if (start < 0) return "";
    const rest = raw.slice(start + LEGACY_ONBOARDING_NOTE_PREFIX.length);
    const end = rest.indexOf(LEGACY_ONBOARDING_NOTE_SUFFIX);
    return (end >= 0 ? rest.slice(0, end) : rest).trim();
  }
  if (trimmed.startsWith(AUTONOMOUS_CYCLE_MARKER)) {
    return "";
  }
  return raw;
}

export function taskDisplayTitle(task: TaskRow): string {
  if (task.title?.trim()) return tDynamic(task.title.trim());
  const rawGoal = (task.goal_text ?? "").trimStart();
  if (rawGoal.startsWith(AUTONOMOUS_ONBOARDING_MARKER)) {
    return t("autonomous.onboarding.title");
  }
  if (rawGoal.startsWith(AUTONOMOUS_CYCLE_MARKER)) {
    return t("autonomous.cycle.title");
  }
  const visibleGoal = sanitizeTaskGoal(task.goal_text);
  if (visibleGoal) return visibleGoal;
  return task.autonomous ? t("autonomous.title") : t("app.imageConversation");
}

export function isTempWorkspace(path: string): boolean {
  return /^(\/private)?\/tmp(\/|$)/i.test(path.trim());
}

export function workspaceShortName(path: string): string {
  const trimmed = path.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return t("sidebar.defaultDir");
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  const leaf = parts.at(-1) ?? trimmed;
  if (isTempWorkspace(trimmed)) {
    const cleanLeaf = leaf.includes(".") ? leaf.split(".")[0] : leaf;
    return `tmp/${cleanLeaf || leaf}`;
  }
  return leaf;
}

export function formatRelativeTime(
  iso: string | null | undefined,
  nowMs = Date.now(),
): string {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return "";
  const diffMin = Math.max(0, Math.floor((nowMs - ms) / 60_000));
  if (diffMin < 2) return t("date.justNow");
  if (diffMin < 60) return `${diffMin}m`;
  const diffHours = Math.floor(diffMin / 60);
  if (diffHours < 24) return `${diffHours}h`;
  const diffDays = Math.floor(diffHours / 24);
  if (diffDays === 1) return t("date.yesterday");
  if (diffDays < 30) return t("date.daysAgo", { days: diffDays });
  const date = new Date(ms);
  const now = new Date(nowMs);
  if (date.getFullYear() === now.getFullYear()) {
    return `${date.getMonth() + 1}/${date.getDate()}`;
  }
  return `${date.getFullYear()}/${date.getMonth() + 1}`;
}

function parseTimestampMs(iso: string | null | undefined): number {
  if (!iso) return 0;
  const ms = Date.parse(iso);
  return Number.isNaN(ms) ? 0 : ms;
}

function comparePinnedDesc(a: SidebarTaskEntry, b: SidebarTaskEntry): number {
  if (b.pinnedAtMs !== a.pinnedAtMs) return b.pinnedAtMs - a.pinnedAtMs;
  if (b.effectiveUpdatedMs !== a.effectiveUpdatedMs) {
    return b.effectiveUpdatedMs - a.effectiveUpdatedMs;
  }
  return a.task.id.localeCompare(b.task.id);
}

function compareProjectItem(a: SidebarTaskEntry, b: SidebarTaskEntry): number {
  const aPinned = a.pinnedAtMs > 0 ? 0 : 1;
  const bPinned = b.pinnedAtMs > 0 ? 0 : 1;
  if (aPinned !== bPinned) return aPinned - bPinned;
  if (a.pinnedAtMs > 0 && b.pinnedAtMs > 0 && b.pinnedAtMs !== a.pinnedAtMs) {
    return b.pinnedAtMs - a.pinnedAtMs;
  }
  return compareFocusThenTime(a, b);
}

function compareFocusThenTime(a: SidebarTaskEntry, b: SidebarTaskEntry): number {
  if (a.focusRank !== b.focusRank) return a.focusRank - b.focusRank;
  if (b.effectiveUpdatedMs !== a.effectiveUpdatedMs) {
    return b.effectiveUpdatedMs - a.effectiveUpdatedMs;
  }
  return a.task.id.localeCompare(b.task.id);
}

function compareTimeDesc(a: SidebarTaskEntry, b: SidebarTaskEntry): number {
  if (b.effectiveUpdatedMs !== a.effectiveUpdatedMs) {
    return b.effectiveUpdatedMs - a.effectiveUpdatedMs;
  }
  return a.task.id.localeCompare(b.task.id);
}

function matchesQuery(entry: SidebarTaskEntry, query: string): boolean {
  const parts = [
    taskDisplayTitle(entry.task),
    sanitizeTaskGoal(entry.task.goal_text),
    entry.task.workspace,
    ...entry.children.flatMap((child) => [
      taskDisplayTitle(child),
      sanitizeTaskGoal(child.goal_text),
    ]),
  ];
  return parts.join(" ").toLowerCase().includes(query);
}

export function isBackgroundAutonomousTask(task: TaskRow): boolean {
  return Boolean(task.autonomous_background);
}

export function buildAutonomousHistoryTasks(tasks: TaskRow[]): TaskRow[] {
  return tasks
    .filter((task) => !task.owner && Boolean(task.autonomous_background || task.autonomous))
    .sort((a, b) => {
      const aRunning = isRunningStatus(a.status) ? 0 : 1;
      const bRunning = isRunningStatus(b.status) ? 0 : 1;
      if (aRunning !== bRunning) return aRunning - bRunning;
      const timeDiff = parseTimestampMs(b.updated_at) - parseTimestampMs(a.updated_at);
      if (timeDiff !== 0) return timeDiff;
      return a.id.localeCompare(b.id);
    });
}

export function buildSidebarTaskSections(
  tasks: TaskRow[],
  query: string,
  archived = false,
  recentRows = DEFAULT_SETTINGS.tuning.recent_tasks_limit,
  statusFilter: SidebarStatusFilter | null = null,
): SidebarTaskSections {
  const byId = new Map(tasks.map((task) => [task.id, task]));
  const roots: TaskRow[] = [];
  const childrenByRoot = new Map<string, TaskRow[]>();

  for (const task of tasks) {
    if (!task.owner) {
      if (isBackgroundAutonomousTask(task)) continue;
      if (Boolean(task.archived_at) === archived) roots.push(task);
      continue;
    }
    let rootId = task.owner.task_id;
    let cursor = byId.get(rootId);
    const seen = new Set<string>([task.id]);
    while (cursor?.owner && !seen.has(cursor.id)) {
      seen.add(cursor.id);
      rootId = cursor.owner.task_id;
      cursor = byId.get(rootId);
    }
    const list = childrenByRoot.get(rootId) ?? [];
    list.push(task);
    childrenByRoot.set(rootId, list);
  }

  const entries: SidebarTaskEntry[] = roots.map((task) => {
    const children = [...(childrenByRoot.get(task.id) ?? [])].sort((a, b) => {
      if (!!a.unread !== !!b.unread) return a.unread ? -1 : 1;
      const rankDiff = statusFocusRank(a.status) - statusFocusRank(b.status);
      if (rankDiff !== 0) return rankDiff;
      return parseTimestampMs(b.updated_at) - parseTimestampMs(a.updated_at);
    });
    const timestamps = [
      parseTimestampMs(task.updated_at),
      ...children.map((child) => parseTimestampMs(child.updated_at)),
    ];
    const effectiveUpdatedMs = task.archived_at ? parseTimestampMs(task.archived_at) : Math.max(0, ...timestamps);
    const pinnedAtMs = task.archived_at ? 0 : parseTimestampMs(task.pinned_at);
    const allStatuses: TaskStatus[] = [
      task.status,
      ...children.map((child) => child.status),
    ];
    const hasRunning = allStatuses.some(isRunningStatus);
    const hasAttention = allStatuses.some(isAttentionStatus);
    const unread = Boolean(task.unread || children.some((child) => child.unread));
    const hasFocus = unread || allStatuses.some(isFocusStatus);
    const focusRank = unread ? -1 : Math.min(...allStatuses.map(statusFocusRank));
    return {
      task,
      children,
      effectiveUpdatedMs,
      pinnedAtMs,
      unread,
      hasRunning,
      hasAttention,
      hasFocus,
      focusRank,
    };
  });

  const statusCounts: SidebarStatusCounts = archived
    ? { running: 0, unread: 0, attention: 0, pinned: 0 }
    : {
        running: entries.filter((entry) => entry.hasRunning).length,
        unread: entries.filter((entry) => entry.unread).length,
        attention: entries.filter((entry) => entry.hasAttention).length,
        pinned: entries.filter((entry) => entry.pinnedAtMs > 0).length,
      };

  const activeStatusFilter = archived ? null : statusFilter;
  const normalizedQuery = query.trim().toLowerCase();
  const filtered = entries.filter((entry) => {
    if (activeStatusFilter && !matchesSidebarStatusFilter(entry, activeStatusFilter)) {
      return false;
    }
    if (normalizedQuery && !matchesQuery(entry, normalizedQuery)) {
      return false;
    }
    return true;
  });

  if (archived) {
    return {
      pinned: [], recent: [], recentFocusBoundary: -1, projects: [],
      all: filtered.sort(compareTimeDesc),
      totalRootCount: entries.length, matchedRootCount: filtered.length,
      statusCounts,
    };
  }

  const pinnedEntries = filtered
    .filter((entry) => entry.pinnedAtMs > 0)
    .sort(comparePinnedDesc);

  // Unread results stay ahead of ongoing work. Neither can be displaced by the limit.
  const recentOrdered = [...filtered].sort(compareFocusThenTime);
  const focusPinnedCount = recentOrdered.filter((entry) => entry.unread || entry.hasRunning).length;
  const recentLimit = normalizedQuery || activeStatusFilter
    ? recentOrdered.length
    : Math.max(focusPinnedCount, recentRows);
  const recent = recentOrdered.slice(0, recentLimit);
  const firstNonFocus = recent.findIndex((entry) => !entry.hasFocus);
  const recentFocusBoundary = firstNonFocus > 0 ? firstNonFocus : -1;

  // 2. Projects: grouped by workspace, running workspaces first, temp workspaces last.
  const wsMap = new Map<string, SidebarTaskEntry[]>();
  for (const entry of filtered) {
    const key = entry.task.workspace;
    const group = wsMap.get(key) ?? [];
    group.push(entry);
    wsMap.set(key, group);
  }
  const projects: WorkspaceTaskGroup[] = [...wsMap.entries()]
    .map(([workspace, items]) => {
      const sorted = [...items].sort(compareProjectItem);
      return {
        workspace,
        label: workspaceShortName(workspace),
        isTemp: isTempWorkspace(workspace),
        runningCount: sorted.filter((entry) => entry.hasRunning).length,
        items: sorted,
      };
    })
    .sort((a, b) => {
      const aLive = a.runningCount > 0 ? 0 : 1;
      const bLive = b.runningCount > 0 ? 0 : 1;
      if (aLive !== bLive) return aLive - bLive;
      const aTmp = a.isTemp ? 1 : 0;
      const bTmp = b.isTemp ? 1 : 0;
      if (aTmp !== bTmp) return aTmp - bTmp;
      const aLatest = a.items[0]?.effectiveUpdatedMs ?? 0;
      const bLatest = b.items[0]?.effectiveUpdatedMs ?? 0;
      if (bLatest !== aLatest) return bLatest - aLatest;
      return a.workspace.localeCompare(b.workspace);
    });

  // 3. All: flat chronological order by updated_at descending (no date sub-groups).
  const all = [...filtered].sort(compareTimeDesc);

  return {
    pinned: pinnedEntries,
    recent,
    recentFocusBoundary,
    projects,
    all,
    totalRootCount: entries.length,
    matchedRootCount: filtered.length,
    statusCounts,
  };
}
