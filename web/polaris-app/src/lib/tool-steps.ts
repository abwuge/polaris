import type { ChatMessage, ToolStep, ToolStepKind } from "./protocol/generated";
import { toolSummaryLine } from "./chat";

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
      return "检查";
    case "read":
      return "读取";
    case "edit":
    case "replace":
      return "修改";
    case "run":
      return "运行";
    case "delegate":
      return "委派";
    case "recall":
      return "记忆";
    case "conversation":
      return "对话";
    case "list_models":
      return "模型";
    case "generate_image":
      return "生图";
    default:
      return "工具";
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
  };
}

export function groupToolChapters(messages: ChatMessage[]): PhaseChapter[] {
  const views = messages.map(toStepView);
  const chapters: PhaseChapter[] = [];
  for (const step of views) {
    const prev = chapters[chapters.length - 1];
    if (prev && prev.label === step.phase) {
      prev.steps.push(step);
    } else {
      chapters.push({
        key: `${chapters.length}:${step.phase ?? "_"}`,
        label: step.phase,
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
