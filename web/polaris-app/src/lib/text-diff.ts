export type DiffSegmentKind = "equal" | "insert" | "delete";

export interface DiffSegment {
  kind: DiffSegmentKind;
  text: string;
}

export type DiffLineKind = "unchanged" | "added" | "removed";

export interface DiffLine {
  kind: DiffLineKind;
  text: string;
  oldLine: number | null;
  newLine: number | null;
  segments?: DiffSegment[];
}

export interface DiffHunkBlock {
  type: "lines" | "fold";
  lines: DiffLine[];
  startIndex: number;
}

export interface TextDiffResult {
  lines: DiffLine[];
  addedCount: number;
  removedCount: number;
  identical: boolean;
  truncated: boolean;
  totalBeforeLines: number;
  totalAfterLines: number;
}

const MAX_LCS_CELLS = 1_600_000;
const MAX_DIFF_LINES = 6000;

export function normalizeLineEndings(text: string): string {
  return text.replace(/\r\n?/g, "\n");
}

function splitLines(text: string): string[] {
  const normalized = normalizeLineEndings(text);
  if (normalized === "") return [];
  return normalized.split("\n");
}

function tokenizeInline(line: string): string[] {
  // Split into words, whitespace, and punctuation for crisp inline highlights
  const tokens = line.match(/[A-Za-z0-9_\u4e00-\u9fff]+|\s+|[^\sA-Za-z0-9_\u4e00-\u9fff]/g);
  return tokens ?? (line ? [line] : []);
}

function mergeSegments(raw: DiffSegment[]): DiffSegment[] {
  const merged: DiffSegment[] = [];
  for (const seg of raw) {
    if (!seg.text) continue;
    const prev = merged.at(-1);
    if (prev && prev.kind === seg.kind) {
      prev.text += seg.text;
    } else {
      merged.push({ ...seg });
    }
  }
  return merged;
}

export function computeInlineDiff(
  beforeLine: string,
  afterLine: string,
): { before: DiffSegment[]; after: DiffSegment[] } {
  if (beforeLine === afterLine) {
    return {
      before: beforeLine ? [{ kind: "equal", text: beforeLine }] : [],
      after: afterLine ? [{ kind: "equal", text: afterLine }] : [],
    };
  }
  const a = tokenizeInline(beforeLine);
  const b = tokenizeInline(afterLine);
  if (a.length * b.length > 80_000) {
    return {
      before: beforeLine ? [{ kind: "delete", text: beforeLine }] : [],
      after: afterLine ? [{ kind: "insert", text: afterLine }] : [],
    };
  }

  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) {
    prefix++;
  }
  let suffix = 0;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix++;
  }

  const midA = a.slice(prefix, a.length - suffix);
  const midB = b.slice(prefix, b.length - suffix);
  const m = midA.length;
  const n = midB.length;

  const dp = new Int32Array((m + 1) * (n + 1));
  const stride = n + 1;
  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      if (midA[i] === midB[j]) {
        dp[i * stride + j] = dp[(i + 1) * stride + (j + 1)] + 1;
      } else {
        const down = dp[(i + 1) * stride + j];
        const right = dp[i * stride + (j + 1)];
        dp[i * stride + j] = down >= right ? down : right;
      }
    }
  }

  const beforeSegs: DiffSegment[] = [];
  const afterSegs: DiffSegment[] = [];
  if (prefix > 0) {
    const text = a.slice(0, prefix).join("");
    beforeSegs.push({ kind: "equal", text });
    afterSegs.push({ kind: "equal", text });
  }

  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (midA[i] === midB[j]) {
      beforeSegs.push({ kind: "equal", text: midA[i] });
      afterSegs.push({ kind: "equal", text: midB[j] });
      i++;
      j++;
    } else if (dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
      beforeSegs.push({ kind: "delete", text: midA[i] });
      i++;
    } else {
      afterSegs.push({ kind: "insert", text: midB[j] });
      j++;
    }
  }
  while (i < m) {
    beforeSegs.push({ kind: "delete", text: midA[i++] });
  }
  while (j < n) {
    afterSegs.push({ kind: "insert", text: midB[j++] });
  }

  if (suffix > 0) {
    const text = a.slice(a.length - suffix).join("");
    beforeSegs.push({ kind: "equal", text });
    afterSegs.push({ kind: "equal", text });
  }

  return {
    before: mergeSegments(beforeSegs),
    after: mergeSegments(afterSegs),
  };
}

function diffLineSlicesLcs(a: string[], b: string[]): Array<{ kind: DiffLineKind; text: string }> {
  const m = a.length;
  const n = b.length;
  if (m === 0) return b.map((text) => ({ kind: "added", text }));
  if (n === 0) return a.map((text) => ({ kind: "removed", text }));

  // Greedy fallback when matrix would exceed memory/time budget
  if (m * n > MAX_LCS_CELLS) {
    const bIndex = new Map<string, number[]>();
    for (let j = 0; j < n; j++) {
      const list = bIndex.get(b[j]);
      if (list) list.push(j);
      else bIndex.set(b[j], [j]);
    }
    const out: Array<{ kind: DiffLineKind; text: string }> = [];
    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (a[i] === b[j]) {
        out.push({ kind: "unchanged", text: a[i] });
        i++;
        j++;
        continue;
      }
      const candidates = bIndex.get(a[i]);
      const nextJ = candidates?.find((pos) => pos >= j && pos - j <= 32);
      if (nextJ !== undefined) {
        while (j < nextJ) {
          out.push({ kind: "added", text: b[j++] });
        }
        out.push({ kind: "unchanged", text: a[i] });
        i++;
        j++;
      } else {
        out.push({ kind: "removed", text: a[i++] });
      }
    }
    while (i < m) out.push({ kind: "removed", text: a[i++] });
    while (j < n) out.push({ kind: "added", text: b[j++] });
    return out;
  }

  const stride = n + 1;
  const dp = new Int32Array((m + 1) * stride);
  for (let i = m - 1; i >= 0; i--) {
    const row = i * stride;
    const nextRow = (i + 1) * stride;
    for (let j = n - 1; j >= 0; j--) {
      if (a[i] === b[j]) {
        dp[row + j] = dp[nextRow + j + 1] + 1;
      } else {
        const down = dp[nextRow + j];
        const right = dp[row + j + 1];
        dp[row + j] = down >= right ? down : right;
      }
    }
  }

  const out: Array<{ kind: DiffLineKind; text: string }> = [];
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (a[i] === b[j]) {
      out.push({ kind: "unchanged", text: a[i] });
      i++;
      j++;
    } else if (dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
      out.push({ kind: "removed", text: a[i] });
      i++;
    } else {
      out.push({ kind: "added", text: b[j] });
      j++;
    }
  }
  while (i < m) out.push({ kind: "removed", text: a[i++] });
  while (j < n) out.push({ kind: "added", text: b[j++] });
  return out;
}

function attachInlineHighlights(lines: DiffLine[]): void {
  let idx = 0;
  while (idx < lines.length) {
    if (lines[idx].kind !== "removed") {
      idx++;
      continue;
    }
    const removedStart = idx;
    while (idx < lines.length && lines[idx].kind === "removed") idx++;
    const addedStart = idx;
    while (idx < lines.length && lines[idx].kind === "added") idx++;
    const removedCount = addedStart - removedStart;
    const addedCount = idx - addedStart;
    const pairs = Math.min(removedCount, addedCount);
    for (let p = 0; p < pairs; p++) {
      const rem = lines[removedStart + p];
      const add = lines[addedStart + p];
      const inline = computeInlineDiff(rem.text, add.text);
      rem.segments = inline.before;
      add.segments = inline.after;
    }
  }
}

export function computeLineDiff(beforeText: string, afterText: string): TextDiffResult {
  const allA = splitLines(beforeText);
  const allB = splitLines(afterText);
  const truncated = allA.length > MAX_DIFF_LINES || allB.length > MAX_DIFF_LINES;
  const a = truncated ? allA.slice(0, MAX_DIFF_LINES) : allA;
  const b = truncated ? allB.slice(0, MAX_DIFF_LINES) : allB;

  if (a.length === b.length && a.every((line, index) => line === b[index])) {
    return {
      lines: a.map((text, index) => ({
        kind: "unchanged",
        text,
        oldLine: index + 1,
        newLine: index + 1,
      })),
      addedCount: 0,
      removedCount: 0,
      identical: !truncated || normalizeLineEndings(beforeText) === normalizeLineEndings(afterText),
      truncated,
      totalBeforeLines: allA.length,
      totalAfterLines: allB.length,
    };
  }

  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) {
    prefix++;
  }
  let suffix = 0;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix++;
  }

  const lines: DiffLine[] = [];
  let oldLine = 1;
  let newLine = 1;

  for (let i = 0; i < prefix; i++) {
    lines.push({ kind: "unchanged", text: a[i], oldLine: oldLine++, newLine: newLine++ });
  }

  const midOps = diffLineSlicesLcs(a.slice(prefix, a.length - suffix), b.slice(prefix, b.length - suffix));
  let addedCount = 0;
  let removedCount = 0;

  for (const op of midOps) {
    if (op.kind === "unchanged") {
      lines.push({ kind: "unchanged", text: op.text, oldLine: oldLine++, newLine: newLine++ });
    } else if (op.kind === "removed") {
      removedCount++;
      lines.push({ kind: "removed", text: op.text, oldLine: oldLine++, newLine: null });
    } else {
      addedCount++;
      lines.push({ kind: "added", text: op.text, oldLine: null, newLine: newLine++ });
    }
  }

  for (let i = a.length - suffix; i < a.length; i++) {
    lines.push({ kind: "unchanged", text: a[i], oldLine: oldLine++, newLine: newLine++ });
  }

  attachInlineHighlights(lines);

  return {
    lines,
    addedCount,
    removedCount,
    identical: addedCount === 0 && removedCount === 0 && !truncated,
    truncated,
    totalBeforeLines: allA.length,
    totalAfterLines: allB.length,
  };
}

export function buildDiffBlocks(
  lines: DiffLine[],
  contextLines = 3,
  expandedFolds?: Set<number>,
): DiffHunkBlock[] {
  if (lines.length === 0) return [];
  const keep = new Uint8Array(lines.length);
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].kind !== "unchanged") {
      const start = Math.max(0, i - contextLines);
      const end = Math.min(lines.length - 1, i + contextLines);
      for (let k = start; k <= end; k++) keep[k] = 1;
    }
  }

  const blocks: DiffHunkBlock[] = [];
  let i = 0;
  while (i < lines.length) {
    const isKeep = keep[i] === 1;
    const start = i;
    while (i < lines.length && (keep[i] === 1) === isKeep) i++;
    const slice = lines.slice(start, i);
    if (!isKeep && slice.length > 4 && !expandedFolds?.has(start)) {
      blocks.push({ type: "fold", lines: slice, startIndex: start });
    } else {
      const prev = blocks.at(-1);
      if (prev && prev.type === "lines") {
        prev.lines.push(...slice);
      } else {
        blocks.push({ type: "lines", lines: [...slice], startIndex: start });
      }
    }
  }
  return blocks;
}

export function formatUnifiedDiff(
  beforeLabel: string,
  afterLabel: string,
  lines: DiffLine[],
): string {
  const out = [`--- ${beforeLabel}`, `+++ ${afterLabel}`];
  for (const line of lines) {
    const prefix = line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " ";
    out.push(`${prefix}${line.text}`);
  }
  return out.join("\n");
}

export function tryPrettyJsonPair(
  beforeText: string,
  afterText: string,
): { before: string; after: string } | null {
  try {
    const a = JSON.parse(beforeText);
    const b = JSON.parse(afterText);
    return {
      before: JSON.stringify(a, null, 2),
      after: JSON.stringify(b, null, 2),
    };
  } catch {
    return null;
  }
}
