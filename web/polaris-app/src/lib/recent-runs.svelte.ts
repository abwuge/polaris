import { SvelteSet } from "svelte/reactivity";

export const RUN_AUTO_COLLAPSE_MS = 4000;
export const RUN_AUTO_COLLAPSE_RESUME_MS = 1500;

export type AutoCollapsePauseReason = "pointer" | "focus";

interface AutoCollapseEntry {
  timer: number | null;
  remaining: number;
  startedAt: number;
  pointer: boolean;
  focus: boolean;
}

/**
 * Tracks recently completed `run` tool steps that should remain expanded for a
 * brief grace period before auto-collapsing, while pausing the countdown when
 * the user hovers or focuses inside the output.
 */
export class RecentRunTracker {
  readonly openIds = new SvelteSet<string>();
  readonly #entries = new Map<string, AutoCollapseEntry>();

  has(id: string): boolean {
    return this.openIds.has(id);
  }

  mark(id: string, delayMs = RUN_AUTO_COLLAPSE_MS): void {
    const existing = this.#entries.get(id);
    if (existing?.timer !== null && existing?.timer !== undefined) {
      window.clearTimeout(existing.timer);
    }
    const entry: AutoCollapseEntry = {
      timer: null,
      remaining: delayMs,
      startedAt: Date.now(),
      pointer: false,
      focus: false,
    };
    this.#entries.set(id, entry);
    this.openIds.add(id);
    entry.timer = window.setTimeout(() => this.dismiss(id), delayMs);
  }

  dismiss(id: string): void {
    const entry = this.#entries.get(id);
    if (entry?.timer !== null && entry?.timer !== undefined) {
      window.clearTimeout(entry.timer);
    }
    this.#entries.delete(id);
    this.openIds.delete(id);
  }

  pause(id: string, reason: AutoCollapsePauseReason): void {
    const entry = this.#entries.get(id);
    if (!entry || entry[reason]) return;
    const wasPaused = entry.pointer || entry.focus;
    entry[reason] = true;
    if (!wasPaused && entry.timer !== null) {
      window.clearTimeout(entry.timer);
      entry.timer = null;
      const elapsed = Math.max(0, Date.now() - entry.startedAt);
      entry.remaining = Math.max(RUN_AUTO_COLLAPSE_RESUME_MS, entry.remaining - elapsed);
    }
  }

  resume(id: string, reason: AutoCollapsePauseReason): void {
    const entry = this.#entries.get(id);
    if (!entry || !entry[reason]) return;
    entry[reason] = false;
    if (!entry.pointer && !entry.focus && entry.timer === null) {
      entry.startedAt = Date.now();
      entry.timer = window.setTimeout(() => this.dismiss(id), entry.remaining);
    }
  }

  clear(): void {
    for (const entry of this.#entries.values()) {
      if (entry.timer !== null) window.clearTimeout(entry.timer);
    }
    this.#entries.clear();
    this.openIds.clear();
  }
}
