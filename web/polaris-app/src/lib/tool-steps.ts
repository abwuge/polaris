import type { ChatMessage, CommandTimeout, ToolStep, ToolStepKind } from "./protocol/generated";
import { toolSummaryLine } from "./chat";
import { t } from "./i18n";

export function formatCommandTimeoutSummary({ seconds, shell_exit }: CommandTimeout): string {
  return shell_exit === null
    ? t("tool.timeoutAfter", { seconds })
    : t("tool.timeoutAfterPipes", { seconds, code: shell_exit });
}

export function runExitLabel(tool: ToolStep): string {
  if (tool.timeout) return t("tool.timedOut");
  if (tool.exit_code === 0 && tool.required) return t("tool.passed");
  return t("tool.exitCode", { code: tool.exit_code ?? "" });
}

export interface DiffStats {
  added: number;
  removed: number;
}

export interface DiffLine {
  kind: "hunk" | "add" | "del" | "ctx" | "meta";
  text: string;
  oldLine?: number | null;
  newLine?: number | null;
}

export type ToolStepFilterCategory = "all" | "errors" | "edits" | "commands" | "reads";

export const TOOL_FILTER_MIN_STEPS = 6;
export const TOOL_FILTER_ERROR_MIN_STEPS = 3;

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
  unhealedTimedOut: boolean;
  healed: boolean;
  linesChanged: number;
}

const HUNK_HEADER_RE = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/;

export function parseDiffLines(diff: string): DiffLine[] {
  let oldLine: number | null = null;
  let newLine: number | null = null;

  return diff.split("\n").map((line) => {
    if (line.startsWith("@@ ") && line.includes(" @@")) {
      const match = HUNK_HEADER_RE.exec(line);
      if (match) {
        oldLine = Number.parseInt(match[1], 10);
        newLine = Number.parseInt(match[2], 10);
      } else {
        oldLine = null;
        newLine = null;
      }
      return { kind: "hunk", text: line, oldLine: null, newLine: null };
    }
    if (
      line.startsWith("+++") ||
      line.startsWith("---") ||
      line.startsWith("... (") ||
      line.startsWith("\\ No newline")
    ) {
      return { kind: "meta", text: line, oldLine: null, newLine: null };
    }
    if (line.startsWith("+")) {
      const currentNew = newLine;
      if (newLine !== null) newLine += 1;
      return { kind: "add", text: line, oldLine: null, newLine: currentNew };
    }
    if (line.startsWith("-")) {
      const currentOld = oldLine;
      if (oldLine !== null) oldLine += 1;
      return { kind: "del", text: line, oldLine: currentOld, newLine: null };
    }
    if (oldLine !== null && newLine !== null) {
      const currentOld = oldLine;
      const currentNew = newLine;
      oldLine += 1;
      newLine += 1;
      return { kind: "ctx", text: line, oldLine: currentOld, newLine: currentNew };
    }
    return { kind: "ctx", text: line, oldLine: null, newLine: null };
  });
}

export function shouldShowToolFilterBar(views: ToolStepView[]): boolean {
  if (views.length >= TOOL_FILTER_MIN_STEPS) return true;
  return views.length >= TOOL_FILTER_ERROR_MIN_STEPS && views.some((step) => step.failed);
}

export function matchesToolCategory(
  step: ToolStepView,
  category: ToolStepFilterCategory,
): boolean {
  switch (category) {
    case "all":
      return true;
    case "errors":
      return step.failed;
    case "edits":
      return step.kind === "edit" || step.kind === "replace" || Boolean(step.tool?.diff);
    case "commands":
      return step.kind === "run";
    case "reads":
      return step.kind === "inspect" || step.kind === "read";
  }
}

export function countToolCategories(
  views: ToolStepView[],
): Record<ToolStepFilterCategory, number> {
  const counts: Record<ToolStepFilterCategory, number> = {
    all: views.length,
    errors: 0,
    edits: 0,
    commands: 0,
    reads: 0,
  };
  for (const step of views) {
    if (matchesToolCategory(step, "errors")) counts.errors += 1;
    if (matchesToolCategory(step, "edits")) counts.edits += 1;
    if (matchesToolCategory(step, "commands")) counts.commands += 1;
    if (matchesToolCategory(step, "reads")) counts.reads += 1;
  }
  return counts;
}

export function matchesToolQuery(
  step: ToolStepView,
  query: string,
  chapterLabel?: string | null,
): boolean {
  const needle = query.trim().toLowerCase();
  if (!needle) return true;
  const fields = [
    step.intent,
    step.chip,
    step.tool?.target,
    step.tool?.command,
    step.phase,
    chapterLabel ?? null,
    step.tool?.error,
  ];
  return fields.some((value) => Boolean(value && value.toLowerCase().includes(needle)));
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
    case "critique":
      return t("tool.kind.critique");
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
    case "plugin_tool":
      return t("tool.kind.plugin_tool");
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
  "cat",
  "head",
  "tail",
  "awk",
  "wc",
  "pwd",
  "uname",
  "which",
  "whereis",
  "where",
  "type",
  "command",
  "stat",
  "file",
  "nl",
  "cut",
  "paste",
  "sort",
  "uniq",
  "tr",
  "echo",
  "printf",
  "ps",
  "pgrep",
  "lsof",
  "env",
  "printenv",
  "date",
  "tree",
  "realpath",
  "readlink",
  "dirname",
  "basename",
  "test",
  "[",
  "[[",
  "true",
  "false",
  ":",
  "id",
  "whoami",
  "hostname",
  "sw_vers",
  "arch",
  "nproc",
  "sysctl",
  "df",
  "du",
  "free",
  "uptime",
  "jq",
  "yq",
  "strings",
  "nm",
  "otool",
  "ldd",
  "objdump",
  "readelf",
  "hexdump",
  "xxd",
  "od",
  "shasum",
  "sha256sum",
  "md5",
  "md5sum",
  "cksum",
  "diff",
  "comm",
  "less",
  "more",
  "bat",
  "man",
  "info",
  "dig",
  "nslookup",
  "host",
  "ss",
  "netstat",
  "mdfind",
  "mdls",
  "scutil",
]);

const READONLY_GIT_SUBCOMMANDS = new Set([
  "status",
  "diff",
  "log",
  "show",
  "rev-parse",
  "ls-files",
  "ls-tree",
  "cat-file",
  "for-each-ref",
  "describe",
  "blame",
  "shortlog",
]);

const GIT_OPTIONS_WITH_VALUE = new Set([
  "-C",
  "-c",
  "--git-dir",
  "--work-tree",
  "--namespace",
  "--super-prefix",
  "--config-env",
]);

const READONLY_CLI_SUBCOMMANDS = new Set([
  "version",
  "help",
  "usage",
  "status",
  "info",
  "list",
  "ls",
  "show",
  "describe",
  "inspect",
  "whoami",
  "models",
  "ps",
  "images",
  "logs",
  "view",
  "outdated",
  "freeze",
  "doctor",
  "env",
]);

const READONLY_CLI_FLAGS = new Set([
  "--version",
  "-V",
  "--help",
  "-h",
  "--status",
  "--print-path",
  "--prefix",
]);

const MUTATING_COMMANDS = new Set([
  "rm",
  "rmdir",
  "mv",
  "cp",
  "mkdir",
  "touch",
  "chmod",
  "chown",
  "chgrp",
  "ln",
  "unlink",
  "truncate",
  "tee",
  "dd",
  "mkfs",
  "kill",
  "pkill",
  "killall",
  "sudo",
  "su",
  "install",
]);

const MUTATING_SUBCOMMANDS = new Set([
  "add",
  "apply",
  "checkout",
  "clean",
  "commit",
  "create",
  "delete",
  "deploy",
  "down",
  "edit",
  "exec",
  "init",
  "install",
  "kill",
  "merge",
  "migrate",
  "publish",
  "pull",
  "push",
  "rebase",
  "remove",
  "reset",
  "restart",
  "revert",
  "rm",
  "rmi",
  "set",
  "start",
  "stash",
  "stop",
  "switch",
  "uninstall",
  "up",
  "update",
  "upgrade",
  "write",
]);

const SUBCOMMAND_TOOL_HEADS = new Set([
  "npm",
  "pnpm",
  "yarn",
  "bun",
  "pip",
  "pip3",
  "cargo",
  "brew",
  "apt",
  "apt-get",
  "docker",
  "kubectl",
  "launchctl",
  "rustup",
]);

const VERIFY_BUILD_PATTERNS = [
  /\bcargo\s+(?:test|check|clippy|build|run|bench|package)\b/,
  /\b(?:npm|pnpm|yarn)\s+(?:test|run\s+(?:test|check|build|lint|typecheck|package|verify))\b/,
  /\b(?:npx\s+)?(?:playwright|vitest|jest|pytest|svelte-check|tsc|eslint|mypy|ruff)\b/,
  /\bgit\s+(?:add|commit|push)\b/,
  /\b(?:make|cmake|ninja|docker\s+build)\b/,
  /\bcmp\s+/,
];

const INVESTIGATE_INTENT_PATTERN =
  /排查|检查|查看|探测|探查|查询|搜索|查找|定位|核对|读取|列出|获取|分析|诊断|只读|打印|确认.*(?:版本|路径|状态|存在|返回|输出|配置|是否)|\b(?:inspect|investigate|check|probe|query|search|find|locate|read|list|show|diagnose|explore|discover|print|dump|fetch|get|verify\s+(?:whether|if)|see\s+if|read-only)\b/i;

const NON_INVESTIGATE_INTENT_PATTERN =
  /修改|编辑|写入|更新|替换|删除|移除|清理|创建|新建|生成|安装|卸载|构建|打包|编译|运行测试|执行测试|跑测试|单测|回归测试|提交|推送|合并|发布|部署|重启|启动服务|停止服务|修复|格式化|迁移|初始化|\b(?:edit|modify|write|update|replace|delete|remove|clean|create|generate|install|uninstall|build|bundle|package|compile|run\s+tests?|test\s+suite|unit\s+test|e2e|commit|push|merge|rebase|deploy|publish|restart|start\s+server|stop\s+server|fix|format|migrate|init|bootstrap)\b/i;

function splitShellSegments(command: string): string[] {
  const segments: string[] = [];
  let current = "";
  let inSingle = false;
  let inDouble = false;
  let escaped = false;

  const flush = () => {
    const trimmed = current.trim();
    if (trimmed) segments.push(trimmed);
    current = "";
  };

  for (let i = 0; i < command.length; i += 1) {
    const ch = command[i];
    if (escaped) {
      current += ch;
      escaped = false;
      continue;
    }
    if (!inSingle && ch === "\\") {
      current += ch;
      escaped = true;
      continue;
    }
    if (!inDouble && ch === "'") {
      inSingle = !inSingle;
      current += ch;
      continue;
    }
    if (!inSingle && ch === '"') {
      inDouble = !inDouble;
      current += ch;
      continue;
    }
    if (!inSingle && !inDouble) {
      if ((ch === "&" && command[i + 1] === "&") || (ch === "|" && command[i + 1] === "|")) {
        flush();
        i += 1;
        continue;
      }
      if (ch === ";" || ch === "|" || ch === "\n") {
        flush();
        continue;
      }
    }
    current += ch;
  }
  flush();
  return segments;
}

function stripQuotedStrings(input: string): string {
  let out = "";
  let inSingle = false;
  let inDouble = false;
  let escaped = false;

  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (!inSingle && ch === "\\") {
      if (inDouble) {
        escaped = true;
      } else {
        out += ch;
      }
      continue;
    }
    if (!inDouble && ch === "'") {
      inSingle = !inSingle;
      continue;
    }
    if (!inSingle && ch === '"') {
      inDouble = !inDouble;
      continue;
    }
    if (!inSingle && !inDouble) {
      out += ch;
    }
  }
  return out;
}

function hasFileWriteRedirect(segment: string): boolean {
  const unquoted = stripQuotedStrings(segment)
    .replace(/\d*>&(?:\d+|-)/g, " ")
    .replace(/(?:&|\d*)?>>?\s*\/dev\/null\b/g, " ");
  return />>?/.test(unquoted);
}

function cleanSegmentPrefix(segment: string): string {
  return segment
    .replace(/^\s*(?:set\s+-[a-zA-Z]+\s*;?\s*)*/, "")
    .replace(/^(?:[A-Za-z_][A-Za-z0-9_]*=\S*\s+)*/, "")
    .trim();
}

function commandBasename(token: string): string {
  const slash = token.lastIndexOf("/");
  return slash >= 0 ? token.slice(slash + 1) : token;
}

function extractGitSubcommand(tokens: string[]): { sub: string | null; index: number } {
  for (let i = 1; i < tokens.length; i += 1) {
    const tok = tokens[i];
    if (GIT_OPTIONS_WITH_VALUE.has(tok)) {
      i += 1;
      continue;
    }
    if (tok.startsWith("-")) continue;
    return { sub: tok, index: i };
  }
  return { sub: null, index: -1 };
}

function isReadonlyGitCommand(tokens: string[]): boolean {
  const { sub, index } = extractGitSubcommand(tokens);
  if (!sub) {
    return tokens.slice(1).some((tok) => READONLY_CLI_FLAGS.has(tok) || tok === "-v");
  }
  if (READONLY_GIT_SUBCOMMANDS.has(sub)) return true;
  const rest = tokens.slice(index + 1);
  if (sub === "branch") {
    if (rest.some((tok) => /^-(?:[dDmMcC]|-delete|-move|-copy)$/.test(tok))) return false;
    return rest.length === 0 || rest.includes("--list") || rest.includes("-l") || rest.every((tok) => tok.startsWith("-"));
  }
  if (sub === "tag") {
    if (rest.some((tok) => /^-(?:[dasf]|-delete|-annotate|-sign|-force)$/.test(tok))) return false;
    return rest.length === 0 || rest.includes("--list") || rest.includes("-l") || rest.every((tok) => tok.startsWith("-"));
  }
  if (sub === "remote") {
    return (
      rest.length === 0 ||
      rest.every((tok) => tok === "-v" || tok === "--verbose") ||
      rest[0] === "show" ||
      rest[0] === "get-url"
    );
  }
  if (sub === "worktree") return rest[0] === "list";
  if (sub === "config") {
    return rest.some(
      (tok) =>
        tok === "--get" ||
        tok === "--get-all" ||
        tok === "--list" ||
        tok === "-l" ||
        tok === "--show-origin",
    );
  }
  return false;
}

function isReadonlySegment(segment: string): boolean {
  const cleaned = cleanSegmentPrefix(segment);
  if (!cleaned) return true;
  if (cleaned === "cd" || cleaned.startsWith("cd ")) return true;
  if (hasFileWriteRedirect(cleaned)) return false;

  const tokens = cleaned.split(/\s+/);
  const head = tokens[0];
  if (!head) return true;
  const headBase = commandBasename(head);

  if (READONLY_COMMANDS.has(headBase)) return true;
  if (headBase === "find") {
    return !tokens.some(
      (tok) =>
        tok === "-delete" ||
        tok === "-exec" ||
        tok === "-execdir" ||
        tok === "-ok" ||
        tok === "-okdir",
    );
  }
  if (headBase === "sed") {
    return !tokens.some((tok) => tok === "-i" || tok.startsWith("-i"));
  }
  if (headBase === "git") {
    return isReadonlyGitCommand(tokens);
  }
  if (headBase === "sqlite3") {
    return cleaned.includes("-readonly") || /\b(?:select|pragma)\b/i.test(cleaned);
  }
  if (headBase === "defaults") {
    return tokens[1] === "read" || tokens[1] === "domains" || tokens[1] === "find";
  }
  if (headBase === "launchctl") {
    return tokens[1] === "list" || tokens[1] === "print";
  }
  if (MUTATING_COMMANDS.has(headBase)) return false;

  const args = tokens.slice(1);
  if (args.some((tok) => MUTATING_SUBCOMMANDS.has(tok))) return false;
  if (args.some((tok) => READONLY_CLI_FLAGS.has(tok))) return true;
  if (tokens.length === 2 && tokens[1] === "-v") return true;
  const sub = args.find((tok) => !tok.startsWith("-"));
  if (sub && READONLY_CLI_SUBCOMMANDS.has(sub)) return true;
  return false;
}

function isClearlyMutatingSegment(segment: string): boolean {
  const cleaned = cleanSegmentPrefix(segment);
  if (!cleaned || cleaned === "cd" || cleaned.startsWith("cd ")) return false;
  if (hasFileWriteRedirect(cleaned)) return true;

  const tokens = cleaned.split(/\s+/);
  const head = tokens[0];
  if (!head) return false;
  const headBase = commandBasename(head);

  if (MUTATING_COMMANDS.has(headBase)) return true;
  if (headBase === "sed" && tokens.some((tok) => tok === "-i" || tok.startsWith("-i"))) {
    return true;
  }
  if (headBase === "git") {
    const { sub } = extractGitSubcommand(tokens);
    return Boolean(sub && !READONLY_GIT_SUBCOMMANDS.has(sub) && MUTATING_SUBCOMMANDS.has(sub));
  }
  if (SUBCOMMAND_TOOL_HEADS.has(headBase)) {
    const sub = tokens.slice(1).find((tok) => !tok.startsWith("-"));
    return Boolean(sub && MUTATING_SUBCOMMANDS.has(sub));
  }
  return false;
}

function isInvestigateIntent(intent?: string): boolean {
  const trimmed = intent?.trim();
  if (!trimmed) return false;
  if (NON_INVESTIGATE_INTENT_PATTERN.test(trimmed)) return false;
  return INVESTIGATE_INTENT_PATTERN.test(trimmed);
}

function classifyRunCommand(command: string, required?: boolean, intent?: string): string {
  if (required) return t("tool.chapter.verify");
  const compact = command.replace(/\s+/g, " ").trim();
  if (!compact) return t("tool.chapter.run");
  if (VERIFY_BUILD_PATTERNS.some((pattern) => pattern.test(compact))) {
    return t("tool.chapter.verify");
  }
  const segments = splitShellSegments(command);
  if (segments.length > 0 && segments.every(isReadonlySegment)) {
    return t("tool.chapter.investigate");
  }
  if (
    segments.length > 0 &&
    !segments.some(isClearlyMutatingSegment) &&
    isInvestigateIntent(intent)
  ) {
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
    case "critique":
      return t("tool.chapter.investigate");
    case "edit":
    case "replace":
    case "generate_image":
      return t("tool.chapter.edit");
    case "delegate":
    case "conversation":
      return t("tool.chapter.delegate");
    case "run":
      return classifyRunCommand(step.tool?.command ?? "", step.tool?.required, step.intent);
    case "plugin_tool":
      return t("tool.chapter.steps");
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
    tool.timeout || tool.error || (tool.exit_code !== undefined && tool.exit_code !== 0),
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

export function groupToolChapters(views: ToolStepView[]): PhaseChapter[] {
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
        key: step.message.id,
        label,
        steps: [step],
        hasError: false,
        unhealed: false,
        unhealedTimedOut: false,
        healed: false,
        linesChanged: 0,
      });
    }
  }
  for (const chapter of chapters) {
    chapter.hasError = chapter.steps.some((step) => step.failed);
    const last = chapter.steps[chapter.steps.length - 1];
    // Reading a file or running an unrelated check cannot confirm a timed-out command.
    const interrupted = new Set<string>();
    for (const { tool } of chapter.steps) {
      if (tool?.kind !== "run") continue;
      if (tool.timeout) interrupted.add(tool.command ?? "");
      else if (tool.command && tool.exit_code === 0) interrupted.delete(tool.command);
    }
    chapter.unhealedTimedOut = interrupted.size > 0;
    chapter.unhealed = chapter.unhealedTimedOut || Boolean(last?.failed);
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
