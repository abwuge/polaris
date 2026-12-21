import type {
  MemoryChange,
  MemoryJob,
  MemoryPurpose,
  MemoryRecord,
  MemoryUsage,
} from "./protocol/generated";

export type MemoryStatusFilter =
  | "all"
  | "active"
  | "tentative"
  | "conflict"
  | "archived";

export type MemoryPurposeFilter = "all" | MemoryPurpose;

export type MemorySortBy = "updated" | "recalls" | "confidence";

export type MemoryJobStatusFilter = "all" | "failed" | "running" | "succeeded";

export type MemoryRecordLike = MemoryRecord & {
  locked?: boolean;
};

export interface LibraryFilters {
  scope: string;
  status: MemoryStatusFilter;
  purpose: MemoryPurposeFilter;
  lockedOnly: boolean;
  search: string;
}

export interface StatusCounts {
  all: number;
  conflict: number;
  active: number;
  tentative: number;
  archived: number;
}

export interface PurposeCounts {
  all: number;
  user_preference: number;
  causal_lesson: number;
  design_decision: number;
  source_navigation: number;
}

export interface JobStatusCounts {
  all: number;
  failed: number;
  running: number;
  succeeded: number;
}

export interface HighlightPart {
  text: string;
  match: boolean;
}

export interface DiffDisplayLine {
  kind: "unchanged" | "removed" | "added";
  text: string;
  lineNo: number;
}

export interface SideBySideDiffLines {
  before: DiffDisplayLine[];
  after: DiffDisplayLine[];
  addedCount: number;
  removedCount: number;
}

export const MEMORY_PURPOSES: readonly MemoryPurpose[] = [
  "user_preference",
  "causal_lesson",
  "design_decision",
  "source_navigation",
];

export function isRecordLocked(record: MemoryRecordLike): boolean {
  return Boolean(record.locked);
}

export function isArchivedStatus(status: string): boolean {
  return status === "archived" || status === "deleted";
}

function matchesScope(record: MemoryRecordLike, scopeFilter: string): boolean {
  return scopeFilter === "all" || (record.scope || "global") === scopeFilter;
}

function matchesStatus(
  record: MemoryRecordLike,
  statusFilter: MemoryStatusFilter,
): boolean {
  if (statusFilter === "archived") {
    return isArchivedStatus(record.status);
  }
  if (isArchivedStatus(record.status)) {
    return false;
  }
  if (statusFilter === "all") {
    return true;
  }
  return record.status === statusFilter;
}

function matchesRecordSearch(record: MemoryRecordLike, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const haystack = `${record.title} ${record.content} ${record.scope} ${record.purpose ?? ""}`.toLowerCase();
  return haystack.includes(q);
}

export function computeStatusCounts(
  records: readonly MemoryRecordLike[],
  scopeFilter: string,
): StatusCounts {
  const counts: StatusCounts = {
    all: 0,
    conflict: 0,
    active: 0,
    tentative: 0,
    archived: 0,
  };
  for (const record of records) {
    if (!matchesScope(record, scopeFilter)) continue;
    if (isArchivedStatus(record.status)) {
      counts.archived += 1;
      continue;
    }
    counts.all += 1;
    if (record.status === "conflict") counts.conflict += 1;
    else if (record.status === "active") counts.active += 1;
    else if (record.status === "tentative") counts.tentative += 1;
  }
  return counts;
}

export function computePurposeCounts(
  records: readonly MemoryRecordLike[],
  scopeFilter: string,
  statusFilter: MemoryStatusFilter,
): PurposeCounts {
  const counts: PurposeCounts = {
    all: 0,
    user_preference: 0,
    causal_lesson: 0,
    design_decision: 0,
    source_navigation: 0,
  };
  for (const record of records) {
    if (!matchesScope(record, scopeFilter)) continue;
    if (!matchesStatus(record, statusFilter)) continue;
    counts.all += 1;
    if (record.purpose && record.purpose in counts) {
      counts[record.purpose] += 1;
    }
  }
  return counts;
}

export function computeLockedCount(
  records: readonly MemoryRecordLike[],
  scopeFilter: string,
  statusFilter: MemoryStatusFilter,
  purposeFilter: MemoryPurposeFilter,
): number {
  let count = 0;
  for (const record of records) {
    if (!matchesScope(record, scopeFilter)) continue;
    if (!matchesStatus(record, statusFilter)) continue;
    if (purposeFilter !== "all" && record.purpose !== purposeFilter) continue;
    if (isRecordLocked(record)) count += 1;
  }
  return count;
}

export function hasActiveLibraryFilters(filters: LibraryFilters): boolean {
  return (
    filters.scope !== "all" ||
    filters.status !== "all" ||
    filters.purpose !== "all" ||
    filters.lockedOnly ||
    filters.search.trim().length > 0
  );
}

export function filterAndSortRecords(
  records: readonly MemoryRecordLike[],
  filters: LibraryFilters,
  sortBy: MemorySortBy,
  recallCounts: ReadonlyMap<string, number>,
): MemoryRecordLike[] {
  const filtered = records.filter((record) => {
    if (!matchesStatus(record, filters.status)) return false;
    if (!matchesScope(record, filters.scope)) return false;
    if (filters.purpose !== "all" && record.purpose !== filters.purpose) {
      return false;
    }
    if (filters.lockedOnly && !isRecordLocked(record)) return false;
    if (!matchesRecordSearch(record, filters.search)) return false;
    return true;
  });

  return [...filtered].sort((a, b) => {
    if (sortBy === "recalls") {
      const diff = (recallCounts.get(b.id) ?? 0) - (recallCounts.get(a.id) ?? 0);
      if (diff !== 0) return diff;
    } else if (sortBy === "confidence") {
      const diff = b.confidence - a.confidence;
      if (diff !== 0) return diff;
    }
    return (b.updated_at || b.created_at).localeCompare(
      a.updated_at || a.created_at,
    );
  });
}

export function buildHighlightParts(
  text: string,
  query: string,
): HighlightPart[] {
  if (!text) return [];
  const trimmed = query.trim();
  if (!trimmed) return [{ text, match: false }];

  const lowerText = text.toLowerCase();
  const lowerQuery = trimmed.toLowerCase();
  const parts: HighlightPart[] = [];
  let cursor = 0;
  let index = lowerText.indexOf(lowerQuery, cursor);

  while (index !== -1) {
    if (index > cursor) {
      parts.push({ text: text.slice(cursor, index), match: false });
    }
    const end = index + trimmed.length;
    parts.push({ text: text.slice(index, end), match: true });
    cursor = end;
    index = lowerText.indexOf(lowerQuery, cursor);
  }

  if (cursor < text.length) {
    parts.push({ text: text.slice(cursor), match: false });
  }
  return parts;
}

export function buildExcerptHighlightParts(
  content: string,
  query: string,
  maxChars = 180,
): HighlightPart[] {
  if (!content) return [];
  const trimmed = query.trim();
  if (!trimmed || content.length <= maxChars) {
    return buildHighlightParts(content, trimmed);
  }

  const hit = content.toLowerCase().indexOf(trimmed.toLowerCase());
  if (hit === -1 || hit < Math.floor(maxChars * 0.45)) {
    return buildHighlightParts(content, trimmed);
  }

  const contextBefore = Math.max(24, Math.floor((maxChars - trimmed.length) / 3));
  const start = Math.max(0, hit - contextBefore);
  const end = Math.min(content.length, start + maxChars);
  const prefix = start > 0 ? "…" : "";
  const suffix = end < content.length ? "…" : "";
  return buildHighlightParts(`${prefix}${content.slice(start, end)}${suffix}`, trimmed);
}

const MAX_LCS_CELLS = 250_000;

function splitDiffLines(text: string): string[] {
  const normalized = text.replace(/\r\n?/g, "\n");
  if (normalized === "") return [];
  return normalized.split("\n");
}

export function computeLineDiffPanels(
  beforeText: string | null | undefined,
  afterText: string,
): SideBySideDiffLines {
  const afterLines = splitDiffLines(afterText);
  if (beforeText === null || beforeText === undefined || beforeText === "") {
    return {
      before: [],
      after: afterLines.map((text, idx) => ({
        kind: "added",
        text,
        lineNo: idx + 1,
      })),
      addedCount: afterLines.length,
      removedCount: 0,
    };
  }

  const beforeLines = splitDiffLines(beforeText);
  const m = beforeLines.length;
  const n = afterLines.length;

  let prefix = 0;
  while (prefix < m && prefix < n && beforeLines[prefix] === afterLines[prefix]) {
    prefix += 1;
  }

  let suffix = 0;
  while (
    suffix < m - prefix &&
    suffix < n - prefix &&
    beforeLines[m - 1 - suffix] === afterLines[n - 1 - suffix]
  ) {
    suffix += 1;
  }

  const beforeOut: DiffDisplayLine[] = [];
  const afterOut: DiffDisplayLine[] = [];
  let removedCount = 0;
  let addedCount = 0;

  for (let i = 0; i < prefix; i += 1) {
    beforeOut.push({ kind: "unchanged", text: beforeLines[i], lineNo: i + 1 });
    afterOut.push({ kind: "unchanged", text: afterLines[i], lineNo: i + 1 });
  }

  const midA = beforeLines.slice(prefix, m - suffix);
  const midB = afterLines.slice(prefix, n - suffix);
  const ma = midA.length;
  const mb = midB.length;

  if (ma === 0 || mb === 0 || ma * mb > MAX_LCS_CELLS) {
    for (let i = 0; i < ma; i += 1) {
      beforeOut.push({
        kind: "removed",
        text: midA[i],
        lineNo: prefix + i + 1,
      });
      removedCount += 1;
    }
    for (let j = 0; j < mb; j += 1) {
      afterOut.push({
        kind: "added",
        text: midB[j],
        lineNo: prefix + j + 1,
      });
      addedCount += 1;
    }
  } else {
    const stride = mb + 1;
    const dp = new Int32Array((ma + 1) * stride);
    for (let i = ma - 1; i >= 0; i -= 1) {
      for (let j = mb - 1; j >= 0; j -= 1) {
        if (midA[i] === midB[j]) {
          dp[i * stride + j] = dp[(i + 1) * stride + (j + 1)] + 1;
        } else {
          const down = dp[(i + 1) * stride + j];
          const right = dp[i * stride + (j + 1)];
          dp[i * stride + j] = down >= right ? down : right;
        }
      }
    }

    let i = 0;
    let j = 0;
    while (i < ma && j < mb) {
      if (midA[i] === midB[j]) {
        beforeOut.push({
          kind: "unchanged",
          text: midA[i],
          lineNo: prefix + i + 1,
        });
        afterOut.push({
          kind: "unchanged",
          text: midB[j],
          lineNo: prefix + j + 1,
        });
        i += 1;
        j += 1;
      } else if (dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
        beforeOut.push({
          kind: "removed",
          text: midA[i],
          lineNo: prefix + i + 1,
        });
        removedCount += 1;
        i += 1;
      } else {
        afterOut.push({
          kind: "added",
          text: midB[j],
          lineNo: prefix + j + 1,
        });
        addedCount += 1;
        j += 1;
      }
    }
    while (i < ma) {
      beforeOut.push({
        kind: "removed",
        text: midA[i],
        lineNo: prefix + i + 1,
      });
      removedCount += 1;
      i += 1;
    }
    while (j < mb) {
      afterOut.push({
        kind: "added",
        text: midB[j],
        lineNo: prefix + j + 1,
      });
      addedCount += 1;
      j += 1;
    }
  }

  for (let k = 0; k < suffix; k += 1) {
    const bi = m - suffix + k;
    const ai = n - suffix + k;
    beforeOut.push({ kind: "unchanged", text: beforeLines[bi], lineNo: bi + 1 });
    afterOut.push({ kind: "unchanged", text: afterLines[ai], lineNo: ai + 1 });
  }

  return {
    before: beforeOut,
    after: afterOut,
    addedCount,
    removedCount,
  };
}

export function filterMemoryChanges(
  changes: readonly MemoryChange[],
  query: string,
): MemoryChange[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...changes];
  return changes.filter((change) => {
    const haystack = [
      change.after.title,
      change.after.content,
      change.before?.title ?? "",
      change.before?.content ?? "",
      change.reason,
      change.actor,
      change.after.scope,
    ]
      .join(" ")
      .toLowerCase();
    return haystack.includes(q);
  });
}

export function filterMemoryUsages(
  usages: readonly MemoryUsage[],
  query: string,
): MemoryUsage[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...usages];
  return usages.filter((usage) => {
    const head = `${usage.packet.role} ${usage.packet.scope} ${usage.task_id}`.toLowerCase();
    if (head.includes(q)) return true;
    return usage.packet.items.some((item) =>
      `${item.title} ${item.content} ${item.purpose} ${item.reason}`
        .toLowerCase()
        .includes(q),
    );
  });
}

export function classifyJobStatus(
  status: string,
): "failed" | "running" | "succeeded" | "other" {
  if (status === "failed") return "failed";
  if (status === "running" || status === "queued" || status === "pending") {
    return "running";
  }
  if (status === "succeeded" || status === "completed") return "succeeded";
  return "other";
}

export function computeJobStatusCounts(
  jobs: readonly MemoryJob[],
): JobStatusCounts {
  const counts: JobStatusCounts = {
    all: jobs.length,
    failed: 0,
    running: 0,
    succeeded: 0,
  };
  for (const job of jobs) {
    const bucket = classifyJobStatus(job.status);
    if (bucket !== "other") {
      counts[bucket] += 1;
    }
  }
  return counts;
}

export function filterMemoryJobs(
  jobs: readonly MemoryJob[],
  statusFilter: MemoryJobStatusFilter,
): MemoryJob[] {
  if (statusFilter === "all") return [...jobs];
  return jobs.filter((job) => classifyJobStatus(job.status) === statusFilter);
}

export function relaxFiltersForRecord(
  filters: LibraryFilters,
  record: MemoryRecordLike,
): LibraryFilters {
  const next: LibraryFilters = { ...filters };

  if (!matchesScope(record, next.scope)) {
    next.scope = "all";
  }

  if (isArchivedStatus(record.status)) {
    if (next.status !== "archived") {
      next.status = "archived";
    }
  } else if (next.status !== "all" && next.status !== record.status) {
    next.status = "all";
  }

  if (next.purpose !== "all" && record.purpose !== next.purpose) {
    next.purpose = "all";
  }

  if (next.lockedOnly && !isRecordLocked(record)) {
    next.lockedOnly = false;
  }

  if (next.search.trim() && !matchesRecordSearch(record, next.search)) {
    next.search = "";
  }

  return next;
}
