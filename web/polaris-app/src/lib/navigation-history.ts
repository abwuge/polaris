import type { AgentNode, ChatMessage } from "./protocol/generated";
import { assistantMainMessages, rootAssistant } from "./chat";

export const DEFAULT_MAX_HISTORY_ENTRIES = 50;
export const DEFAULT_MAX_SCROLL_ENTRIES = 40;

export interface NavigationHistorySnapshot {
  entries: readonly string[];
  index: number;
}

/**
 * Pure session-scoped navigation history stack for switching across tasks.
 * Deduplicates consecutive visits to the same task, enforces a bounded cap,
 * and skips deleted tasks during back/forward navigation.
 */
export class TaskNavigationHistory {
  #entries: string[] = [];
  #index = -1;
  readonly #maxEntries: number;

  constructor(maxEntries = DEFAULT_MAX_HISTORY_ENTRIES) {
    this.#maxEntries = Math.max(1, Math.floor(maxEntries));
  }

  visit(taskId: string): void {
    const normalized = taskId.trim();
    if (!normalized) return;
    if (this.#index >= 0 && this.#entries[this.#index] === normalized) {
      return;
    }
    if (this.#index < this.#entries.length - 1) {
      this.#entries = this.#entries.slice(0, this.#index + 1);
    }
    this.#entries.push(normalized);
    if (this.#entries.length > this.#maxEntries) {
      this.#entries.splice(0, this.#entries.length - this.#maxEntries);
    }
    this.#index = this.#entries.length - 1;
  }

  #findBackIndex(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): number {
    if (this.#entries.length === 0 || this.#index < 0) return -1;
    const isValid = (id: string) => !validIds || validIds.has(id);
    if (currentTaskId === null) {
      for (let i = this.#index; i >= 0; i--) {
        if (isValid(this.#entries[i])) return i;
      }
      return -1;
    }
    const start =
      currentTaskId && this.#entries[this.#index] !== currentTaskId
        ? this.#index
        : this.#index - 1;
    for (let i = start; i >= 0; i--) {
      const id = this.#entries[i];
      if (isValid(id) && id !== currentTaskId) return i;
    }
    return -1;
  }

  #findForwardIndex(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): number {
    if (this.#entries.length === 0 || this.#index < 0) return -1;
    const isValid = (id: string) => !validIds || validIds.has(id);
    for (let i = this.#index + 1; i < this.#entries.length; i++) {
      const id = this.#entries[i];
      if (isValid(id) && id !== currentTaskId) return i;
    }
    return -1;
  }

  peekBack(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): string | null {
    const idx = this.#findBackIndex(validIds, currentTaskId);
    return idx >= 0 ? this.#entries[idx] : null;
  }

  peekForward(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): string | null {
    const idx = this.#findForwardIndex(validIds, currentTaskId);
    return idx >= 0 ? this.#entries[idx] : null;
  }

  canGoBack(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): boolean {
    return this.#findBackIndex(validIds, currentTaskId) >= 0;
  }

  canGoForward(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): boolean {
    return this.#findForwardIndex(validIds, currentTaskId) >= 0;
  }

  back(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): string | null {
    const idx = this.#findBackIndex(validIds, currentTaskId);
    if (idx < 0) return null;
    this.#index = idx;
    return this.#entries[idx];
  }

  forward(
    validIds?: ReadonlySet<string> | null,
    currentTaskId?: string | null,
  ): string | null {
    const idx = this.#findForwardIndex(validIds, currentTaskId);
    if (idx < 0) return null;
    this.#index = idx;
    return this.#entries[idx];
  }

  /**
   * Removes deleted task IDs and collapses newly adjacent duplicates while
   * keeping the cursor aligned with the active (or nearest preceding) entry.
   */
  prune(validIds: ReadonlySet<string>): boolean {
    if (this.#entries.length === 0) return false;
    const next: string[] = [];
    let nextIndex = -1;
    let changed = false;

    for (let i = 0; i < this.#entries.length; i++) {
      const id = this.#entries[i];
      if (!validIds.has(id)) {
        changed = true;
        continue;
      }
      if (next.length > 0 && next[next.length - 1] === id) {
        changed = true;
        if (i <= this.#index) {
          nextIndex = next.length - 1;
        }
        continue;
      }
      next.push(id);
      if (i <= this.#index) {
        nextIndex = next.length - 1;
      }
    }

    if (next.length > 0 && nextIndex < 0) {
      nextIndex = 0;
    }

    if (changed || nextIndex !== this.#index) {
      this.#entries = next;
      this.#index = nextIndex;
      return true;
    }
    return false;
  }

  clear(): void {
    this.#entries = [];
    this.#index = -1;
  }

  snapshot(): NavigationHistorySnapshot {
    return {
      entries: [...this.#entries],
      index: this.#index,
    };
  }
}

export interface ScrollPositionState {
  scrollTop: number;
  follow: boolean;
}

export function scrollMemoryKey(taskId: string, channel: string): string {
  return `${taskId}:${channel}`;
}

/**
 * Bounded LRU memory of reading scroll positions keyed by `${taskId}:${channel}`.
 */
export class ScrollPositionMemory {
  readonly #entries = new Map<string, ScrollPositionState>();
  readonly #maxEntries: number;

  constructor(maxEntries = DEFAULT_MAX_SCROLL_ENTRIES) {
    this.#maxEntries = Math.max(1, Math.floor(maxEntries));
  }

  get size(): number {
    return this.#entries.size;
  }

  get(taskId: string, channel: string): ScrollPositionState | null {
    const key = scrollMemoryKey(taskId, channel);
    const existing = this.#entries.get(key);
    if (!existing) return null;
    // Refresh recency for LRU ordering.
    this.#entries.delete(key);
    this.#entries.set(key, existing);
    return { ...existing };
  }

  set(taskId: string, channel: string, state: ScrollPositionState): void {
    if (!taskId || !channel) return;
    const key = scrollMemoryKey(taskId, channel);
    const normalized: ScrollPositionState = {
      scrollTop: Number.isFinite(state.scrollTop) ? Math.max(0, Math.round(state.scrollTop)) : 0,
      follow: Boolean(state.follow),
    };
    this.#entries.delete(key);
    this.#entries.set(key, normalized);
    while (this.#entries.size > this.#maxEntries) {
      const oldest = this.#entries.keys().next().value;
      if (oldest === undefined) break;
      this.#entries.delete(oldest);
    }
  }

  delete(taskId: string, channel: string): void {
    this.#entries.delete(scrollMemoryKey(taskId, channel));
  }

  deleteTask(taskId: string): void {
    if (!taskId) return;
    const prefix = `${taskId}:`;
    for (const key of this.#entries.keys()) {
      if (key.startsWith(prefix)) {
        this.#entries.delete(key);
      }
    }
  }

  clear(): void {
    this.#entries.clear();
  }
}

export const chatScrollMemory = new ScrollPositionMemory();

/**
 * Extracts the latest copyable assistant text reply or delivery content
 * (falling back to the succeeded root assistant result when no chat message exists).
 */
export function latestAssistantReplyText(
  messages: ChatMessage[],
  agents: AgentNode[],
): string | null {
  const assistant = rootAssistant(agents);
  const result = assistant?.status === "succeeded" ? (assistant.result ?? "") : "";
  const deliveredMessage =
    result && assistant && !messages.some((m) => m.kind === "delivery")
      ? messages
          .filter(
            (m) =>
              m.sender.type === "role" &&
              m.sender.role === assistant.id &&
              m.kind === "reply" &&
              m.reply_to === null &&
              m.content === result,
          )
          .at(-1)
      : undefined;

  const mainMessages = assistantMainMessages(messages, assistant?.id, deliveredMessage?.id);

  for (let i = mainMessages.length - 1; i >= 0; i--) {
    const msg = mainMessages[i];
    if (msg.kind === "tool") continue;
    if (msg.sender.type !== "role") continue;
    if (assistant && msg.kind !== "delivery" && msg.sender.role !== assistant.id) continue;
    if (msg.content.trim()) return msg.content;
  }

  if (result.trim()) return result;

  // Fallback to any non-tool role message if no root assistant node matched.
  for (let i = mainMessages.length - 1; i >= 0; i--) {
    const msg = mainMessages[i];
    if (msg.kind === "tool") continue;
    if (msg.sender.type !== "role") continue;
    if (msg.content.trim()) return msg.content;
  }

  return null;
}
