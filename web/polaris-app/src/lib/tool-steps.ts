import type { ChatMessage, ToolStep, ToolStepKind } from "./protocol/generated";
import { toolSummaryLine } from "./chat";
import { t } from "./i18n";

export interface DiffStats {
  added: number;
  removed: number;
}

export interface DiffLine {
  kind: "hunk" | "add" | "del" | "ctx" | "meta";
  text: string;
}

export interface ToolStepView {
  message: ChatMessage;
  tool?: ToolStep;
  kind: ToolStepKind | "unknown";
  intent: string;
  phase: string | null;
  chip: string | null;
  chipTitle: string | null;
  failed: boolean;
  durationLabel: string;
  diffStats: DiffStats | null;
}

export interface PhaseChapter {
  key: string;
  label: string | null;
  steps: ToolStepView[];
  hasError: boolean;
  unhealed: boolean;
  healed: boolean;
  linesChanged: number;
}

export function parseDiffLines(diff: string): DiffLine[] {
  return diff.split("\n").map((line) => {
    if (line.startsWith("@@ ") && line.includes(" @@")) {
      return { kind: "hunk", text: line };
    }
    if (line.startsWith("+++") || line.startsWith("---") || line.startsWith("... (")) {
      return { kind: "meta", text: line };
    }
    if (line.startsWith("+")) {
      return { kind: "add", text: line };
    }
    if (line.startsWith("-")) {
      return { kind: "del", text: line };
    }
    return { kind: "ctx", text: line };
  });
}

export function computeDiffStats(diff?: string): DiffStats | null {
  if (!diff) return null;
  let added = 0;
  let removed = 0;
  for (const line of diff.split("\n")) {
    if (line.startsWith("+") && !line.startsWith("+++")) added += 1;
    else if (line.startsWith("-") && !line.startsWith("---")) removed += 1;
  }
  if (added === 0 && removed === 0) return null;
  return { added, removed };
}

export function formatDuration(ms?: number): string {
  if (ms === undefined || ms === null || !Number.isFinite(ms)) return "";
  if (ms < 1000) return `${Math.max(1, Math.round(ms))}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`;
  const mins = Math.floor(ms / 60_000);
  const secs = Math.round((ms % 60_000) / 1000);
  return `${mins}m${secs}s`;
}

export function toolKindLabel(kind: ToolStepKind | "unknown"): string {
  switch (kind) {
    case "inspect":
      return t("tool.kind.inspect");
    case "read":
      return t("tool.kind.read");
    case "edit":
    case "replace":
      return t("tool.kind.edit");
    case "run":
      return t("tool.kind.run");
    case "delegate":
      return t("tool.kind.delegate");
    case "recall":
      return t("tool.kind.memory");
    case "conversation":
      return t("tool.kind.conversation");
    case "list_models":
      return t("tool.kind.models");
    case "generate_image":
      return t("tool.kind.image");
    default:
      return t("tool.kind.tool");
  }
}

export function shortTargetChip(target: string): string {
  const trimmed = target.trim();
  if (!trimmed || trimmed === "." || trimmed === "./") return ".";
  // Preserve pattern suffix if present, e.g. "src/components (ToolStep)"
  const patternIdx = trimmed.indexOf(" (");
  const pathPart = patternIdx > 0 ? trimmed.slice(0, patternIdx) : trimmed;
  const suffix = patternIdx > 0 ? trimmed.slice(patternIdx) : "";
  const segments = pathPart.replace(/\/+$/, "").split("/").filter(Boolean);
  const leaf = segments.length > 1 ? segments[segments.length - 1] : pathPart;
  const combined = `${leaf}${suffix}`;
  return combined.length > 28 ? `${combined.slice(0, 27)}…` : combined;
}

export function shortCommandChip(command: string): string {
  const compact = command.replace(/\s+/g, " ").trim();
  if (!compact) return "shell";
  // Split compound shell segments to extract meaningful commands instead of leading `cd ...`
  const parts = compact
    .split(/\s*(?:&&|;)\s*/)
    .map((part) => part.trim())
    .filter((part) => part.length > 0 && !part.startsWith("cd "));
  const primary = parts.length > 0 ? parts : [compact];
  if (primary.length === 1) {
    const single = primary[0];
    return single.length > 30 ? `${single.slice(0, 29)}…` : single;
  }
  const heads = primary
    .map((segment) => {
      const tokens = segment.split(/\s+/);
      if (
        tokens.length >= 2 &&
        ["git", "npm", "cargo", "npx", "pnpm", "yarn", "python", "python3", "docker"].includes(
          tokens[0],
        )
      ) {
        return `${tokens[0]} ${tokens[1]}`;
      }
      return tokens[0];
    })
    .filter((head, idx, arr) => head && arr.indexOf(head) === idx)
    .slice(0, 2);
  const joined = heads.join(" · ");
  return joined.length > 30 ? `${joined.slice(0, 29)}…` : joined;
}

const READONLY_COMMANDS = new Set([
  "ls",
  "rg",
  "grep",
  "egrep",
  "fgrep",
  "ag",
  "fd",
  "find",
  "cat",
  "head",
  "tail",
  "awk",
  "wc",
  "pwd",
  "uname",
  "which",
  "stat",
  "file",
  "nl",
  "cut",
  "sort",
  "uniq",
  "tr",
  "echo",
  "printf",
  "ps",
  "lsof",
  "env",
  "printenv",
  "date",
  "tree",
  "realpath",
  "dirname",
  "basename",
  "test",
  "[",
]);

const READONLY_GIT_SUBCOMMANDS = new Set([
  "status",
  "diff",
  "log",
  "show",
  "branch",
  "rev-parse",
  "ls-files",
  "describe",
  "tag",
]);

const VERIFY_BUILD_PATTERNS = [
  /\bcargo\s+(?:test|check|clippy|build|run|bench|package)\b/,
  /\b(?:npm|pnpm|yarn)\s+(?:test|run\s+(?:test|check|build|lint|typecheck|package|verify))\b/,
  /\b(?:npx\s+)?(?:playwright|vitest|jest|pytest|svelte-check|tsc|eslint|mypy|ruff)\b/,
  /\bgit\s+(?:add|commit|push)\b/,
  /\b(?:make|cmake|ninja|docker\s+build)\b/,
  /\bcmp\s+/,
];

function isReadonlySegment(segment: string): boolean {
  const cleaned = segment
    .replace(/^\s*(?:set\s+-[a-zA-Z]+\s*;?\s*)*/, "")
    .replace(/^(?:[A-Za-z_][A-Za-z0-9_]*=\S*\s+)*/, "")
    .trim();
  if (!cleaned) return true;
  if (cleaned.startsWith("cd ")) return true;
  if (/(?:^|[^0-9])>>?(?!&)/.test(cleaned)) return false;

  const tokens = cleaned.split(/\s+/);
  const head = tokens[0];
  if (!head) return true;
  if (READONLY_COMMANDS.has(head)) return true;
  if (head === "sed") {
    return !tokens.some((tok) => tok === "-i" || tok.startsWith("-i"));
  }
  if (head === "git") {
    const sub = tokens.slice(1).find((tok) => !tok.startsWith("-"));
    return Boolean(sub && READONLY_GIT_SUBCOMMANDS.has(sub));
  }
  if (head === "sqlite3") {
    return cleaned.includes("-readonly") || /\b(?:select|pragma)\b/i.test(cleaned);
  }
  return false;
}

function classifyRunCommand(command: string, required?: boolean): string {
  if (required) return t("tool.chapter.verify");
  const compact = command.replace(/\s+/g, " ").trim();
  if (!compact) return t("tool.chapter.run");
  if (VERIFY_BUILD_PATTERNS.some((pattern) => pattern.test(compact))) {
    return t("tool.chapter.verify");
  }
  const segments = compact
    .split(/\s*(?:&&|\|\||;|\|)\s*/)
    .map((part) => part.trim())
    .filter(Boolean);
  if (segments.length > 0 && segments.every(isReadonlySegment)) {
    return t("tool.chapter.investigate");
  }
  return t("tool.chapter.run");
}

function inferAutoPhase(step: ToolStepView): string {
  switch (step.kind) {
    case "inspect":
    case "read":
    case "recall":
    case "list_models":
      return t("tool.chapter.investigate");
    case "edit":
    case "replace":
    case "generate_image":
      return t("tool.chapter.edit");
    case "delegate":
    case "conversation":
      return t("tool.chapter.delegate");
    case "run":
      return classifyRunCommand(step.tool?.command ?? "", step.tool?.required);
    default:
      return t("tool.chapter.steps");
  }
}

export function toStepView(message: ChatMessage): ToolStepView {
  const tool = message.tool;
  if (!tool) {
    return {
      message,
      tool: undefined,
      kind: "unknown",
      intent: toolSummaryLine(message.content),
      phase: null,
      chip: null,
      chipTitle: null,
      failed: false,
      durationLabel: "",
      diffStats: null,
    };
  }
  const intent =
    tool.intent.trim() ||
    (tool.target ? `${toolKindLabel(tool.kind)} ${tool.target}` : toolKindLabel(tool.kind));
  const chip = tool.command
    ? shortCommandChip(tool.command)
    : tool.target
      ? shortTargetChip(tool.target)
      : null;
  const chipTitle = tool.command ?? tool.target ?? null;
  const failed = Boolean(
    tool.error || (tool.exit_code !== undefined && tool.exit_code !== 0),
  );
  return {
    message,
    tool,
    kind: tool.kind,
    intent,
    phase: tool.phase?.trim() || null,
    chip,
    chipTitle,
    failed,
    durationLabel: formatDuration(tool.duration_ms),
    diffStats: computeDiffStats(tool.diff),
  };
}

const AUTO_GROUP_MIN_STEPS = 4;

export function groupToolChapters(messages: ChatMessage[]): PhaseChapter[] {
  const views = messages.map(toStepView);
  const explicitPhases = views.some((step) => step.phase !== null);
  const autoGroup = !explicitPhases && views.length >= AUTO_GROUP_MIN_STEPS;

  const chapters: PhaseChapter[] = [];
  for (const step of views) {
    const label = explicitPhases ? step.phase : autoGroup ? inferAutoPhase(step) : null;
    const prev = chapters[chapters.length - 1];
    if (prev && prev.label === label) {
      prev.steps.push(step);
    } else {
      chapters.push({
        key: `${chapters.length}:${label ?? "_"}`,
        label,
        steps: [step],
        hasError: false,
        unhealed: false,
        healed: false,
        linesChanged: 0,
      });
    }
  }
  for (const chapter of chapters) {
    chapter.hasError = chapter.steps.some((step) => step.failed);
    const last = chapter.steps[chapter.steps.length - 1];
    chapter.unhealed = Boolean(last?.failed);
    chapter.healed = chapter.hasError && !chapter.unhealed;
    chapter.linesChanged = chapter.steps.reduce(
      (sum, step) => sum + (step.tool?.lines_changed ?? 0),
      0,
    );
  }
  return chapters;
}

export function hasNamedPhases(chapters: PhaseChapter[]): boolean {
  return chapters.some((chapter) => chapter.label !== null);
}
