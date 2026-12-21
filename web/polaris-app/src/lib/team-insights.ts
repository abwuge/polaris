import type { AgentId, AgentNode, Event, TaskRow } from "./protocol/generated";

export type TeamStatusFilter = "all" | "running" | "waiting" | "failed" | "succeeded";
export type QualityFilter = "all" | "rejected" | "passed";
export type UsageSortKey = "recent" | "tokens" | "cache_rate" | "calls";

export interface TokenUsageLike {
  input_tokens: number;
  output_tokens: number;
  cached_input_tokens?: number | null;
}

export interface TokenCacheMetrics {
  input: number;
  output: number;
  total: number;
  cached: number;
  uncached: number;
  unknown: number;
  knownInput: number;
  cacheHitRatePct: number | null;
}

export interface AgentActivitySnapshot {
  metrics: TokenCacheMetrics;
  latestModel: string;
  latestSummary: string;
  latestStatus: string | null;
}

export interface TeamStatusCounts {
  total: number;
  running: number;
  waiting: number;
  failed: number;
  succeeded: number;
}

export interface RoleSearchMeta {
  displayName: string;
  roleLabel: string;
  model: string;
  summary: string;
}

export interface FilteredRoleTree {
  isFiltered: boolean;
  matchedAgentIds: Set<AgentId>;
  matchedTaskIds: Set<string>;
  visibleAgentIds: Set<AgentId>;
  visibleTaskIds: Set<string>;
  autoExpandedIds: Set<AgentId>;
  matchedCount: number;
}

export interface CheckBadge {
  label: string;
  command: string;
  state: "pass" | "fail" | "neutral";
}

export interface EvidenceGroups {
  files: string[];
  details: string[];
  legacyEventCount: number;
  summaryCount: number;
}

export interface QualitySummary {
  total: number;
  passed: number;
  rejected: number;
}

export interface QualityReviewMarkdownInput {
  round: number;
  passed: boolean;
  subjectName: string;
  subjectId: string;
  timestamp: string;
  reason: string;
  checks: readonly string[];
  criteria: readonly string[];
  files: readonly string[];
  details: readonly string[];
  legacyEventCount: number;
  labels: {
    roundPrefix: string;
    verdict: string;
    subject: string;
    time: string;
    reasonHeading: string;
    noReason: string;
    checksHeading: string;
    criteriaHeading: string;
    changedFilesHeading: string;
    traceHeading: string;
    legacyEventTrace?: string;
  };
}

export interface UsageGroupSortable {
  key: string;
  input: number;
  output: number;
  cached: number;
  unknown: number;
  callCount: number;
  latestSeq: number;
}

export interface UsageAggregateSummary {
  totalInput: number;
  totalOutput: number;
  totalTokens: number;
  totalCached: number;
  totalUncached: number;
  totalUnknown: number;
  knownInput: number;
  totalCalls: number;
  cacheHitRatePct: number | null;
  cachedPctOfKnown: number;
  uncachedPctOfKnown: number;
}

export interface UsageMarkdownRow {
  model: string;
  config: string;
  calls: string;
  input: string;
  output: string;
  cached: string;
  cacheRate: string;
}

export interface UsageMarkdownLabels {
  model: string;
  config: string;
  calls: string;
  input: string;
  output: string;
  cached: string;
  cacheRate: string;
  total: string;
}

export function computeTokenCacheMetrics(entries: readonly TokenUsageLike[]): TokenCacheMetrics {
  let input = 0;
  let output = 0;
  let cached = 0;
  let unknown = 0;

  for (const entry of entries) {
    const inTok = Math.max(0, Number.isFinite(entry.input_tokens) ? entry.input_tokens : 0);
    const outTok = Math.max(0, Number.isFinite(entry.output_tokens) ? entry.output_tokens : 0);
    input += inTok;
    output += outTok;
    if (entry.cached_input_tokens == null || !Number.isFinite(entry.cached_input_tokens)) {
      unknown += inTok;
    } else {
      cached += Math.min(inTok, Math.max(0, entry.cached_input_tokens));
    }
  }

  const knownInput = Math.max(0, input - unknown);
  const uncached = Math.max(0, knownInput - cached);
  const cacheHitRatePct =
    knownInput > 0 ? Math.min(100, Math.max(0, Math.round((cached / knownInput) * 100))) : null;

  return {
    input,
    output,
    total: input + output,
    cached,
    uncached,
    unknown,
    knownInput,
    cacheHitRatePct,
  };
}

export function buildAgentActivitySnapshots(
  events: readonly Event[],
  allowedAgentIds?: ReadonlySet<AgentId>,
): { byAgent: Map<AgentId, AgentActivitySnapshot>; team: TokenCacheMetrics } {
  const perAgentEntries = new Map<AgentId, TokenUsageLike[]>();
  const latestMeta = new Map<AgentId, { model: string; summary: string; status: string | null }>();
  const allEntries: TokenUsageLike[] = [];

  for (const event of events) {
    if (event.kind.type !== "role_activity") continue;
    const agentId = event.agent_id;
    if (!agentId) continue;
    if (allowedAgentIds && !allowedAgentIds.has(agentId)) continue;

    const usage: TokenUsageLike = {
      input_tokens: event.kind.input_tokens,
      output_tokens: event.kind.output_tokens,
      cached_input_tokens: event.kind.cached_input_tokens,
    };
    allEntries.push(usage);

    let list = perAgentEntries.get(agentId);
    if (!list) {
      list = [];
      perAgentEntries.set(agentId, list);
    }
    list.push(usage);

    latestMeta.set(agentId, {
      model: event.kind.model || "",
      summary: event.kind.summary || "",
      status: event.kind.status || null,
    });
  }

  const byAgent = new Map<AgentId, AgentActivitySnapshot>();
  for (const [agentId, entries] of perAgentEntries) {
    const meta = latestMeta.get(agentId);
    byAgent.set(agentId, {
      metrics: computeTokenCacheMetrics(entries),
      latestModel: meta?.model ?? "",
      latestSummary: meta?.summary ?? "",
      latestStatus: meta?.status ?? null,
    });
  }

  return {
    byAgent,
    team: computeTokenCacheMetrics(allEntries),
  };
}

export function agentStatusBucket(node: Pick<AgentNode, "status">): Exclude<TeamStatusFilter, "all"> {
  if (node.status === "running") return "running";
  if (node.status === "waiting" || node.status === "pending") return "waiting";
  if (node.status === "failed" || node.status === "cancelled") return "failed";
  return "succeeded";
}

export function taskStatusBucket(task: Pick<TaskRow, "status">): Exclude<TeamStatusFilter, "all"> {
  if (task.status === "running") return "running";
  if (task.status === "pending" || task.status === "halted") return "waiting";
  if (task.status === "failed" || task.status === "aborted") return "failed";
  return "succeeded";
}

export function summarizeTeamStatuses(
  nodes: readonly Pick<AgentNode, "status">[],
  tasks: readonly Pick<TaskRow, "status">[] = [],
): TeamStatusCounts {
  const counts: TeamStatusCounts = {
    total: nodes.length + tasks.length,
    running: 0,
    waiting: 0,
    failed: 0,
    succeeded: 0,
  };

  for (const node of nodes) {
    counts[agentStatusBucket(node)] += 1;
  }
  for (const task of tasks) {
    counts[taskStatusBucket(task)] += 1;
  }

  return counts;
}

export function filterRoleTree(
  nodes: readonly AgentNode[],
  tasks: readonly TaskRow[],
  statusFilter: TeamStatusFilter,
  query: string,
  metaByAgent: ReadonlyMap<AgentId, RoleSearchMeta>,
  taskTitle: (task: TaskRow) => string,
): FilteredRoleTree {
  const normalizedQuery = query.trim().toLowerCase();
  const isFiltered = statusFilter !== "all" || normalizedQuery.length > 0;

  const byId = new Map<AgentId, AgentNode>();
  for (const node of nodes) byId.set(node.id, node);

  const matchedAgentIds = new Set<AgentId>();
  const matchedTaskIds = new Set<string>();
  const visibleAgentIds = new Set<AgentId>();
  const visibleTaskIds = new Set<string>();
  const autoExpandedIds = new Set<AgentId>();

  if (!isFiltered) {
    for (const node of nodes) {
      matchedAgentIds.add(node.id);
      visibleAgentIds.add(node.id);
    }
    for (const task of tasks) {
      matchedTaskIds.add(task.id);
      visibleTaskIds.add(task.id);
    }
    return {
      isFiltered: false,
      matchedAgentIds,
      matchedTaskIds,
      visibleAgentIds,
      visibleTaskIds,
      autoExpandedIds,
      matchedCount: matchedAgentIds.size + matchedTaskIds.size,
    };
  }

  const addAncestors = (startId: AgentId | null, expandStart: boolean) => {
    let cursor = startId;
    const seen = new Set<AgentId>();
    if (expandStart && cursor && byId.has(cursor)) {
      visibleAgentIds.add(cursor);
      autoExpandedIds.add(cursor);
      seen.add(cursor);
      cursor = byId.get(cursor)!.parent_id;
    }
    while (cursor && !seen.has(cursor)) {
      const parent = byId.get(cursor);
      if (!parent) break;
      seen.add(cursor);
      visibleAgentIds.add(parent.id);
      autoExpandedIds.add(parent.id);
      cursor = parent.parent_id;
    }
  };

  for (const node of nodes) {
    const statusOk = statusFilter === "all" || agentStatusBucket(node) === statusFilter;
    if (!statusOk) continue;

    let queryOk = true;
    if (normalizedQuery) {
      const meta = metaByAgent.get(node.id);
      const haystack = [
        meta?.displayName ?? "",
        node.title,
        node.role,
        meta?.roleLabel ?? "",
        meta?.model ?? "",
        node.model_binding?.model_override ?? "",
        node.model_binding?.reasoning_effort ?? "",
        meta?.summary ?? "",
        node.result,
      ]
        .join("\n")
        .toLowerCase();
      queryOk = haystack.includes(normalizedQuery);
    }

    if (queryOk) {
      matchedAgentIds.add(node.id);
      visibleAgentIds.add(node.id);
      addAncestors(node.parent_id, false);
    }
  }

  for (const task of tasks) {
    const statusOk = statusFilter === "all" || taskStatusBucket(task) === statusFilter;
    if (!statusOk) continue;

    let queryOk = true;
    if (normalizedQuery) {
      const haystack = [taskTitle(task), task.title ?? "", task.goal_text].join("\n").toLowerCase();
      queryOk = haystack.includes(normalizedQuery);
    }

    if (queryOk) {
      matchedTaskIds.add(task.id);
      visibleTaskIds.add(task.id);
      if (task.owner?.agent_id) {
        addAncestors(task.owner.agent_id, true);
      }
    }
  }

  return {
    isFiltered: true,
    matchedAgentIds,
    matchedTaskIds,
    visibleAgentIds,
    visibleTaskIds,
    autoExpandedIds,
    matchedCount: matchedAgentIds.size + matchedTaskIds.size,
  };
}

export function countSubtreeDescendants(
  commandNodes: readonly AgentNode[],
  tasks: readonly TaskRow[],
  nodeId: AgentId,
): number {
  const childrenByParent = new Map<AgentId, AgentId[]>();
  for (const node of commandNodes) {
    if (!node.parent_id) continue;
    let list = childrenByParent.get(node.parent_id);
    if (!list) {
      list = [];
      childrenByParent.set(node.parent_id, list);
    }
    list.push(node.id);
  }

  const taskCountByOwner = new Map<AgentId, number>();
  for (const task of tasks) {
    const ownerId = task.owner?.agent_id;
    if (!ownerId) continue;
    taskCountByOwner.set(ownerId, (taskCountByOwner.get(ownerId) ?? 0) + 1);
  }

  const visited = new Set<AgentId>([nodeId]);
  const stack: AgentId[] = [nodeId];
  let total = 0;

  while (stack.length > 0) {
    const current = stack.pop()!;
    total += taskCountByOwner.get(current) ?? 0;
    const children = childrenByParent.get(current);
    if (!children) continue;
    for (const childId of children) {
      if (visited.has(childId)) continue;
      visited.add(childId);
      total += 1;
      stack.push(childId);
    }
  }

  return total;
}

const CHECK_EXIT_SUFFIX_RE =
  /(?:\s*[（(]\s*(?:退出码[：:]\s*|exit(?:\s+code)?[:\s]+)-?\d+\s*[)）])\s*$/i;

export function extractCheckCommand(entry: string): string {
  const trimmed = entry.trim();
  const stripped = trimmed.replace(CHECK_EXIT_SUFFIX_RE, "").trim();
  return stripped || trimmed;
}

export function parseCheckBadge(entry: string): CheckBadge {
  const match = entry.match(/(?:退出码[：:]\s*|exit(?:\s+code)?[:\s]+)(-?\d+)/i);
  const command = extractCheckCommand(entry);
  if (!match) return { label: entry, command, state: "neutral" };
  return { label: entry, command, state: Number(match[1]) === 0 ? "pass" : "fail" };
}

export function partitionEvidence(entries: readonly string[]): EvidenceGroups {
  const files: string[] = [];
  const details: string[] = [];
  let legacyEventCount = 0;

  for (const raw of entries) {
    const item = raw.trim();
    if (!item) continue;
    if (/^事件\s*#\d+$/.test(item)) {
      legacyEventCount += 1;
    } else if (/^(added|modified|deleted|removed|renamed|changed):/i.test(item)) {
      files.push(item);
    } else {
      details.push(item);
    }
  }

  const summaryCount = files.length + details.length + (legacyEventCount > 0 ? 1 : 0);
  return { files, details, legacyEventCount, summaryCount };
}

export function summarizeQualityReviews(
  reviews: readonly { kind: { passed: boolean } }[],
): QualitySummary {
  let passed = 0;
  let rejected = 0;
  for (const item of reviews) {
    if (item.kind.passed) passed += 1;
    else rejected += 1;
  }
  return { total: reviews.length, passed, rejected };
}

export function filterQualityReviews<T extends { kind: { passed: boolean } }>(
  reviews: readonly T[],
  filter: QualityFilter,
): T[] {
  if (filter === "all") return [...reviews];
  const wantPassed = filter === "passed";
  return reviews.filter((item) => item.kind.passed === wantPassed);
}

export function formatQualityReviewMarkdown(input: QualityReviewMarkdownInput): string {
  const { labels } = input;
  const lines: string[] = [];

  lines.push(`## ${labels.roundPrefix}${labels.verdict}`);
  lines.push("");
  const subjectText =
    input.subjectName && input.subjectName !== input.subjectId
      ? `${input.subjectName} (\`${input.subjectId}\`)`
      : input.subjectName || input.subjectId;
  lines.push(`- **${labels.subject.replace(/[:：\s]+$/, "")}**: ${subjectText}`);
  if (input.timestamp) {
    lines.push(`- **${labels.time}**: ${input.timestamp}`);
  }

  lines.push("");
  lines.push(`### ${labels.reasonHeading}`);
  lines.push(input.reason.trim() || labels.noReason);

  if (input.checks.length > 0) {
    lines.push("");
    lines.push(`### ${labels.checksHeading}`);
    for (const check of input.checks) {
      lines.push(`- \`${check}\``);
    }
  }

  if (input.criteria.length > 0) {
    lines.push("");
    lines.push(`### ${labels.criteriaHeading}`);
    for (const criterion of input.criteria) {
      lines.push(`- ${criterion}`);
    }
  }

  if (input.files.length > 0) {
    lines.push("");
    lines.push(`### ${labels.changedFilesHeading}`);
    for (const file of input.files) {
      lines.push(`- \`${file}\``);
    }
  }

  if (input.details.length > 0 || (input.legacyEventCount > 0 && labels.legacyEventTrace)) {
    lines.push("");
    lines.push(`### ${labels.traceHeading}`);
    for (const detail of input.details) {
      lines.push(`- ${detail}`);
    }
    if (input.legacyEventCount > 0 && labels.legacyEventTrace) {
      lines.push(`- ${labels.legacyEventTrace}`);
    }
  }

  return lines.join("\n");
}

export function computeGroupCacheHitRate(group: {
  input: number;
  cached: number;
  unknown: number;
}): number | null {
  const knownInput = Math.max(0, group.input - group.unknown);
  if (knownInput <= 0) return null;
  return Math.min(100, Math.max(0, Math.round((group.cached / knownInput) * 100)));
}

export function sortUsageGroups<T extends UsageGroupSortable>(
  groups: readonly T[],
  sortBy: UsageSortKey,
): T[] {
  const copy = [...groups];
  copy.sort((a, b) => {
    if (sortBy === "recent") {
      return b.latestSeq - a.latestSeq;
    }
    if (sortBy === "tokens") {
      const diff = b.input + b.output - (a.input + a.output);
      return diff !== 0 ? diff : b.latestSeq - a.latestSeq;
    }
    if (sortBy === "calls") {
      const callDiff = b.callCount - a.callCount;
      if (callDiff !== 0) return callDiff;
      const tokDiff = b.input + b.output - (a.input + a.output);
      return tokDiff !== 0 ? tokDiff : b.latestSeq - a.latestSeq;
    }
    const rateA = computeGroupCacheHitRate(a);
    const rateB = computeGroupCacheHitRate(b);
    if (rateA === null && rateB === null) return b.latestSeq - a.latestSeq;
    if (rateA === null) return 1;
    if (rateB === null) return -1;
    if (rateB !== rateA) return rateB - rateA;
    if (b.cached !== a.cached) return b.cached - a.cached;
    return b.latestSeq - a.latestSeq;
  });
  return copy;
}

export function summarizeUsageGroups(
  groups: readonly Pick<UsageGroupSortable, "input" | "output" | "cached" | "unknown" | "callCount">[],
): UsageAggregateSummary {
  let totalInput = 0;
  let totalOutput = 0;
  let totalCached = 0;
  let totalUnknown = 0;
  let totalCalls = 0;

  for (const group of groups) {
    totalInput += Math.max(0, group.input);
    totalOutput += Math.max(0, group.output);
    totalCached += Math.max(0, group.cached);
    totalUnknown += Math.max(0, group.unknown);
    totalCalls += Math.max(0, group.callCount);
  }

  const knownInput = Math.max(0, totalInput - totalUnknown);
  const totalUncached = Math.max(0, knownInput - totalCached);
  const cacheHitRatePct =
    knownInput > 0 ? Math.min(100, Math.max(0, Math.round((totalCached / knownInput) * 100))) : null;
  const cachedPctOfKnown =
    knownInput > 0 ? Math.min(100, Math.max(0, (totalCached / knownInput) * 100)) : 0;
  const uncachedPctOfKnown = knownInput > 0 ? Math.max(0, 100 - cachedPctOfKnown) : 0;

  return {
    totalInput,
    totalOutput,
    totalTokens: totalInput + totalOutput,
    totalCached,
    totalUncached,
    totalUnknown,
    knownInput,
    totalCalls,
    cacheHitRatePct,
    cachedPctOfKnown,
    uncachedPctOfKnown,
  };
}

export function computeTokenSharePct(groupTokens: number, totalTokens: number): number {
  if (!Number.isFinite(groupTokens) || !Number.isFinite(totalTokens) || totalTokens <= 0 || groupTokens <= 0) {
    return 0;
  }
  return Math.min(100, Math.max(0, Math.round((groupTokens / totalTokens) * 100)));
}

function escapeMarkdownCell(value: string): string {
  return value.replace(/\|/g, "\\|").replace(/\r?\n/g, " ").trim();
}

export function formatUsageMarkdownTable(
  rows: readonly UsageMarkdownRow[],
  totals: Omit<UsageMarkdownRow, "model" | "config">,
  labels: UsageMarkdownLabels,
): string {
  const header = `| ${escapeMarkdownCell(labels.model)} | ${escapeMarkdownCell(labels.config)} | ${escapeMarkdownCell(labels.calls)} | ${escapeMarkdownCell(labels.input)} | ${escapeMarkdownCell(labels.output)} | ${escapeMarkdownCell(labels.cached)} | ${escapeMarkdownCell(labels.cacheRate)} |`;
  const divider = "| --- | --- | ---: | ---: | ---: | ---: | ---: |";
  const body = rows.map(
    (row) =>
      `| ${escapeMarkdownCell(row.model)} | ${escapeMarkdownCell(row.config || "—")} | ${escapeMarkdownCell(row.calls)} | ${escapeMarkdownCell(row.input)} | ${escapeMarkdownCell(row.output)} | ${escapeMarkdownCell(row.cached)} | ${escapeMarkdownCell(row.cacheRate)} |`,
  );
  const totalRow = `| **${escapeMarkdownCell(labels.total)}** | — | **${escapeMarkdownCell(totals.calls)}** | **${escapeMarkdownCell(totals.input)}** | **${escapeMarkdownCell(totals.output)}** | **${escapeMarkdownCell(totals.cached)}** | **${escapeMarkdownCell(totals.cacheRate)}** |`;

  return [header, divider, ...body, totalRow].join("\n");
}

export async function copyTextWithFallback(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to legacy textarea copy when Clipboard API is unavailable or denied.
  }

  if (typeof document === "undefined" || !document.body) return false;

  const textarea = document.createElement("textarea");
  textarea.value = text;
  textarea.setAttribute("readonly", "");
  textarea.style.position = "fixed";
  textarea.style.opacity = "0";
  textarea.style.pointerEvents = "none";
  document.body.appendChild(textarea);
  textarea.select();

  try {
    return typeof document.execCommand === "function" ? document.execCommand("copy") : false;
  } catch {
    return false;
  } finally {
    textarea.remove();
  }
}
