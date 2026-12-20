import type { AutonomousItem } from "./protocol/generated";
import { workspaceShortName } from "./sidebar-tasks";

export interface TriageWorkspaceGroup {
  key: string;
  label: string;
  count: number;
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
  const counts = new Map<string, number>();
  for (const item of items) {
    const ws = item.workspace?.trim();
    if (!ws) continue;
    counts.set(ws, (counts.get(ws) ?? 0) + 1);
  }
  return [...counts.entries()]
    .map(([key, count]) => ({
      key,
      label: workspaceShortName(key),
      count,
    }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
}

export function filterTriageItems(
  items: readonly AutonomousItem[],
  workspaceFilter: string,
  unreadOnly: boolean,
): AutonomousItem[] {
  return items.filter((item) => {
    if (workspaceFilter !== "all" && item.workspace !== workspaceFilter) {
      return false;
    }
    if (unreadOnly && !item.unread) {
      return false;
    }
    return true;
  });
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
