// @ts-expect-error Node built-in test runner is absent from browser tsconfig types
import { describe, it } from "node:test";
// @ts-expect-error Node built-in assert module is absent from browser tsconfig types
import assert from "node:assert/strict";
import type { AgentNode, Event, TaskRow } from "./protocol/generated";
import {
  agentStatusBucket,
  buildAgentActivitySnapshots,
  computeGroupCacheHitRate,
  computeTokenCacheMetrics,
  computeTokenSharePct,
  countSubtreeDescendants,
  extractCheckCommand,
  filterQualityReviews,
  filterRoleTree,
  formatQualityReviewMarkdown,
  formatUsageMarkdownTable,
  parseCheckBadge,
  partitionEvidence,
  sortUsageGroups,
  summarizeQualityReviews,
  summarizeTeamStatuses,
  summarizeUsageGroups,
  taskStatusBucket,
  type RoleSearchMeta,
  type UsageGroupSortable,
  // @ts-expect-error Node native TS execution requires explicit .ts extension
} from "./team-insights.ts";

function makeNode(id: string, overrides: Partial<AgentNode> = {}): AgentNode {
  return {
    id,
    task_id: "task-1",
    parent_id: null,
    role: "executor",
    model_binding: null,
    title: id,
    instruction: "",
    verification: null,
    status: "running",
    result: "",
    ...overrides,
  };
}

function makeTask(
  id: string,
  ownerAgentId: string,
  overrides: { title?: string | null; goal_text?: string; status?: TaskRow["status"] } = {},
): TaskRow {
  return {
    id,
    owner: { task_id: "task-1", agent_id: ownerAgentId },
    title: overrides.title === undefined ? id : overrides.title,
    goal_text: overrides.goal_text ?? id,
    status: overrides.status ?? "running",
    workspace: "/tmp/work",
    temporary: false,
    autonomous: false,
    autonomous_background: false,
    archived_at: null,
    unread: null,
    updated_at: "2026-12-22T00:00:00Z",
  };
}

function makeActivityEvent(
  seq: number,
  agentId: string,
  inputTokens: number,
  outputTokens: number,
  cachedInputTokens: number | null,
  extra: { model?: string; summary?: string; status?: "running" | "completed" | "failed" } = {},
): Event {
  return {
    seq,
    task_id: "task-1",
    agent_id: agentId,
    timestamp: `2026-12-22T00:00:0${seq}Z`,
    executor_intent: null,
    kind: {
      type: "role_activity",
      role: "executor",
      status: extra.status ?? "completed",
      model: extra.model ?? "model-a",
      summary: extra.summary ?? "",
      input_tokens: inputTokens,
      output_tokens: outputTokens,
      cached_input_tokens: cachedInputTokens,
    },
  };
}

describe("token and cache metrics", () => {
  it("computes cache hit rate only across inputs with known cache breakdown", () => {
    const metrics = computeTokenCacheMetrics([
      { input_tokens: 1000, output_tokens: 200, cached_input_tokens: 680 },
      { input_tokens: 500, output_tokens: 100, cached_input_tokens: null },
      { input_tokens: 500, output_tokens: 50, cached_input_tokens: 999 },
    ]);
    assert.equal(metrics.input, 2000);
    assert.equal(metrics.output, 350);
    assert.equal(metrics.total, 2350);
    assert.equal(metrics.unknown, 500);
    assert.equal(metrics.knownInput, 1500);
    assert.equal(metrics.cached, 1180);
    assert.equal(metrics.uncached, 320);
    assert.equal(metrics.cacheHitRatePct, 79);
  });

  it("returns null cache hit rate when all inputs have unknown cache breakdown", () => {
    const metrics = computeTokenCacheMetrics([
      { input_tokens: 400, output_tokens: 40, cached_input_tokens: null },
    ]);
    assert.equal(metrics.knownInput, 0);
    assert.equal(metrics.cacheHitRatePct, null);
  });

  it("aggregates agent snapshots and restricts to allowed agent IDs", () => {
    const events = [
      makeActivityEvent(1, "root", 1000, 100, 750, { model: "claude-opus", summary: "Plan" }),
      makeActivityEvent(2, "worker", 500, 50, 250, { model: "gemini-pro", summary: "Build" }),
      makeActivityEvent(3, "outsider", 9000, 1000, 0),
    ];
    const { byAgent, team } = buildAgentActivitySnapshots(events, new Set(["root", "worker"]));
    assert.equal(byAgent.size, 2);
    assert.equal(byAgent.get("root")?.metrics.cacheHitRatePct, 75);
    assert.equal(byAgent.get("worker")?.latestModel, "gemini-pro");
    assert.equal(team.total, 1650);
    assert.equal(team.cacheHitRatePct, 67);
  });
});

describe("role tree filtering, status summaries, and descendant counts", () => {
  const nodes: AgentNode[] = [
    makeNode("root", { role: "assistant", title: "Lead Assistant", status: "waiting" }),
    makeNode("dir", { parent_id: "root", role: "tech_director", title: "Frontend Lead", status: "running" }),
    makeNode("worker-ok", {
      parent_id: "dir",
      role: "executor",
      title: "CSS Worker",
      status: "succeeded",
      model_binding: { profile_id: "p1", model_override: "sonnet-4", reasoning_effort: "high" },
    }),
    makeNode("worker-fail", {
      parent_id: "dir",
      role: "executor",
      title: "API Worker",
      status: "failed",
      result: "Timeout calling endpoint",
    }),
    makeNode("qa", { parent_id: "root", role: "quality_gate", title: "QA Reviewer", status: "cancelled" }),
  ];

  const tasks: TaskRow[] = [
    makeTask("sub-1", "worker-ok", { title: "Nightly Sync", status: "succeeded" }),
    makeTask("sub-2", "dir", { title: "Benchmark Run", status: "aborted" }),
  ];

  const meta = new Map<string, RoleSearchMeta>([
    ["root", { displayName: "Lead Assistant", roleLabel: "Assistant", model: "opus", summary: "Coordinating" }],
    ["dir", { displayName: "Frontend Lead", roleLabel: "Tech Director", model: "opus", summary: "Reviewing" }],
    ["worker-ok", { displayName: "CSS Worker", roleLabel: "Executor", model: "sonnet-4", summary: "Done styling" }],
    ["worker-fail", { displayName: "API Worker", roleLabel: "Executor", model: "gpt-5", summary: "Network error" }],
    ["qa", { displayName: "QA Reviewer", roleLabel: "Quality Gate", model: "haiku", summary: "Cancelled" }],
  ]);

  it("maps agent and task statuses into buckets and summarizes totals", () => {
    assert.equal(agentStatusBucket(nodes[0]), "waiting");
    assert.equal(agentStatusBucket(nodes[4]), "failed");
    assert.equal(taskStatusBucket(tasks[1]), "failed");

    const counts = summarizeTeamStatuses(nodes, tasks);
    assert.deepEqual(counts, { total: 7, running: 1, waiting: 1, failed: 3, succeeded: 2 });
  });

  it("keeps ancestor paths and marks them auto-expanded when filtering by status", () => {
    const filtered = filterRoleTree(nodes, tasks, "failed", "", meta, (t) => t.title ?? t.goal_text);
    assert.equal(filtered.isFiltered, true);
    assert.deepEqual([...filtered.matchedAgentIds].sort(), ["qa", "worker-fail"]);
    assert.deepEqual([...filtered.matchedTaskIds], ["sub-2"]);
    assert.equal(filtered.visibleAgentIds.has("root"), true);
    assert.equal(filtered.visibleAgentIds.has("dir"), true);
    assert.equal(filtered.visibleAgentIds.has("worker-ok"), false);
    assert.equal(filtered.autoExpandedIds.has("root"), true);
    assert.equal(filtered.autoExpandedIds.has("dir"), true);
  });

  it("searches case-insensitively across member name, model, summary, and child task title", () => {
    const byModel = filterRoleTree(nodes, tasks, "all", "SONNET-4", meta, (t) => t.title ?? t.goal_text);
    assert.deepEqual([...byModel.matchedAgentIds], ["worker-ok"]);
    assert.equal(byModel.visibleAgentIds.has("root"), true);
    assert.equal(byModel.visibleAgentIds.has("dir"), true);

    const byTask = filterRoleTree(nodes, tasks, "all", "nightly", meta, (t) => t.title ?? t.goal_text);
    assert.deepEqual([...byTask.matchedTaskIds], ["sub-1"]);
    assert.equal(byTask.visibleAgentIds.has("worker-ok"), true);
    assert.equal(byTask.autoExpandedIds.has("worker-ok"), true);
    assert.equal(byTask.autoExpandedIds.has("dir"), true);
    assert.equal(byTask.autoExpandedIds.has("root"), true);
  });

  it("counts recursive command descendants and child tasks safely", () => {
    const commandNodes = nodes.filter((n) => n.role !== "quality_gate");
    assert.equal(countSubtreeDescendants(commandNodes, tasks, "root"), 5);
    assert.equal(countSubtreeDescendants(commandNodes, tasks, "dir"), 4);
    assert.equal(countSubtreeDescendants(commandNodes, tasks, "worker-ok"), 1);
    assert.equal(countSubtreeDescendants(commandNodes, tasks, "worker-fail"), 0);
  });
});

describe("quality history parsing, filtering, and markdown export", () => {
  it("parses pass/fail/neutral badges and strips exit suffix for copyable command", () => {
    assert.deepEqual(parseCheckBadge("npm test (exit 0)"), {
      label: "npm test (exit 0)",
      command: "npm test",
      state: "pass",
    });
    assert.deepEqual(parseCheckBadge("cargo test qa（退出码：1）"), {
      label: "cargo test qa（退出码：1）",
      command: "cargo test qa",
      state: "fail",
    });
    assert.deepEqual(parseCheckBadge("manual audit checklist"), {
      label: "manual audit checklist",
      command: "manual audit checklist",
      state: "neutral",
    });
    assert.equal(extractCheckCommand("vite build (exit code: 0)"), "vite build");
  });

  it("partitions evidence, summarizes verdicts, and filters rounds", () => {
    const groups = partitionEvidence([
      "modified: src/a.ts",
      "added: src/b.ts",
      "Trace summary line",
      "事件 #11",
      "事件 #12",
    ]);
    assert.equal(groups.files.length, 2);
    assert.equal(groups.details.length, 1);
    assert.equal(groups.legacyEventCount, 2);
    assert.equal(groups.summaryCount, 4);

    const reviews = [
      { seq: 3, kind: { passed: true } },
      { seq: 2, kind: { passed: false } },
      { seq: 1, kind: { passed: false } },
    ];
    assert.deepEqual(summarizeQualityReviews(reviews), { total: 3, passed: 1, rejected: 2 });
    assert.equal(filterQualityReviews(reviews, "passed").length, 1);
    assert.equal(filterQualityReviews(reviews, "rejected").length, 2);
    assert.equal(filterQualityReviews(reviews, "all").length, 3);
  });

  it("formats a readable markdown report for a review round", () => {
    const md = formatQualityReviewMarkdown({
      round: 2,
      passed: false,
      subjectName: "Form Executor",
      subjectId: "worker",
      timestamp: "2026-12-22T01:00:00Z",
      reason: "Missing empty validation",
      checks: ["npm test (exit 1)"],
      criteria: ["Reject empty input"],
      files: ["modified: src/form.ts"],
      details: ["1 check failed"],
      legacyEventCount: 0,
      labels: {
        roundPrefix: "Round 2 · ",
        verdict: "Rejected",
        subject: "Subject: ",
        time: "Timestamp",
        reasonHeading: "Rejection Reason",
        noReason: "None",
        checksHeading: "Checks & Exit Codes",
        criteriaHeading: "Acceptance Criteria",
        changedFilesHeading: "Changed Files",
        traceHeading: "Trace",
      },
    });
    assert.match(md, /^## Round 2 · Rejected/);
    assert.match(md, /\*\*Subject\*\*: Form Executor \(`worker`\)/);
    assert.match(md, /### Checks & Exit Codes\n- `npm test \(exit 1\)`/);
    assert.match(md, /### Changed Files\n- `modified: src\/form\.ts`/);
  });
});

describe("model usage aggregation, sorting, shares, and markdown export", () => {
  const sampleGroups: UsageGroupSortable[] = [
    { key: "g1", input: 1000, output: 100, cached: 200, unknown: 0, callCount: 2, latestSeq: 30 },
    { key: "g2", input: 4000, output: 500, cached: 3600, unknown: 0, callCount: 5, latestSeq: 20 },
    { key: "g3", input: 2000, output: 200, cached: 0, unknown: 2000, callCount: 8, latestSeq: 10 },
  ];

  it("sorts by recent, tokens, cache hit rate (unknown last), and calls", () => {
    assert.deepEqual(
      sortUsageGroups(sampleGroups, "recent").map((g) => g.key),
      ["g1", "g2", "g3"],
    );
    assert.deepEqual(
      sortUsageGroups(sampleGroups, "tokens").map((g) => g.key),
      ["g2", "g3", "g1"],
    );
    assert.deepEqual(
      sortUsageGroups(sampleGroups, "cache_rate").map((g) => g.key),
      ["g2", "g1", "g3"],
    );
    assert.deepEqual(
      sortUsageGroups(sampleGroups, "calls").map((g) => g.key),
      ["g3", "g2", "g1"],
    );
  });

  it("summarizes usage aggregates and computes group shares accurately", () => {
    const summary = summarizeUsageGroups(sampleGroups);
    assert.equal(summary.totalInput, 7000);
    assert.equal(summary.totalOutput, 800);
    assert.equal(summary.totalTokens, 7800);
    assert.equal(summary.knownInput, 5000);
    assert.equal(summary.totalCached, 3800);
    assert.equal(summary.totalUncached, 1200);
    assert.equal(summary.totalUnknown, 2000);
    assert.equal(summary.totalCalls, 15);
    assert.equal(summary.cacheHitRatePct, 76);
    assert.equal(computeGroupCacheHitRate(sampleGroups[2]), null);
    assert.equal(computeTokenSharePct(4500, 7800), 58);
    assert.equal(computeTokenSharePct(0, 7800), 0);
  });

  it("formats markdown table escaping pipe characters and including totals", () => {
    const table = formatUsageMarkdownTable(
      [
        {
          model: "claude|opus",
          config: "Assistant · High",
          calls: "5",
          input: "4,000",
          output: "500",
          cached: "3,600",
          cacheRate: "90%",
        },
      ],
      {
        calls: "5",
        input: "4,000",
        output: "500",
        cached: "3,600",
        cacheRate: "90%",
      },
      {
        model: "Model",
        config: "Role / Config",
        calls: "Calls",
        input: "Input",
        output: "Output",
        cached: "Cached",
        cacheRate: "Cache Hit",
        total: "Total",
      },
    );
    const lines = table.split("\n");
    assert.equal(lines.length, 4);
    assert.match(lines[2], /claude\\\|opus/);
    assert.match(lines[3], /^\|\s\*\*Total\*\*/);
  });
});
