// @ts-expect-error Node built-in test runner is absent from browser tsconfig types
import { describe, it } from "node:test";
// @ts-expect-error Node built-in assert module is absent from browser tsconfig types
import assert from "node:assert/strict";
import {
  PINNED_WORKSPACES_STORAGE_KEY,
  SLASH_COMMANDS,
  buildFollowUpTaskGoal,
  buildWorkspacePickerItems,
  computeDraftMetrics,
  detectSlashTrigger,
  extractUserMessageHistory,
  filterSlashCommands,
  loadPinnedWorkspaces,
  normalizeWorkspacePath,
  savePinnedWorkspaces,
  shortenParentPath,
  splitWorkspacePath,
  stepMessageHistory,
  stripMarkdownToPlainText,
  stripSlashTrigger,
  togglePinnedWorkspace,
  type LocalizedSlashCommand,
  // @ts-expect-error Node native TS execution requires explicit .ts extension
} from "./chat-interaction.ts";

function createMemoryStorage(): Pick<Storage, "getItem" | "setItem"> & { data: Record<string, string> } {
  const data: Record<string, string> = {};
  return {
    data,
    getItem(key: string) {
      return Object.prototype.hasOwnProperty.call(data, key) ? data[key] : null;
    },
    setItem(key: string, value: string) {
      data[key] = value;
    },
  };
}

describe("workspace picker helpers", () => {
  it("normalizes trailing slashes while preserving root paths", () => {
    assert.equal(normalizeWorkspacePath("/Users/alice/polaris/"), "/Users/alice/polaris");
    assert.equal(normalizeWorkspacePath(" / "), "/");
    assert.equal(normalizeWorkspacePath("C:\\"), "C:\\");
    assert.equal(normalizeWorkspacePath("  "), "");
  });

  it("splits workspace paths into folder name and shortened parent", () => {
    assert.deepEqual(splitWorkspacePath("/Users/alice/projects/polaris"), {
      name: "polaris",
      parent: "~/projects",
    });
    assert.deepEqual(splitWorkspacePath("/home/dev/work/app/"), {
      name: "app",
      parent: "~/work",
    });
    assert.deepEqual(splitWorkspacePath("/"), {
      name: "/",
      parent: "",
    });
    const deep = shortenParentPath("/Users/alice/very/deep/nested/organization/workspace/repo", 28);
    assert.ok(deep.startsWith("~/…/"));
    assert.ok(deep.endsWith("repo"));
  });

  it("persists pinned workspaces and puts pinned items first with active and filter flags", () => {
    const storage = createMemoryStorage();
    let pinned = togglePinnedWorkspace([], "/Users/alice/projects/beta/");
    pinned = togglePinnedWorkspace(pinned, "/Users/alice/projects/delta");
    savePinnedWorkspaces(pinned, storage);
    assert.ok(storage.data[PINNED_WORKSPACES_STORAGE_KEY]);

    const loaded = loadPinnedWorkspaces(storage);
    assert.deepEqual(loaded, [
      "/Users/alice/projects/delta",
      "/Users/alice/projects/beta",
    ]);

    const items = buildWorkspacePickerItems({
      recent: [
        "/Users/alice/projects/alpha",
        "/Users/alice/projects/beta",
        "/Users/alice/projects/gamma",
      ],
      current: "/Users/alice/projects/alpha",
      pinned: loaded,
    });
    assert.deepEqual(
      items.map((i) => ({ name: i.name, pinned: i.pinned, active: i.active })),
      [
        { name: "delta", pinned: true, active: false },
        { name: "beta", pinned: true, active: false },
        { name: "alpha", pinned: false, active: true },
        { name: "gamma", pinned: false, active: false },
      ],
    );

    const filtered = buildWorkspacePickerItems({
      recent: [
        "/Users/alice/projects/alpha",
        "/Users/alice/projects/beta",
        "/Users/alice/projects/gamma",
      ],
      current: "/Users/alice/projects/alpha",
      pinned: loaded,
      query: "gam",
    });
    assert.deepEqual(
      filtered.map((i) => i.name),
      ["gamma"],
    );

    const unpinned = togglePinnedWorkspace(loaded, "/Users/alice/projects/delta");
    assert.deepEqual(unpinned, ["/Users/alice/projects/beta"]);
  });
});

describe("slash command helpers", () => {
  const localized: LocalizedSlashCommand[] = SLASH_COMMANDS.map((spec) => ({
    ...spec,
    label: spec.id === "find" ? "页内查找" : spec.id,
    description: spec.id === "outline" ? "切换对话大纲" : `Run ${spec.id}`,
    keywords: spec.id === "find" ? "查找 搜索" : spec.id === "outline" ? "大纲 目录" : "",
  }));

  it("triggers only at draft start or line start without conflicting with URLs or paths", () => {
    assert.deepEqual(detectSlashTrigger("/", 1), { start: 0, end: 1, query: "" });
    assert.deepEqual(detectSlashTrigger("/fi", 3), { start: 0, end: 3, query: "fi" });
    assert.deepEqual(detectSlashTrigger("Hello\n/out", 10), { start: 6, end: 10, query: "out" });
    assert.equal(detectSlashTrigger("https://example.com/find", 24), null);
    assert.equal(detectSlashTrigger("/Users/alice", 12), null);
    assert.equal(detectSlashTrigger("hello /find", 11), null);
    assert.equal(detectSlashTrigger("/find query", 11), null);
  });

  it("strips the matched slash command cleanly", () => {
    const m1 = detectSlashTrigger("/find", 5)!;
    assert.equal(stripSlashTrigger("/find", m1), "");

    const m2 = detectSlashTrigger("Keep this line\n/out", 19)!;
    assert.equal(stripSlashTrigger("Keep this line\n/out", m2), "Keep this line");
  });

  it("filters by English/Chinese keywords and hides unavailable commands", () => {
    const allRunning = filterSlashCommands(localized, "", { canStop: true, canToggleMemory: true });
    assert.equal(allRunning.length, 8);

    const idle = filterSlashCommands(localized, "", { canStop: false, canToggleMemory: true });
    assert.equal(idle.some((c) => c.id === "stop"), false);

    const zhFind = filterSlashCommands(localized, "查找", { canStop: true });
    assert.deepEqual(zhFind.map((c) => c.id), ["find"]);

    const enOutline = filterSlashCommands(localized, "toc", { canStop: true });
    assert.deepEqual(enOutline.map((c) => c.id), ["outline"]);

    const zhOutline = filterSlashCommands(localized, "大纲", { canStop: true });
    assert.deepEqual(zhOutline.map((c) => c.id), ["outline"]);
  });
});

describe("sent message history recall", () => {
  it("extracts user messages newest-first and collapses adjacent duplicates", () => {
    const history = extractUserMessageHistory(
      [
        { sender: { type: "role", role: "assistant" }, content: "Hi" },
        { sender: { type: "user" }, content: "Second prompt" },
        { sender: { type: "user" }, content: "Second prompt" },
        { sender: { type: "role", role: "assistant" }, content: "Reply" },
        { sender: { type: "user" }, content: "Latest prompt" },
      ],
      "Initial goal",
    );
    assert.deepEqual(history, ["Latest prompt", "Second prompt", "Initial goal"]);
  });

  it("recalls older messages on ArrowUp and restores original draft on ArrowDown", () => {
    const history = ["Latest", "Older line 1\nOlder line 2", "Oldest"];

    // Non-empty draft does not enter recall
    const blocked = stepMessageHistory({
      direction: "up",
      draft: "Work in progress",
      selectionStart: 16,
      selectionEnd: 16,
      history,
      state: { index: -1, stashedDraft: "" },
    });
    assert.equal(blocked.handled, false);

    // Empty draft enters recall at index 0
    const s1 = stepMessageHistory({
      direction: "up",
      draft: "",
      selectionStart: 0,
      selectionEnd: 0,
      history,
      state: { index: -1, stashedDraft: "" },
    });
    assert.equal(s1.handled, true);
    assert.equal(s1.nextDraft, "Latest");
    assert.equal(s1.nextState.index, 0);

    // ArrowUp again moves to multiline entry and places caret on first line
    const s2 = stepMessageHistory({
      direction: "up",
      draft: s1.nextDraft,
      selectionStart: s1.nextDraft.length,
      selectionEnd: s1.nextDraft.length,
      history,
      state: s1.nextState,
    });
    assert.equal(s2.handled, true);
    assert.equal(s2.nextDraft, "Older line 1\nOlder line 2");
    assert.equal(s2.caretPlacement, "start");

    // ArrowDown while caret is on first line of multiline message is not intercepted
    const s2DownIgnored = stepMessageHistory({
      direction: "down",
      draft: s2.nextDraft,
      selectionStart: 0,
      selectionEnd: 0,
      history,
      state: s2.nextState,
    });
    assert.equal(s2DownIgnored.handled, false);

    // ArrowDown on last line moves back toward latest
    const s3 = stepMessageHistory({
      direction: "down",
      draft: s2.nextDraft,
      selectionStart: s2.nextDraft.length,
      selectionEnd: s2.nextDraft.length,
      history,
      state: s2.nextState,
    });
    assert.equal(s3.handled, true);
    assert.equal(s3.nextDraft, "Latest");
    assert.equal(s3.nextState.index, 0);

    // ArrowDown from index 0 restores stashed draft
    const s4 = stepMessageHistory({
      direction: "down",
      draft: s3.nextDraft,
      selectionStart: s3.nextDraft.length,
      selectionEnd: s3.nextDraft.length,
      history,
      state: { index: 0, stashedDraft: "Original draft" },
    });
    assert.equal(s4.handled, true);
    assert.equal(s4.nextDraft, "Original draft");
    assert.equal(s4.nextState.index, -1);
  });
});

describe("draft metrics", () => {
  it("counts Unicode characters and lines and shows badge beyond thresholds", () => {
    assert.deepEqual(computeDraftMetrics(""), { chars: 0, lines: 0, showBadge: false });
    assert.deepEqual(computeDraftMetrics("hello\nworld"), { chars: 11, lines: 2, showBadge: false });
    assert.deepEqual(computeDraftMetrics("a\nb\nc\nd\ne\nf"), { chars: 11, lines: 6, showBadge: true });
    assert.deepEqual(computeDraftMetrics("你".repeat(301)), { chars: 301, lines: 1, showBadge: true });
  });
});

describe("stripMarkdownToPlainText & follow-up task builder", () => {
  it("strips markdown syntax while preserving prose, code text, and link labels", () => {
    const md = [
      "## Summary Report",
      "",
      "Check **bold text**, *italic*, ~~old~~, and `foo_bar()` with [Polaris Docs](https://example.com/docs).",
      "",
      "> Quoted note with `inline_code`",
      "",
      "- [x] First item",
      "- Second item with snake_case_name",
      "",
      "| Name | Status |",
      "| :--- | ---: |",
      "| API | **Ready** |",
      "",
      "```ts",
      "const x = **not_markdown**;",
      "const tag = '<div>keep</div>';",
      "```",
    ].join("\n");

    const plain = stripMarkdownToPlainText(md);
    assert.ok(plain.includes("Summary Report"));
    assert.ok(!plain.includes("## "));
    assert.ok(plain.includes("Check bold text, italic, old, and foo_bar() with Polaris Docs."));
    assert.ok(!plain.includes("https://example.com/docs"));
    assert.ok(plain.includes("Quoted note with inline_code"));
    assert.ok(plain.includes("First item"));
    assert.ok(plain.includes("Second item with snake_case_name"));
    assert.ok(!plain.includes(":---"));
    assert.ok(plain.includes("Name\tStatus"));
    assert.ok(plain.includes("API\tReady"));
    assert.ok(plain.includes("const x = **not_markdown**;"));
    assert.ok(plain.includes("const tag = '<div>keep</div>';"));
    assert.ok(!plain.includes("```"));
  });

  it("builds a follow-up task goal with conversation link and concise excerpt", () => {
    const id = "11111111-2222-4333-8444-555555555555";
    const goal = buildFollowUpTaskGoal({
      taskId: id,
      prefix: `Follow-up from polaris://conversation/${id}:`,
      messageText: "### Findings\n\nPlease **refactor** `WorkspacePicker.svelte` next.",
    });
    assert.ok(goal.includes(`polaris://conversation/${id}`));
    assert.ok(goal.includes("> Findings"));
    assert.ok(goal.includes("> Please refactor WorkspacePicker.svelte next."));
    assert.ok(!goal.includes("**"));
  });
});
