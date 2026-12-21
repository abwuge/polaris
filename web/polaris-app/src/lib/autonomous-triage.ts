import type {
  AutonomousItem,
  AutonomousItemKind,
  PendingSigningIntegration,
  TaskRow,
  TaskStatus,
} from "./protocol/generated";

export interface TriageWorkspaceGroup {
  key: string;
  label: string;
  count: number;
}

export type TriageKindFilter = "all" | AutonomousItemKind;

export interface TriageKindGroup {
  kind: AutonomousItemKind;
  count: number;
}

export type HistoryStatusGroupKey = "running" | "succeeded" | "failed" | "halted";
export type HistoryStatusFilter = "all" | HistoryStatusGroupKey;

export interface HistoryStatusGroup {
  status: HistoryStatusGroupKey;
  count: number;
}

const TRIAGE_KIND_ORDER: readonly AutonomousItemKind[] = [
  "ask",
  "preview",
  "topic",
  "done",
];

const HISTORY_STATUS_ORDER: readonly HistoryStatusGroupKey[] = [
  "running",
  "succeeded",
  "failed",
  "halted",
];

const CONVERSATION_LINK_RE =
  /polaris:\/\/conversation\/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})/gi;

const AUTONOMOUS_ONBOARDING_MARKER = "[AUTONOMOUS_ONBOARDING]";
const AUTONOMOUS_CYCLE_MARKER = "[AUTONOMOUS_CYCLE]";
const LEGACY_ONBOARDING_NOTE_PREFIX =
  "The user started this alignment conversation with:\n> ";
const LEGACY_ONBOARDING_NOTE_SUFFIX = "\n\nRespond directly and naturally";

function shortWorkspaceLabel(path: string | null | undefined): string {
  const trimmed = (path ?? "").trim().replace(/[\\/]+$/, "");
  if (!trimmed) return "";
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  const leaf = parts.at(-1) ?? trimmed;
  if (/^(\/private)?\/tmp(\/|$)/i.test(trimmed)) {
    const cleanLeaf = leaf.includes(".") ? leaf.split(".")[0] : leaf;
    return `tmp/${cleanLeaf || leaf}`;
  }
  return leaf;
}

function normalizeQuery(query?: string): string {
  return (query ?? "").trim().toLowerCase();
}

function matchesSearchParts(
  query: string,
  parts: readonly (string | null | undefined)[],
): boolean {
  if (!query) return true;
  for (const part of parts) {
    if (part && part.toLowerCase().includes(query)) return true;
  }
  return false;
}

function groupWorkspaces<T>(
  entries: readonly T[],
  getWorkspace: (entry: T) => string | null | undefined,
): TriageWorkspaceGroup[] {
  const counts = new Map<string, number>();
  for (const entry of entries) {
    const ws = getWorkspace(entry)?.trim();
    if (!ws) continue;
    counts.set(ws, (counts.get(ws) ?? 0) + 1);
  }
  return [...counts.entries()]
    .map(([key, count]) => ({
      key,
      label: shortWorkspaceLabel(key),
      count,
    }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
}

function visibleTaskGoal(goal: string | null | undefined): string {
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

/**
 * Viewport-adaptive cap for Orbit bubbles so high-density queues never pile up
 * on top of the central composer: 6–8 on desktop, 3–4 on narrow viewports.
 */
export function computeOrbitCap(width: number, height: number): number {
  const w = Math.max(320, width);
  const h = Math.max(460, height);
  if (w <= 820) {
    return h >= 740 ? 4 : 3;
  }
  if (w >= 1280 && h >= 780) return 8;
  if (w >= 1040 && h >= 660) return 7;
  return 6;
}

/**
 * Orders active items for the Tray / Triage Drawer:
 * blocking `ask` items pinned first (when included), followed by `preview`/`topic`,
 * followed by quiet `done` completions, preserving server order within each tier.
 */
export function orderTriageItems(
  items: readonly AutonomousItem[],
  includeAsks: boolean,
): AutonomousItem[] {
  const asks: AutonomousItem[] = [];
  const floating: AutonomousItem[] = [];
  const done: AutonomousItem[] = [];
  for (const item of items) {
    if (item.kind === "ask") {
      if (includeAsks) asks.push(item);
    } else if (item.kind === "done") {
      done.push(item);
    } else {
      floating.push(item);
    }
  }
  return [...asks, ...floating, ...done];
}

/**
 * Extracts distinct workspace filter chips from triage items, ordered by count desc.
 */
export function groupTriageWorkspaces(
  items: readonly AutonomousItem[],
): TriageWorkspaceGroup[] {
  return groupWorkspaces(items, (item) => item.workspace);
}

/**
 * Extracts kind counts from triage items in fixed priority order
 * (`ask` → `preview` → `topic` → `done`), omitting zero-count kinds.
 */
export function groupTriageKinds(
  items: readonly AutonomousItem[],
): TriageKindGroup[] {
  const counts = new Map<AutonomousItemKind, number>();
  for (const item of items) {
    counts.set(item.kind, (counts.get(item.kind) ?? 0) + 1);
  }
  const groups: TriageKindGroup[] = [];
  for (const kind of TRIAGE_KIND_ORDER) {
    const count = counts.get(kind) ?? 0;
    if (count > 0) groups.push({ kind, count });
  }
  return groups;
}

export function filterTriageItems(
  items: readonly AutonomousItem[],
  workspaceFilter: string,
  unreadOnly: boolean,
  kindFilter: TriageKindFilter = "all",
  query = "",
): AutonomousItem[] {
  const q = normalizeQuery(query);
  return items.filter((item) => {
    if (workspaceFilter !== "all" && item.workspace?.trim() !== workspaceFilter) {
      return false;
    }
    if (unreadOnly && !item.unread) {
      return false;
    }
    if (kindFilter !== "all" && item.kind !== kindFilter) {
      return false;
    }
    if (
      q &&
      !matchesSearchParts(q, [
        item.title,
        item.summary,
        item.workspace,
        shortWorkspaceLabel(item.workspace),
      ])
    ) {
      return false;
    }
    return true;
  });
}

/**
 * Extracts distinct workspace filter chips from pending-signing entries, ordered by count desc.
 */
export function groupPendingSigningWorkspaces(
  entries: readonly PendingSigningIntegration[],
): TriageWorkspaceGroup[] {
  return groupWorkspaces(entries, (entry) => entry.workspace);
}

export function filterPendingSigning(
  entries: readonly PendingSigningIntegration[],
  workspaceFilter = "all",
  query = "",
): PendingSigningIntegration[] {
  const q = normalizeQuery(query);
  return entries.filter((entry) => {
    if (workspaceFilter !== "all" && entry.workspace?.trim() !== workspaceFilter) {
      return false;
    }
    if (
      q &&
      !matchesSearchParts(q, [
        entry.title,
        entry.subject,
        entry.target_branch,
        entry.workspace,
        shortWorkspaceLabel(entry.workspace),
        entry.detail,
      ])
    ) {
      return false;
    }
    return true;
  });
}

export function normalizeHistoryStatus(status: TaskStatus): HistoryStatusGroupKey {
  if (status === "running" || status === "pending") return "running";
  if (status === "succeeded") return "succeeded";
  if (status === "failed") return "failed";
  return "halted";
}

/**
 * Extracts status groups from autonomous history tasks in fixed order
 * (`running` → `succeeded` → `failed` → `halted`), merging running/pending
 * and omitting zero-count groups.
 */
export function groupHistoryStatuses(
  tasks: readonly TaskRow[],
): HistoryStatusGroup[] {
  const counts = new Map<HistoryStatusGroupKey, number>();
  for (const task of tasks) {
    const key = normalizeHistoryStatus(task.status);
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  const groups: HistoryStatusGroup[] = [];
  for (const status of HISTORY_STATUS_ORDER) {
    const count = counts.get(status) ?? 0;
    if (count > 0) groups.push({ status, count });
  }
  return groups;
}

/**
 * Extracts distinct workspace filter chips from autonomous history tasks, ordered by count desc.
 */
export function groupHistoryWorkspaces(
  tasks: readonly TaskRow[],
): TriageWorkspaceGroup[] {
  return groupWorkspaces(tasks, (task) => task.workspace);
}

export function filterHistoryTasks(
  tasks: readonly TaskRow[],
  statusFilter: HistoryStatusFilter = "all",
  workspaceFilter = "all",
  query = "",
): TaskRow[] {
  const q = normalizeQuery(query);
  return tasks.filter((task) => {
    if (
      statusFilter !== "all" &&
      normalizeHistoryStatus(task.status) !== statusFilter
    ) {
      return false;
    }
    if (workspaceFilter !== "all" && task.workspace?.trim() !== workspaceFilter) {
      return false;
    }
    if (
      q &&
      !matchesSearchParts(q, [
        task.title,
        visibleTaskGoal(task.goal_text),
        task.workspace,
        shortWorkspaceLabel(task.workspace),
        task.status,
      ])
    ) {
      return false;
    }
    return true;
  });
}

/**
 * Finds the unique pending-signing worktree linked to an autonomous card:
 * 1) Direct match on `entry.task_id === item.task_id`
 * 2) Unique match from `polaris://conversation/<uuid>` references in `item.summary`
 */
export function findLinkedPendingSigning(
  item: AutonomousItem | null | undefined,
  pendingSigning: readonly PendingSigningIntegration[],
): PendingSigningIntegration | null {
  if (!item || pendingSigning.length === 0) return null;

  const directTaskId = item.task_id?.trim().toLowerCase();
  if (directTaskId) {
    const direct = pendingSigning.find(
      (entry) => entry.task_id.trim().toLowerCase() === directTaskId,
    );
    if (direct) return direct;
  }

  const summary = item.summary ?? "";
  if (!summary) return null;
  const linkedIds = new Set<string>();
  CONVERSATION_LINK_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = CONVERSATION_LINK_RE.exec(summary)) !== null) {
    if (match[1]) linkedIds.add(match[1].toLowerCase());
  }
  if (linkedIds.size === 0) return null;

  const matched = pendingSigning.filter((entry) =>
    linkedIds.has(entry.task_id.trim().toLowerCase()),
  );
  return matched.length === 1 ? matched[0] : null;
}

export function resolveQueueIndex(
  queue: readonly { id: string }[],
  currentId: string | null,
): number {
  if (queue.length === 0) return -1;
  if (currentId) {
    const idx = queue.findIndex((item) => item.id === currentId);
    if (idx >= 0) return idx;
  }
  return 0;
}

export function stepQueueId(
  queue: readonly { id: string }[],
  currentId: string | null,
  delta: -1 | 1,
): string | null {
  if (queue.length === 0) return null;
  const idx = resolveQueueIndex(queue, currentId);
  if (idx < 0) return null;
  const nextIdx = (idx + delta + queue.length) % queue.length;
  return queue[nextIdx]?.id ?? null;
}

/**
 * Picks the next surviving item ID after `removedId` is dismissed or replied to,
 * preferring the item immediately after it, falling back to the item before it.
 */
export function pickNextIdAfterRemoval(
  orderedIds: readonly string[],
  removedId: string,
  remainingIds: ReadonlySet<string>,
): string | null {
  const idx = orderedIds.indexOf(removedId);
  if (idx < 0) {
    for (const id of orderedIds) {
      if (id !== removedId && remainingIds.has(id)) return id;
    }
    return null;
  }
  for (let i = idx + 1; i < orderedIds.length; i++) {
    const candidate = orderedIds[i];
    if (candidate !== removedId && remainingIds.has(candidate)) return candidate;
  }
  for (let i = idx - 1; i >= 0; i--) {
    const candidate = orderedIds[i];
    if (candidate !== removedId && remainingIds.has(candidate)) return candidate;
  }
  return null;
}

export function isEditableEventTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as HTMLElement;
  const tag = el.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  return Boolean(el.isContentEditable);
}
