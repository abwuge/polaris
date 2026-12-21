import type { ChatMessage } from "./protocol/generated";

export const PINNED_WORKSPACES_STORAGE_KEY = "polaris.pinned-workspaces";

export type WorkspacePathParts = {
  name: string;
  parent: string;
};

export type WorkspacePickerItem = {
  path: string;
  normalized: string;
  name: string;
  parent: string;
  pinned: boolean;
  active: boolean;
};

/**
 * Normalizes a workspace directory path for equality/deduplication while
 * preserving root markers like `/` or `C:\`.
 */
export function normalizeWorkspacePath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (/^[\\/]+$/.test(trimmed)) return trimmed[0];
  if (/^[a-zA-Z]:[\\/]+$/.test(trimmed)) return trimmed.slice(0, 3);
  return trimmed.replace(/[\\/]+$/, "");
}

/**
 * Shortens a parent path for compact menu display:
 * - Replaces `/Users/<name>` or `/home/<name>` or `C:\Users\<name>` with `~`
 * - Truncates overly long middle segments while keeping the tail readable
 */
export function shortenParentPath(parent: string, maxChars = 40): string {
  if (!parent) return "";
  let compact = parent
    .replace(/^\/Users\/[^/]+(?=\/|$)/, "~")
    .replace(/^\/home\/[^/]+(?=\/|$)/, "~")
    .replace(/^[a-zA-Z]:\\Users\\[^\\]+(?=\\|$)/, "~");

  if (compact.length <= maxChars) return compact;
  const sep = compact.includes("\\") && !compact.includes("/") ? "\\" : "/";
  const parts = compact.split(/[\\/]/).filter(Boolean);
  if (parts.length <= 2) {
    return `…${compact.slice(-(maxChars - 1))}`;
  }
  const lead = compact.startsWith("~")
    ? "~"
    : compact.startsWith(sep)
      ? `${sep}${parts[0]}`
      : parts[0];
  const tailParts: string[] = [];
  let budget = maxChars - lead.length - 4; // sep + "…" + sep
  for (let i = parts.length - 1; i >= 1; i--) {
    const candidate = parts[i];
    const extra = (tailParts.length > 0 ? 1 : 0) + candidate.length;
    if (tailParts.length > 0 && extra > budget) break;
    tailParts.unshift(candidate);
    budget -= extra;
    if (budget <= 0) break;
  }
  const shortened = `${lead}${sep}…${sep}${tailParts.join(sep)}`;
  return shortened.length <= maxChars + 8 ? shortened : `…${compact.slice(-(maxChars - 1))}`;
}

/**
 * Splits a workspace path into its primary folder name and a compact parent path.
 */
export function splitWorkspacePath(raw: string): WorkspacePathParts {
  const normalized = normalizeWorkspacePath(raw);
  if (!normalized) return { name: "", parent: "" };
  if (normalized === "/" || normalized === "\\" || /^[a-zA-Z]:[\\/]$/.test(normalized)) {
    return { name: normalized, parent: "" };
  }
  const lastSlash = Math.max(normalized.lastIndexOf("/"), normalized.lastIndexOf("\\"));
  if (lastSlash < 0) {
    return { name: normalized, parent: "" };
  }
  const name = normalized.slice(lastSlash + 1) || normalized;
  const rawParent = lastSlash === 0 ? normalized[0] : normalized.slice(0, lastSlash);
  return {
    name,
    parent: shortenParentPath(rawParent),
  };
}

export function loadPinnedWorkspaces(storage?: Pick<Storage, "getItem"> | null): string[] {
  try {
    const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : null);
    if (!store) return [];
    const raw = store.getItem(PINNED_WORKSPACES_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const seen = new Set<string>();
    const result: string[] = [];
    for (const entry of parsed) {
      if (typeof entry !== "string") continue;
      const normalized = normalizeWorkspacePath(entry);
      if (!normalized || seen.has(normalized)) continue;
      seen.add(normalized);
      result.push(normalized);
    }
    return result;
  } catch {
    return [];
  }
}

export function savePinnedWorkspaces(
  paths: string[],
  storage?: Pick<Storage, "setItem"> | null,
): void {
  try {
    const store = storage ?? (typeof localStorage !== "undefined" ? localStorage : null);
    if (!store) return;
    const seen = new Set<string>();
    const clean: string[] = [];
    for (const p of paths) {
      const normalized = normalizeWorkspacePath(p);
      if (!normalized || seen.has(normalized)) continue;
      seen.add(normalized);
      clean.push(normalized);
    }
    store.setItem(PINNED_WORKSPACES_STORAGE_KEY, JSON.stringify(clean));
  } catch {
    // Keep pinned state in memory when storage is unavailable.
  }
}

export function togglePinnedWorkspace(pinned: string[], targetPath: string): string[] {
  const normalized = normalizeWorkspacePath(targetPath);
  if (!normalized) return pinned;
  const exists = pinned.some((p) => normalizeWorkspacePath(p) === normalized);
  if (exists) {
    return pinned.filter((p) => normalizeWorkspacePath(p) !== normalized);
  }
  return [normalized, ...pinned];
}

export function buildWorkspacePickerItems(opts: {
  recent: string[];
  current: string;
  pinned: string[];
  query?: string;
}): WorkspacePickerItem[] {
  const activeNorm = normalizeWorkspacePath(opts.current);
  const pinnedNorms = new Set(opts.pinned.map(normalizeWorkspacePath).filter(Boolean));
  const seen = new Set<string>();
  const ordered: string[] = [];

  // Pinned workspaces first (preserving pinned order)
  for (const raw of opts.pinned) {
    const norm = normalizeWorkspacePath(raw);
    if (!norm || seen.has(norm)) continue;
    seen.add(norm);
    ordered.push(norm);
  }

  // Then current + recent workspaces
  const candidates = opts.current ? [opts.current, ...opts.recent] : opts.recent;
  for (const raw of candidates) {
    const norm = normalizeWorkspacePath(raw);
    if (!norm || seen.has(norm)) continue;
    seen.add(norm);
    ordered.push(norm);
  }

  const q = (opts.query ?? "").trim().toLowerCase();
  const items: WorkspacePickerItem[] = [];
  for (const path of ordered) {
    const { name, parent } = splitWorkspacePath(path);
    if (q) {
      const hay = `${name}\n${parent}\n${path}`.toLowerCase();
      if (!hay.includes(q)) continue;
    }
    items.push({
      path,
      normalized: path,
      name,
      parent,
      pinned: pinnedNorms.has(path),
      active: Boolean(activeNorm && path === activeNorm),
    });
  }
  return items;
}

// ============================================================================
// Slash Commands
// ============================================================================

export type SlashCommandId =
  | "find"
  | "outline"
  | "export"
  | "memory"
  | "todos"
  | "new"
  | "stop"
  | "clear";

export type SlashCommandSpec = {
  id: SlashCommandId;
  command: `/${SlashCommandId}`;
  /** Fixed English search aliases so commands always match regardless of locale. */
  aliases: string[];
};

export const SLASH_COMMANDS: readonly SlashCommandSpec[] = [
  { id: "find", command: "/find", aliases: ["find", "search", "locate"] },
  { id: "outline", command: "/outline", aliases: ["outline", "toc", "index"] },
  { id: "export", command: "/export", aliases: ["export", "download", "markdown", "json"] },
  { id: "memory", command: "/memory", aliases: ["memory", "remember"] },
  { id: "todos", command: "/todos", aliases: ["todos", "todo", "tasks"] },
  { id: "new", command: "/new", aliases: ["new", "create", "start"] },
  { id: "stop", command: "/stop", aliases: ["stop", "cancel", "abort", "halt"] },
  { id: "clear", command: "/clear", aliases: ["clear", "reset", "empty"] },
] as const;

export type SlashTriggerMatch = {
  /** Start index of the `/` character in the draft string. */
  start: number;
  /** End index (cursor position) in the draft string. */
  end: number;
  /** Filter query typed immediately after `/`. */
  query: string;
};

/**
 * Detects an active slash-command trigger at the start of the composer or at
 * the start of the current line (after `\n`), with no spaces or extra slashes
 * between `/` and the caret.
 */
export function detectSlashTrigger(draft: string, cursor: number): SlashTriggerMatch | null {
  const safeCursor = Math.max(0, Math.min(cursor, draft.length));
  const before = draft.slice(0, safeCursor);
  const match = before.match(/(?:^|\n)\/([^\s/]*)$/);
  if (!match) return null;
  const query = match[1] ?? "";
  const start = safeCursor - query.length - 1;
  return { start, end: safeCursor, query };
}

/**
 * Removes the slash command token from the draft while preserving any text
 * before or after it.
 */
export function stripSlashTrigger(draft: string, match: SlashTriggerMatch): string {
  const before = draft.slice(0, match.start);
  const after = draft.slice(match.end);
  // If the slash command was on its own line after previous text, avoid leaving a dangling newline.
  if (before.endsWith("\n") && !after) {
    return before.slice(0, -1);
  }
  return before + after;
}

export type LocalizedSlashCommand = SlashCommandSpec & {
  label: string;
  description: string;
  keywords: string;
};

export function filterSlashCommands(
  commands: readonly LocalizedSlashCommand[],
  query: string,
  availability: { canStop?: boolean; canToggleMemory?: boolean },
): LocalizedSlashCommand[] {
  const q = query.trim().toLowerCase();
  return commands.filter((cmd) => {
    if (cmd.id === "stop" && !availability.canStop) return false;
    if (cmd.id === "memory" && availability.canToggleMemory === false) return false;
    if (!q) return true;
    const searchable = [
      cmd.id,
      cmd.command,
      ...cmd.aliases,
      cmd.label,
      cmd.description,
      cmd.keywords,
    ]
      .join(" ")
      .toLowerCase();
    return searchable.includes(q);
  });
}

// ============================================================================
// Sent Message History Recall
// ============================================================================

/**
 * Extracts user-authored messages in the current channel from most recent to
 * oldest, collapsing consecutive exact duplicates.
 */
export function extractUserMessageHistory(
  messages: readonly Pick<ChatMessage, "sender" | "content">[],
  initialMessage?: string,
): string[] {
  const chronological: string[] = [];
  if (initialMessage?.trim()) {
    chronological.push(initialMessage.trim());
  }
  for (const msg of messages) {
    if (msg.sender.type !== "user") continue;
    const text = msg.content.trim();
    if (!text) continue;
    chronological.push(text);
  }
  const recentFirst: string[] = [];
  for (let i = chronological.length - 1; i >= 0; i--) {
    const item = chronological[i];
    if (recentFirst.at(-1) === item) continue;
    recentFirst.push(item);
  }
  return recentFirst;
}

export function isCaretOnFirstLine(
  text: string,
  selectionStart: number,
  selectionEnd: number,
): boolean {
  if (selectionStart !== selectionEnd) return false;
  return !text.slice(0, selectionStart).includes("\n");
}

export function isCaretOnLastLine(
  text: string,
  selectionStart: number,
  selectionEnd: number,
): boolean {
  if (selectionStart !== selectionEnd) return false;
  return !text.slice(selectionEnd).includes("\n");
}

export type HistoryNavigationState = {
  index: number;
  stashedDraft: string;
};

export type HistoryStepResult = {
  handled: boolean;
  nextDraft: string;
  nextState: HistoryNavigationState;
  caretPlacement: "start" | "end";
};

/**
 * Pure state transition for ArrowUp / ArrowDown sent-history recall in the composer.
 */
export function stepMessageHistory(opts: {
  direction: "up" | "down";
  draft: string;
  selectionStart: number;
  selectionEnd: number;
  history: readonly string[];
  state: HistoryNavigationState;
}): HistoryStepResult {
  const { direction, draft, selectionStart, selectionEnd, history, state } = opts;
  const noop: HistoryStepResult = {
    handled: false,
    nextDraft: draft,
    nextState: state,
    caretPlacement: "end",
  };
  if (history.length === 0) return noop;

  if (direction === "up") {
    if (state.index === -1) {
      if (draft.length > 0) return noop;
      const nextDraft = history[0];
      return {
        handled: true,
        nextDraft,
        nextState: { index: 0, stashedDraft: draft },
        caretPlacement: nextDraft.includes("\n") ? "start" : "end",
      };
    }
    if (!isCaretOnFirstLine(draft, selectionStart, selectionEnd)) return noop;
    if (state.index >= history.length - 1) return noop;
    const nextIndex = state.index + 1;
    const nextDraft = history[nextIndex];
    return {
      handled: true,
      nextDraft,
      nextState: { index: nextIndex, stashedDraft: state.stashedDraft },
      caretPlacement: nextDraft.includes("\n") ? "start" : "end",
    };
  }

  // direction === "down"
  if (state.index < 0) return noop;
  if (!isCaretOnLastLine(draft, selectionStart, selectionEnd)) return noop;
  if (state.index === 0) {
    return {
      handled: true,
      nextDraft: state.stashedDraft,
      nextState: { index: -1, stashedDraft: "" },
      caretPlacement: "end",
    };
  }
  const nextIndex = state.index - 1;
  const nextDraft = history[nextIndex];
  return {
    handled: true,
    nextDraft,
    nextState: { index: nextIndex, stashedDraft: state.stashedDraft },
    caretPlacement: "end",
  };
}

// ============================================================================
// Draft Metrics
// ============================================================================

export type DraftMetrics = {
  chars: number;
  lines: number;
  showBadge: boolean;
};

export function computeDraftMetrics(
  text: string,
  thresholds: { minChars?: number; minLines?: number } = {},
): DraftMetrics {
  const minChars = thresholds.minChars ?? 300;
  const minLines = thresholds.minLines ?? 5;
  const chars = Array.from(text).length;
  const lines = text.length === 0 ? 0 : text.split(/\r\n|\r|\n/).length;
  return {
    chars,
    lines,
    showBadge: chars > minChars || lines > minLines,
  };
}

// ============================================================================
// Markdown -> Plain Text & Follow-up Task Builder
// ============================================================================

function isTableDelimiterLine(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes("-")) return false;
  return /^\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)+\|?$/.test(trimmed) ||
    /^\|?\s*:?-{3,}:?\s*\|$/.test(trimmed);
}

function stripInlineMarkdown(text: string): string {
  // Protect inline code spans first so markers inside code remain intact.
  const codeSpans: string[] = [];
  let out = text.replace(/(`+)([\s\S]*?)\1/g, (_m, _ticks: string, body: string) => {
    const idx = codeSpans.push(body) - 1;
    return `\u0000CODE${idx}\u0000`;
  });

  // Images: ![alt](url) -> alt
  out = out.replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1");
  // Links: [label](url "title") -> label
  out = out.replace(/\[([^\]]+)\]\((?:[^()]+|\([^)]*\))*\)/g, "$1");
  // Reference links: [label][ref] -> label
  out = out.replace(/\[([^\]]+)\]\[[^\]]*\]/g, "$1");
  // Autolinks: <https://...> -> https://...
  out = out.replace(/<((?:https?:\/\/|mailto:|polaris:\/\/)[^>]+)>/gi, "$1");
  // Simple inline HTML breaks & tags
  out = out.replace(/<br\s*\/?>/gi, "\n");
  out = out.replace(/<\/?(?:strong|b|em|i|del|s|u|code|span|sub|sup|mark|kbd|summary|details|p|div)\b[^>]*>/gi, "");
  // Bold / italic / strikethrough
  out = out.replace(/\*\*([^*]+)\*\*/g, "$1");
  out = out.replace(/__([^_]+)__/g, "$1");
  out = out.replace(/~~([^~]+)~~/g, "$1");
  out = out.replace(/(^|[^\w*])\*([^*\n]+)\*(?=[^\w*]|$)/g, "$1$2");
  out = out.replace(/(^|[^\w_])_([^_\n]+)_(?=[^\w_]|$)/g, "$1$2");
  // Unescape common markdown backslash escapes
  out = out.replace(/\\([\\`*_{}[\]()#+\-.!|>~])/g, "$1");

  // Restore inline code text
  out = out.replace(/\u0000CODE(\d+)\u0000/g, (_m, idxStr: string) => codeSpans[Number(idxStr)] ?? "");
  return out;
}

/**
 * Strips Markdown formatting into clean plain text while preserving natural
 * prose, code block/inline code contents, and link labels.
 */
export function stripMarkdownToPlainText(markdown: string): string {
  const normalized = markdown.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  const output: string[] = [];

  let inFence = false;
  let fenceChar = "";
  let fenceLen = 0;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fenceMatch = line.match(/^\s*(`{3,}|~{3,})(.*)$/);
    if (fenceMatch) {
      const marker = fenceMatch[1];
      const ch = marker[0];
      if (!inFence) {
        inFence = true;
        fenceChar = ch;
        fenceLen = marker.length;
        continue;
      }
      if (ch === fenceChar && marker.length >= fenceLen && fenceMatch[2].trim() === "") {
        inFence = false;
        fenceChar = "";
        fenceLen = 0;
        continue;
      }
    }

    if (inFence) {
      output.push(line);
      continue;
    }

    const trimmed = line.trim();
    // Skip reference-style link definitions: [id]: https://...
    if (/^\[[^\]]+\]:\s+\S+/.test(trimmed)) {
      continue;
    }
    // Skip horizontal rules
    if (/^(?:[-*_]\s*){3,}$/.test(trimmed)) {
      continue;
    }
    // Skip Markdown table alignment separator lines
    if (isTableDelimiterLine(line)) {
      continue;
    }
    // Table data row: `| col1 | col2 |` -> `col1  col2`
    if (trimmed.startsWith("|") && trimmed.endsWith("|") && trimmed.length > 2) {
      const cells = trimmed
        .slice(1, -1)
        .split("|")
        .map((cell) => stripInlineMarkdown(cell.trim()));
      output.push(cells.join("\t"));
      continue;
    }

    // Strip blockquote prefixes (`> `)
    let clean = line.replace(/^\s*(?:>\s?)+/, "");
    // Strip ATX heading markers (`### Heading`)
    clean = clean.replace(/^\s*#{1,6}\s+/, "");
    // Strip trailing ATX hashes (`Heading ###`)
    clean = clean.replace(/\s+#+\s*$/, "");
    // Strip task list checkboxes (`- [x] ` / `- [ ] `)
    clean = clean.replace(/^(\s*)[-*+]\s+\[[ xX]\]\s+/, "$1");
    // Strip unordered list bullets (`- `, `* `, `+ `) while keeping indentation
    clean = clean.replace(/^(\s*)[-*+]\s+/, "$1");

    output.push(stripInlineMarkdown(clean));
  }

  return output
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/**
 * Builds a concise prefilled task goal for creating a follow-up task from an
 * assistant message, always including the `polaris://conversation/<taskId>` link.
 */
export function buildFollowUpTaskGoal(opts: {
  taskId: string;
  messageText: string;
  prefix: string;
  maxExcerptChars?: number;
}): string {
  const maxExcerptChars = opts.maxExcerptChars ?? 360;
  const link = `polaris://conversation/${opts.taskId}`;
  const header = opts.prefix.includes(link) ? opts.prefix : `${opts.prefix} ${link}`;
  const plain = stripMarkdownToPlainText(opts.messageText)
    .replace(/\n{2,}/g, "\n")
    .trim();
  if (!plain) {
    return `${header}\n\n`;
  }
  const chars = Array.from(plain);
  const excerpt =
    chars.length > maxExcerptChars
      ? `${chars.slice(0, maxExcerptChars - 1).join("").trimEnd()}…`
      : plain;
  const quoted = excerpt
    .split("\n")
    .map((line) => (line.trim() ? `> ${line}` : ">"))
    .join("\n");
  return `${header}\n\n${quoted}\n\n`;
}
