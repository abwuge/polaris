// @ts-expect-error Node built-in assertion module for `node --test`
import assert from "node:assert/strict";
// @ts-expect-error Node built-in test runner for `node --test`
import { describe, it } from "node:test";
import type {
  MemoryChange,
  MemoryJob,
  MemoryUsage,
} from "./protocol/generated";
import {
  buildExcerptHighlightParts,
  buildHighlightParts,
  computeJobStatusCounts,
  computeLineDiffPanels,
  computeLockedCount,
  computePurposeCounts,
  computeStatusCounts,
  filterAndSortRecords,
  filterMemoryChanges,
  filterMemoryJobs,
  filterMemoryUsages,
  hasActiveLibraryFilters,
  relaxFiltersForRecord,
  type LibraryFilters,
  type MemoryRecordLike,
// @ts-expect-error Explicit .ts extension is required by Node native TypeScript execution
} from "./memory-panel.ts";

function makeRecord(
  id: string,
  overrides: Partial<MemoryRecordLike> = {},
): MemoryRecordLike {
  return {
    id,
    version: 1,
    scope: "/workspace/app",
    title: `Memory ${id}`,
    content: `Content for ${id}`,
    status: "active",
    confidence: 0.85,
    source_ids: [],
    inference: false,
    scope_reason: "user",
    valid_from: null,
    valid_until: null,
    supersedes: [],
    roles: [],
    created_at: "2026-12-01T10:00:00Z",
    updated_at: "2026-12-01T10:00:00Z",
    paths: [],
    related_ids: [],
    ...overrides,
  };
}

const defaultFilters: LibraryFilters = {
  scope: "all",
  status: "all",
  purpose: "all",
  lockedOnly: false,
  search: "",
};

describe("status, purpose, and locked counts & filtering", () => {
  const records: MemoryRecordLike[] = [
    makeRecord("r1", {
      scope: "global",
      status: "active",
      purpose: "user_preference",
      locked: true,
      confidence: 0.95,
      updated_at: "2026-12-05T10:00:00Z",
    }),
    makeRecord("r2", {
      scope: "/workspace/app",
      status: "tentative",
      purpose: "causal_lesson",
      confidence: 0.65,
      updated_at: "2026-12-04T10:00:00Z",
    }),
    makeRecord("r3", {
      scope: "/workspace/app",
      status: "conflict",
      purpose: "design_decision",
      locked: true,
      confidence: 0.7,
      updated_at: "2026-12-06T10:00:00Z",
    }),
    makeRecord("r4", {
      scope: "/workspace/app",
      status: "archived",
      purpose: "source_navigation",
      confidence: 0.5,
      updated_at: "2026-12-02T10:00:00Z",
    }),
    makeRecord("r5", {
      scope: "global",
      status: "deleted",
      purpose: "user_preference",
      confidence: 0.4,
      updated_at: "2026-12-01T10:00:00Z",
    }),
  ];

  it("computes status counts scoped accurately", () => {
    assert.deepEqual(computeStatusCounts(records, "all"), {
      all: 3,
      conflict: 1,
      active: 1,
      tentative: 1,
      archived: 2,
    });

    assert.deepEqual(computeStatusCounts(records, "/workspace/app"), {
      all: 2,
      conflict: 1,
      active: 0,
      tentative: 1,
      archived: 1,
    });
  });

  it("computes purpose counts and locked count for current scope and status", () => {
    assert.deepEqual(computePurposeCounts(records, "all", "all"), {
      all: 3,
      user_preference: 1,
      causal_lesson: 1,
      design_decision: 1,
      source_navigation: 0,
    });

    assert.deepEqual(computePurposeCounts(records, "all", "archived"), {
      all: 2,
      user_preference: 1,
      causal_lesson: 0,
      design_decision: 0,
      source_navigation: 1,
    });

    assert.equal(computeLockedCount(records, "all", "all", "all"), 2);
    assert.equal(
      computeLockedCount(records, "all", "all", "design_decision"),
      1,
    );
    assert.equal(
      computeLockedCount(records, "/workspace/app", "tentative", "all"),
      0,
    );
  });

  it("filters by status, purpose, lockedOnly, and search with sorting", () => {
    const recalls = new Map<string, number>([
      ["r1", 2],
      ["r2", 8],
      ["r3", 5],
    ]);

    const lockedOnly = filterAndSortRecords(
      records,
      { ...defaultFilters, lockedOnly: true },
      "recalls",
      recalls,
    );
    assert.deepEqual(
      lockedOnly.map((r) => r.id),
      ["r3", "r1"],
    );

    const byPurpose = filterAndSortRecords(
      records,
      { ...defaultFilters, purpose: "causal_lesson" },
      "updated",
      recalls,
    );
    assert.deepEqual(
      byPurpose.map((r) => r.id),
      ["r2"],
    );

    const archived = filterAndSortRecords(
      records,
      { ...defaultFilters, status: "archived" },
      "confidence",
      recalls,
    );
    assert.deepEqual(
      archived.map((r) => r.id),
      ["r4", "r5"],
    );
  });

  it("detects active non-default library filters", () => {
    assert.equal(hasActiveLibraryFilters(defaultFilters), false);
    assert.equal(
      hasActiveLibraryFilters({ ...defaultFilters, search: "   " }),
      false,
    );
    assert.equal(
      hasActiveLibraryFilters({ ...defaultFilters, purpose: "causal_lesson" }),
      true,
    );
    assert.equal(
      hasActiveLibraryFilters({ ...defaultFilters, lockedOnly: true }),
      true,
    );
  });
});

describe("search highlight segmentation", () => {
  it("splits text into case-insensitive match and non-match segments", () => {
    assert.deepEqual(
      buildHighlightParts("Prefer Bun over Node for scripts", "bun"),
      [
        { text: "Prefer ", match: false },
        { text: "Bun", match: true },
        { text: " over Node for scripts", match: false },
      ],
    );

    assert.deepEqual(buildHighlightParts("alpha beta ALPHA", "alpha"), [
      { text: "alpha", match: true },
      { text: " beta ", match: false },
      { text: "ALPHA", match: true },
    ]);

    assert.deepEqual(buildHighlightParts("unchanged", "   "), [
      { text: "unchanged", match: false },
    ]);
  });

  it("windows long content around a late search match", () => {
    const longText = `${"a".repeat(140)} targetKeyword ${"b".repeat(80)}`;
    const parts = buildExcerptHighlightParts(longText, "targetKeyword", 80);
    const joined = parts.map((p) => p.text).join("");
    assert.ok(joined.startsWith("…"));
    assert.ok(joined.endsWith("…"));
    assert.ok(parts.some((p) => p.match && p.text === "targetKeyword"));
  });
});

describe("line-level diff panels", () => {
  it("marks all after lines as added when before is absent", () => {
    const diff = computeLineDiffPanels(null, "first line\nsecond line");
    assert.equal(diff.before.length, 0);
    assert.equal(diff.addedCount, 2);
    assert.equal(diff.removedCount, 0);
    assert.deepEqual(
      diff.after.map((l) => [l.kind, l.lineNo, l.text]),
      [
        ["added", 1, "first line"],
        ["added", 2, "second line"],
      ],
    );
  });

  it("distinguishes unchanged, removed, and added lines with CRLF normalization", () => {
    const diff = computeLineDiffPanels(
      "header\r\nold rule\r\nfooter",
      "header\nnew rule\nextra detail\nfooter",
    );
    assert.equal(diff.removedCount, 1);
    assert.equal(diff.addedCount, 2);
    assert.deepEqual(
      diff.before.map((l) => [l.kind, l.lineNo, l.text]),
      [
        ["unchanged", 1, "header"],
        ["removed", 2, "old rule"],
        ["unchanged", 3, "footer"],
      ],
    );
    assert.deepEqual(
      diff.after.map((l) => [l.kind, l.lineNo, l.text]),
      [
        ["unchanged", 1, "header"],
        ["added", 2, "new rule"],
        ["added", 3, "extra detail"],
        ["unchanged", 4, "footer"],
      ],
    );
  });
});

describe("changes, recalls, and jobs filters", () => {
  it("filters changes by keyword across title, content, reason, and actor", () => {
    const changes: MemoryChange[] = [
      {
        id: "c1",
        memory_id: "m1",
        before: makeRecord("m1", { content: "old timeout 30s" }),
        after: makeRecord("m1", {
          title: "Timeout rule",
          content: "new timeout 60s",
          version: 2,
        }),
        actor: "reflector",
        reason: "Updated timeout guidance",
        created_at: "2026-12-05T10:00:00Z",
      },
      {
        id: "c2",
        memory_id: "m2",
        before: null,
        after: makeRecord("m2", {
          title: "Style preference",
          content: "Use grayscale icons",
        }),
        actor: "user",
        reason: "User specified",
        created_at: "2026-12-04T10:00:00Z",
      },
    ];

    assert.deepEqual(
      filterMemoryChanges(changes, "60s").map((c) => c.id),
      ["c1"],
    );
    assert.deepEqual(
      filterMemoryChanges(changes, "grayscale").map((c) => c.id),
      ["c2"],
    );
  });

  it("filters recalls by role, scope, and recalled item text", () => {
    const usages: MemoryUsage[] = [
      {
        id: "u1",
        task_id: "task-1",
        tree_path: [],
        candidates: [],
        dynamic_additions: [],
        embedding_tokens: 10,
        excluded: {},
        created_at: "2026-12-05T10:00:00Z",
        packet: {
          role: "assistant",
          scope: "/workspace/alpha",
          estimated_chars: 120,
          items: [
            {
              memory_id: "m1",
              version: 1,
              title: "Commit style",
              content: "Use lowercase verb",
              content_start: 0,
              content_total: 18,
              status: "active",
              confidence: 0.9,
              purpose: "user_preference",
              reason: "matched scope",
              source_ids: [],
            },
          ],
        },
      },
      {
        id: "u2",
        task_id: "task-2",
        tree_path: [],
        candidates: [],
        dynamic_additions: [],
        embedding_tokens: 10,
        excluded: {},
        created_at: "2026-12-05T09:00:00Z",
        packet: {
          role: "executor",
          scope: "/workspace/beta",
          estimated_chars: 80,
          items: [],
        },
      },
    ];

    assert.deepEqual(
      filterMemoryUsages(usages, "executor").map((u) => u.id),
      ["u2"],
    );
    assert.deepEqual(
      filterMemoryUsages(usages, "lowercase verb").map((u) => u.id),
      ["u1"],
    );
    assert.deepEqual(
      filterMemoryUsages(usages, "alpha").map((u) => u.id),
      ["u1"],
    );
  });

  it("counts and filters jobs by status buckets", () => {
    const jobs: MemoryJob[] = [
      {
        id: "j1",
        task_id: "t1",
        status: "failed",
        attempts: 2,
        message: "timeout",
        tokens_used: 0,
        input_tokens: null,
        output_tokens: null,
        cached_input_tokens: null,
        unconfirmed_tokens: 0,
      },
      {
        id: "j2",
        task_id: "t2",
        status: "running",
        attempts: 1,
        message: "",
        tokens_used: 0,
        input_tokens: null,
        output_tokens: null,
        cached_input_tokens: null,
        unconfirmed_tokens: 0,
      },
      {
        id: "j3",
        task_id: "t3",
        status: "completed",
        attempts: 1,
        message: "",
        tokens_used: 100,
        input_tokens: 80,
        output_tokens: 20,
        cached_input_tokens: 0,
        unconfirmed_tokens: 0,
      },
    ];

    assert.deepEqual(computeJobStatusCounts(jobs), {
      all: 3,
      failed: 1,
      running: 1,
      succeeded: 1,
    });
    assert.deepEqual(
      filterMemoryJobs(jobs, "failed").map((j) => j.id),
      ["j1"],
    );
    assert.deepEqual(
      filterMemoryJobs(jobs, "succeeded").map((j) => j.id),
      ["j3"],
    );
  });
});

describe("cross-tab navigation filter relaxation", () => {
  it("relaxes only filters that would hide the target record", () => {
    const target = makeRecord("m-target", {
      scope: "/workspace/app",
      status: "tentative",
      purpose: "causal_lesson",
      locked: false,
      title: "Cache invalidation note",
      content: "Clear cache on rebuild",
    });

    const relaxed = relaxFiltersForRecord(
      {
        scope: "global",
        status: "active",
        purpose: "user_preference",
        lockedOnly: true,
        search: "unrelated query",
      },
      target,
    );
    assert.deepEqual(relaxed, {
      scope: "all",
      status: "all",
      purpose: "all",
      lockedOnly: false,
      search: "",
    });

    const preserved = relaxFiltersForRecord(
      {
        scope: "/workspace/app",
        status: "tentative",
        purpose: "causal_lesson",
        lockedOnly: false,
        search: "cache",
      },
      target,
    );
    assert.deepEqual(preserved, {
      scope: "/workspace/app",
      status: "tentative",
      purpose: "causal_lesson",
      lockedOnly: false,
      search: "cache",
    });
  });

  it("switches status filter to archived when jumping to an archived record", () => {
    const archivedTarget = makeRecord("m-old", {
      scope: "global",
      status: "archived",
    });

    const relaxed = relaxFiltersForRecord(
      { ...defaultFilters, status: "all" },
      archivedTarget,
    );
    assert.equal(relaxed.status, "archived");
  });
});
