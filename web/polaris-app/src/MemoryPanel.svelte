<script lang="ts">
  import { getContext, tick, untrack } from "svelte";
  import { protectComposition } from "./lib/composition";
  import {
    RefreshCw,
    Plus,
    Search,
    X,
    Archive,
    RotateCcw,
    Trash2,
    Save,
    History,
    Sparkles,
    Cpu,
    BookOpen,
    GitCompareArrows,
    CheckCircle2,
    Slash,
    AlertCircle,
    ChevronDown,
    ChevronUp,
    SlidersHorizontal,
    WifiOff,
    ArrowUpRight,
    Gauge,
    List,
    Network,
    ChevronLeft,
    Copy,
    Check,
    Lock,
  } from "@lucide/svelte";
  import type {
    AppSettings,
    Command,
    ServerEvent,
    MemoryPurpose,
    MemorySnapshot,
    MemoryRecord,
  } from "./lib/protocol/generated";
  import MemoryGraph from "./components/MemoryGraph.svelte";
  import { countMemoryRecalls } from "./lib/memoryGraph";
  import {
    MEMORY_PURPOSES,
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
    isRecordLocked,
    relaxFiltersForRecord,
    type LibraryFilters,
    type MemoryJobStatusFilter,
    type MemoryPurposeFilter,
    type MemoryRecordLike,
    type MemorySortBy,
    type MemoryStatusFilter,
  } from "./lib/memory-panel";
  import type { SettingsTab } from "./lib/session.svelte";
  import {
    memoryStatuses as statuses,
    jobStatusLabel,
    t,
    tDynamic,
  } from "./lib/i18n";
  import { formatDateTime, shortPath, formatTokens } from "./lib/format";
  import {
    conversationTitleContext,
    followConversationLink,
    resolveConversationLink,
    type ConversationTitleResolver,
  } from "./lib/conversation-link";

  const resolveConversationTitle = getContext<ConversationTitleResolver | undefined>(
    conversationTitleContext,
  );
  const desktop = typeof window !== "undefined" && Boolean(window.__POLARIS_BOOTSTRAP__);

  function resolveTaskLink(taskId: string | null | undefined) {
    return resolveConversationLink(taskId, window.location, desktop, resolveConversationTitle);
  }



  let {
    snapshot,
    settings,
    connected,
    request,
    refresh,
    historyRows,
    pageRows,
    onOpenSettings,
    onBack,
  }: {
    snapshot: MemorySnapshot | null;
    settings: AppSettings | null;
    connected: boolean;
    request: (command: Command) => Promise<ServerEvent>;
    refresh: (more?: boolean) => Promise<boolean>;
    historyRows: number;
    pageRows: number;
    onOpenSettings?: (tab: SettingsTab) => void;
    onBack?: () => void;
  } = $props();

  let tab = $state<"library" | "changes" | "recall" | "jobs">("library");
  let libraryView = $state<"list" | "graph">("list");
  let scopeFilter = $state("all");
  let statusFilter = $state<MemoryStatusFilter>("all");
  let purposeFilter = $state<MemoryPurposeFilter>("all");
  let lockedOnly = $state(false);
  let sortBy = $state<MemorySortBy>("updated");
  let search = $state("");
  let changesSearch = $state("");
  let recallsSearch = $state("");
  let jobsStatusFilter = $state<MemoryJobStatusFilter>("all");
  let pageLimit = $state(0);
  let selectedId = $state("");
  let draft = $state<MemoryRecord | null>(null);
  let paths = $state("");
  let relations = $state("");
  let message = $state("");
  let messageIsError = $state(false);
  let busy = $state(false);
  let copiedContent = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  let pendingFeedback = $state<{
    key: string;
    usageId: string;
    memoryId: string;
    kind: "inapplicable" | "error";
    note: string;
  } | null>(null);

  const allRecords = $derived((snapshot?.records ?? []) as MemoryRecordLike[]);
  const recordById = $derived(new Map(allRecords.map((r) => [r.id, r])));
  const recallCounts = $derived(countMemoryRecalls(snapshot?.usages ?? []));

  function purposeLabel(purpose: MemoryPurpose | undefined): string {
    if (!purpose) return "";
    switch (purpose) {
      case "user_preference":
        return t("memory.purpose.user_preference");
      case "causal_lesson":
        return t("memory.purpose.causal_lesson");
      case "design_decision":
        return t("memory.purpose.design_decision");
      case "source_navigation":
        return t("memory.purpose.source_navigation");
    }
  }

  function formatPhaseMs(ms: number | null | undefined): string {
    if (ms === null || ms === undefined) return "—";
    if (ms < 1000) return `${ms}ms`;
    return `${(ms / 1000).toFixed(1)}s`;
  }

  const liveRecords = $derived(
    allRecords.filter((r) => !["archived", "deleted"].includes(r.status)),
  );

  const conflictCount = $derived(
    liveRecords.filter((r) => r.status === "conflict").length,
  );

  const failedJobs = $derived(
    (snapshot?.jobs ?? []).filter((j) => j.status === "failed").length,
  );

  const indexStatusText = $derived(
    snapshot?.index_status ? tDynamic(snapshot.index_status) : t("memory.waitingServer"),
  );
  const hasIndexError = $derived(
    /(?:error|fail|错误|失败|异常|不可用)/i.test(snapshot?.index_status ?? "") ||
      /(?:retry|重试)\s+[1-9]/i.test(snapshot?.index_status ?? ""),
  );
  const maintenanceHealthy = $derived(
    Boolean(settings?.memory.enabled) &&
      !settings?.memory.maintenance_paused &&
      !hasIndexError,
  );
  const healthSummary = $derived(
    t("memory.healthSummary", {
      state: !settings?.memory.enabled
        ? t("memory.disabled")
        : settings.memory.maintenance_paused
          ? t("memory.maintenancePaused")
          : t("memory.maintenanceRunning"),
      index: indexStatusText,
    }),
  );

  const scopeBuckets = $derived.by(() => {
    const source = statusFilter === "archived"
      ? allRecords.filter((r) => ["archived", "deleted"].includes(r.status))
      : liveRecords;
    const counts = new Map<string, number>();
    for (const r of source) {
      const key = r.scope || "global";
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    const items = [...counts.entries()]
      .sort((a, b) => {
        if (a[0] === "global") return -1;
        if (b[0] === "global") return 1;
        return b[1] - a[1] || a[0].localeCompare(b[0]);
      })
      .map(([scope, count]) => ({
        scope,
        label: scope === "global" ? t("memory.globalRules") : shortPath(scope),
        count,
      }));
    return [{ scope: "all", label: t("memory.allScopes"), count: source.length }, ...items];
  });

  const statusCounts = $derived(computeStatusCounts(allRecords, scopeFilter));
  const purposeCounts = $derived(
    computePurposeCounts(allRecords, scopeFilter, statusFilter),
  );
  const lockedCount = $derived(
    computeLockedCount(allRecords, scopeFilter, statusFilter, purposeFilter),
  );

  const libraryFilters = $derived<LibraryFilters>({
    scope: scopeFilter,
    status: statusFilter,
    purpose: purposeFilter,
    lockedOnly,
    search,
  });

  const hasFilters = $derived(hasActiveLibraryFilters(libraryFilters));

  const filteredRecords = $derived(
    filterAndSortRecords(allRecords, libraryFilters, sortBy, recallCounts),
  );

  const selectedIndex = $derived(
    selectedId ? filteredRecords.findIndex((r) => r.id === selectedId) : -1,
  );

  const filteredChanges = $derived(
    filterMemoryChanges(snapshot?.changes ?? [], changesSearch),
  );

  const filteredUsages = $derived(
    filterMemoryUsages(snapshot?.usages ?? [], recallsSearch),
  );

  const jobStatusCounts = $derived(computeJobStatusCounts(snapshot?.jobs ?? []));

  const filteredJobs = $derived(
    filterMemoryJobs(snapshot?.jobs ?? [], jobsStatusFilter),
  );

  const pagedRecords = $derived(filteredRecords.slice(0, pageLimit));

  const rankedGraphRecords = $derived.by(() => {
    if (filteredRecords.length <= pageLimit) return filteredRecords;
    const score = (r: MemoryRecord) =>
      (recallCounts.get(r.id) ?? 0) * 4 +
      r.related_ids.length * 2 +
      (r.status === "conflict" ? 10 : 0) +
      r.confidence;
    return [...filteredRecords].sort((a, b) => score(b) - score(a)).slice(0, pageLimit);
  });

  const graphRecords = $derived.by(() => {
    if (!selectedId || rankedGraphRecords.some((r) => r.id === selectedId)) {
      return rankedGraphRecords;
    }
    const chosen = filteredRecords.find((r) => r.id === selectedId);
    if (!chosen) return rankedGraphRecords;
    return [chosen, ...rankedGraphRecords.slice(0, Math.max(0, pageLimit - 1))];
  });

  const graphMatches = $derived.by(() => {
    const q = search.trim().toLowerCase();
    if (!q) return null;
    return new Set(graphRecords.map((r) => r.id));
  });

  $effect(() => {
    scopeFilter;
    statusFilter;
    purposeFilter;
    lockedOnly;
    sortBy;
    search;
    pageLimit = pageRows;
  });

  const current = $derived(snapshot?.records.find((r) => r.id === selectedId));

  type HistoryResponse = Extract<ServerEvent, { type: "memory_history" }>;
  let history = $state.raw<HistoryResponse | null>(null);
  let historyError = $state("");
  let historyRowsShown = $state(0);
  let historyOpen = $state(false);
  const currentVersion = $derived(current?.version);
  const stability = $derived(history?.revisions.find((row) => row.version === currentVersion)?.stability);
  const detailLimit = $derived(historyRowsShown || pageRows);
  const moreHistory = $derived.by(() => {
    if (!snapshot || !historyRows) return false;
    switch (tab) {
      case "changes": return snapshot.changes.length >= historyRows;
      case "recall": return snapshot.usages.length >= historyRows;
      case "jobs": return snapshot.jobs.filter(j => j.id !== "dreaming").length >= historyRows;
      case "library": return historyOpen && history &&
        Math.max(history.revisions.length, history.evidence.length) >= detailLimit;
    }
  });

  $effect(() => {
    history = null;
    historyError = "";
    if (!historyOpen || !connected || tab !== "library" || !currentVersion) return;
    const id = selectedId;
    const limit = detailLimit;
    let active = true;
    untrack(() => request({ type: "get_memory_history", memory_id: id, history_limit: limit }))
      .then((response) => {
        if (!active) return;
        if (response.type !== "memory_history" || response.memory_id !== id) {
          throw new Error(t("memory.error.historyMismatch"));
        }
        history = response;
      })
      .catch((cause) => {
        if (active) historyError = cause instanceof Error ? cause.message : String(cause);
      });
    return () => { active = false; };
  });

  function edit(record: MemoryRecord): void {
    draft = $state.snapshot(record);
    paths = JSON.stringify(record.paths, null, 2);
    relations = record.related_ids.join("\n");
  }

  function pick(record: MemoryRecord): void {
    selectedId = record.id;
    historyRowsShown = 0;
    edit(record);
  }

  function create(): void {
    tab = "library";
    selectedId = "";
    draft = {
      id: crypto.randomUUID(),
      version: 0,
      scope:
        scopeFilter !== "all"
          ? scopeFilter
          : settings?.default_workspace || "global",
      title: "",
      content: "",
      status: "active",
      confidence: 1,
      source_ids: [],
      inference: false,
      scope_reason: t("memory.reason.userSpecified"),
      valid_from: null,
      valid_until: null,
      supersedes: [],
      roles: [],
      created_at: "",
      updated_at: "",
      paths: [],
      related_ids: [],
    };
    paths = "[]";
    relations = "";
  }

  async function run(
    command: Command,
    reload = true,
    okText = t("common.saved"),
  ): Promise<boolean> {
    busy = true;
    message = "";
    messageIsError = false;
    try {
      const submitted = draft;
      const result = await request(command);
      if (reload && result.type === "memory_saved" &&
          draft === submitted && result.record.id === selectedId) {
        edit(result.record);
      }
      message = okText;
      return true;
    } catch (error) {
      messageIsError = true;
      message = error instanceof Error ? error.message : String(error);
      return false;
    } finally {
      busy = false;
    }
  }

  async function submitFeedback(
    usageId: string,
    memoryId: string,
    kind: "correct" | "inapplicable" | "error",
    note = "",
  ): Promise<void> {
    const okText =
      kind === "correct"
        ? t("memory.notice.feedbackAccurate")
        : kind === "inapplicable"
          ? t("memory.notice.feedbackIrrelevant")
          : t("memory.notice.feedbackWrong");
    const ok = await run(
      {
        type: "memory_feedback",
        usage_id: usageId,
        memory_id: memoryId,
        kind,
        note,
      },
      false,
      okText,
    );
    if (
      ok &&
      pendingFeedback?.usageId === usageId &&
      pendingFeedback?.memoryId === memoryId
    ) {
      pendingFeedback = null;
    }
  }

  function openFeedbackComposer(
    key: string,
    usageId: string,
    memoryId: string,
    kind: "inapplicable" | "error",
  ): void {
    if (pendingFeedback?.key === key && pendingFeedback.kind === kind) {
      pendingFeedback = null;
      return;
    }
    const note = pendingFeedback?.key === key ? pendingFeedback.note : "";
    pendingFeedback = { key, usageId, memoryId, kind, note };
  }

  function focusInput(node: HTMLInputElement): void {
    node.focus();
  }

  async function submitPendingFeedback(): Promise<void> {
    if (!pendingFeedback || busy || !connected) return;
    const { usageId, memoryId, kind, note } = pendingFeedback;
    await submitFeedback(usageId, memoryId, kind, note.trim());
  }

  async function save(): Promise<void> {
    if (!draft) return;
    try {
      const record = $state.snapshot(draft);
      record.paths = JSON.parse(paths);
      record.related_ids = relations
        .split(/\n/)
        .map((v) => v.trim())
        .filter(Boolean);
      selectedId = record.id;
      await run({
        type: "save_memory",
        record,
        expected_version: record.version,
        reason: t("memory.reason.userEdited"),
      });
    } catch (error) {
      messageIsError = true;
      message = error instanceof Error ? error.message : String(error);
    }
  }

  async function setRecordStatus(
    record: MemoryRecord,
    status: string,
  ): Promise<void> {
    const label = statuses[status] ?? status;
    await run(
      {
        type: "save_memory",
        record: { ...record, status },
        expected_version: record.version,
        reason: t("memory.reason.userStatus", { status: label }),
      },
      true,
      t("memory.notice.statusChanged", { status: label }),
    );
  }

  function resetLibraryFilters(): void {
    scopeFilter = "all";
    statusFilter = "all";
    purposeFilter = "all";
    lockedOnly = false;
    search = "";
  }

  function closeDetail(): void {
    draft = null;
    selectedId = "";
    copiedContent = false;
  }

  function scrollCardIntoView(memoryId: string): void {
    const escaped =
      typeof CSS !== "undefined" && typeof CSS.escape === "function"
        ? CSS.escape(memoryId)
        : memoryId.replace(/"/g, '\\"');
    const card = document.querySelector<HTMLElement>(
      `[data-memory-card-id="${escaped}"]`,
    );
    card?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  }

  async function stepSelection(delta: -1 | 1): Promise<void> {
    if (filteredRecords.length === 0) return;
    let nextIdx: number;
    if (selectedIndex < 0) {
      nextIdx = delta > 0 ? 0 : filteredRecords.length - 1;
    } else {
      nextIdx = Math.max(
        0,
        Math.min(filteredRecords.length - 1, selectedIndex + delta),
      );
      if (nextIdx === selectedIndex) return;
    }
    if (nextIdx >= pageLimit) {
      pageLimit = nextIdx + pageRows;
    }
    const target = filteredRecords[nextIdx];
    if (!target) return;
    pick(target);
    copiedContent = false;
    await tick();
    scrollCardIntoView(target.id);
  }

  async function copyDraftContent(): Promise<void> {
    if (!draft) return;
    const text = draft.content ?? "";
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const el = document.createElement("textarea");
        el.value = text;
        el.style.position = "fixed";
        el.style.opacity = "0";
        document.body.appendChild(el);
        el.select();
        document.execCommand("copy");
        document.body.removeChild(el);
      }
      copiedContent = true;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copiedContent = false;
        copyTimer = null;
      }, 1800);
    } catch (error) {
      messageIsError = true;
      message = error instanceof Error ? error.message : String(error);
    }
  }

  async function jumpToMemory(memoryId: string): Promise<void> {
    const target = recordById.get(memoryId);
    if (!target) return;
    const relaxed = relaxFiltersForRecord(libraryFilters, target);
    scopeFilter = relaxed.scope;
    statusFilter = relaxed.status;
    purposeFilter = relaxed.purpose;
    lockedOnly = relaxed.lockedOnly;
    search = relaxed.search;
    tab = "library";
    libraryView = "list";
    pick(target);
    copiedContent = false;
    await tick();
    const idx = filteredRecords.findIndex((r) => r.id === target.id);
    if (idx >= pageLimit) {
      pageLimit = idx + pageRows;
      await tick();
    }
    scrollCardIntoView(target.id);
  }

  function isEditableTarget(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    const tag = target.tagName;
    return (
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      target.isContentEditable
    );
  }

  $effect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing || event.metaKey || event.ctrlKey || event.altKey) {
        return;
      }
      if (event.key === "Escape" && tab === "library" && draft !== null) {
        if (pendingFeedback) return;
        event.preventDefault();
        event.stopPropagation();
        closeDetail();
        return;
      }
      if (
        tab !== "library" ||
        libraryView !== "list" ||
        filteredRecords.length === 0 ||
        isEditableTarget(event.target)
      ) {
        return;
      }
      if (event.key === "ArrowDown" || event.key === "j") {
        event.preventDefault();
        void stepSelection(1);
      } else if (event.key === "ArrowUp" || event.key === "k") {
        event.preventDefault();
        void stepSelection(-1);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      if (copyTimer) {
        clearTimeout(copyTimer);
        copyTimer = null;
      }
    };
  });

  function statusTone(status: string): string {
    if (status === "active") return "success";
    if (status === "tentative") return "warn";
    if (status === "conflict" || status === "deleted") return "danger";
    return "";
  }
</script>

{#if !connected || !settings}
  <div class="memory-disconnected">
    <div class="empty-card">
      <div class="empty-icon"><WifiOff size={22} /></div>
      <h2>{connected ? t("memory.loadingConfig") : t("memory.disconnectedTitle")}</h2>
      <p class="secondary">{t("memory.disconnectedDesc")}</p>
      <div class="row-gap">
        {#if onBack}
          <button type="button" onclick={onBack}>
            <ChevronLeft size={14} />
            {t("common.back")}
          </button>
        {/if}
        {#if !connected && onOpenSettings}
          <button class="primary" onclick={() => onOpenSettings("connection")}>
            {t("launch.connectionSettings")}
            <ArrowUpRight size={15} />
          </button>
        {/if}
      </div>
    </div>
  </div>
{:else}
  <div class="memory-studio">
    <header class="mem-header">
      <div class="mem-header-left">
        <h1>{t("memory.title")}</h1>
        <div class="mem-badges">
          {#if maintenanceHealthy}
            <button
              type="button"
              class="health-dot-btn"
              aria-label={healthSummary}
              title={t("memory.healthClickHint", { summary: healthSummary })}
              onclick={() => onOpenSettings?.("memory")}
            >
              <span class="status-dot online" aria-hidden="true"></span>
            </button>
          {:else}
            {#if !settings.memory.enabled}
              <button
                type="button"
                class="pill status-pill-btn"
                title={t("memory.healthClickHint", { summary: healthSummary })}
                onclick={() => onOpenSettings?.("memory")}
              >
                <span class="status-dot" aria-hidden="true"></span>
                {t("memory.pill.off")}
              </button>
            {:else if settings.memory.maintenance_paused}
              <button
                type="button"
                class="pill warn status-pill-btn"
                title={t("memory.healthClickHint", { summary: healthSummary })}
                onclick={() => onOpenSettings?.("memory")}
              >
                <span class="status-dot waiting" aria-hidden="true"></span>
                {t("memory.pill.paused")}
              </button>
            {/if}
            {#if settings.memory.enabled && hasIndexError}
              <button
                type="button"
                class="pill danger status-pill-btn"
                title={t("memory.indexClickHint", { index: indexStatusText })}
                onclick={() => onOpenSettings?.("memory")}
              >
                {t("memory.pill.indexIssue")}
              </button>
            {/if}
          {/if}
          {#if conflictCount > 0}
            <button
              type="button"
              class="pill danger status-pill-btn"
              title={t("memory.pill.conflictsTitle", { count: conflictCount })}
              onclick={() => {
                tab = "library";
                statusFilter = "conflict";
              }}
            >
              {t("memory.pill.conflicts", { count: conflictCount })}
            </button>
          {/if}
        </div>
      </div>

      <div class="row-gap">
        {#if moreHistory}
          <button type="button" class="sm" disabled={!connected || busy}
            onclick={() => tab === "library" ? historyRowsShown = detailLimit + pageRows : refresh(true)}>
            {t("memory.loadOlder")}
          </button>
        {/if}
        <button
          type="button"
          class="icon-btn"
          aria-label={t("common.refresh")}
          title={t("common.refresh")}
          disabled={!connected || busy}
          onclick={() => refresh()}
        >
          <RefreshCw size={14} class={busy ? "spin" : ""} />
        </button>
        <button
          type="button"
          class="sm primary"
          aria-label={t("memory.newMemory")}
          title={t("memory.newMemory")}
          disabled={!connected}
          onclick={create}
        >
          <Plus size={13} />
          <span>{t("memory.new")}</span>
        </button>
        {#if onBack}
          <button
            type="button"
            class="icon-btn"
            aria-label={t("common.back")}
            title={t("memory.closeTitle")}
            onclick={onBack}
          >
            <X size={16} />
          </button>
        {/if}
      </div>
    </header>

    <div class="mem-subbar">
      <nav class="segmented" aria-label={t("memory.navLabel")}>
        <button
          type="button"
          class:active={tab === "library"}
          onclick={() => (tab = "library")}
        >
          <BookOpen size={13} />
          <span>{t("memory.tab.library")}</span>
          <span class="tab-num tabular">{liveRecords.length}</span>
        </button>
        <button
          type="button"
          class:active={tab === "changes"}
          onclick={() => (tab = "changes")}
        >
          <GitCompareArrows size={13} />
          <span>{t("memory.tab.changes")}</span>
          <span class="tab-num tabular">{snapshot?.changes.length ?? 0}</span>
        </button>
        <button
          type="button"
          class:active={tab === "recall"}
          onclick={() => (tab = "recall")}
        >
          <Sparkles size={13} />
          <span>{t("memory.tab.recalls")}</span>
          <span class="tab-num tabular">{snapshot?.usages.length ?? 0}</span>
        </button>
        <button
          type="button"
          class:active={tab === "jobs"}
          onclick={() => (tab = "jobs")}
        >
          <Cpu size={13} />
          <span>{t("memory.tab.jobs")}</span>
          <span class="tab-num tabular">{snapshot?.jobs.length ?? 0}</span>
          {#if failedJobs > 0}
            <span class="fail-dot" title={t("memory.failedJobsTitle", { count: failedJobs })}></span>
          {/if}
        </button>
      </nav>

      {#if message}
        <span
          role="status"
          class="inline-status"
          class:is-error={messageIsError}
        >
          {tDynamic(message)}
        </span>
      {/if}
    </div>

    {#if tab === "library"}
      <div class="library-shell" class:has-draft={draft !== null}>
        <aside class="scope-rail" aria-label={t("memory.scopeRailLabel")}>
          <div class="scope-rail-title">{t("memory.browseByScope")}</div>
          <div class="scope-list">
            {#each scopeBuckets as bucket (bucket.scope)}
              <button
                type="button"
                class="scope-item"
                class:active={scopeFilter === bucket.scope}
                title={bucket.scope === "all" ? t("memory.allScopes") : bucket.scope}
                onclick={() => (scopeFilter = bucket.scope)}
              >
                <span class="scope-name">{bucket.label}</span>
                <span class="scope-count tabular">{bucket.count}</span>
              </button>
            {/each}
          </div>
        </aside>

        <section class="lib-main-pane">
          <div class="lib-controls">
            <div class="lib-controls-row">
              <div class="lib-controls-left">
                <div class="search-box lib-search">
                  <span class="search-icon"><Search size={13} /></span>
                  <input
                    aria-label={t("memory.searchLabel")}
                    placeholder={t("memory.searchPlaceholder")}
                    bind:value={search}
                  />
                  {#if search}
                    <button
                      type="button"
                      class="search-clear-btn"
                      aria-label={t("memory.clearSearch")}
                      title={t("memory.clearSearch")}
                      onclick={() => (search = "")}
                    >
                      <X size={12} />
                    </button>
                  {/if}
                </div>

                <select
                  class="compact-select mobile-scope-select"
                  aria-label={t("memory.filterWorkspace")}
                  bind:value={scopeFilter}
                >
                  {#each scopeBuckets as bucket (bucket.scope)}
                    <option value={bucket.scope}>
                      {bucket.label} ({bucket.count})
                    </option>
                  {/each}
                </select>

                <div class="status-filters" role="group" aria-label={t("memory.statusFilters")}>
                  <button
                    type="button"
                    class="filter-chip"
                    class:active={statusFilter === "all"}
                    onclick={() => (statusFilter = "all")}
                  >
                    <span>{t("common.all")}</span>
                    <span class="chip-count tabular">{statusCounts.all}</span>
                  </button>
                  {#if statusCounts.conflict > 0 || statusFilter === "conflict"}
                    <button
                      type="button"
                      class="filter-chip conflict"
                      class:active={statusFilter === "conflict"}
                      onclick={() => (statusFilter = "conflict")}
                    >
                      <span>{t("status.memory.conflict")}</span>
                      <span class="chip-count tabular">{statusCounts.conflict}</span>
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="filter-chip"
                    class:active={statusFilter === "active"}
                    onclick={() => (statusFilter = "active")}
                  >
                    <span>{t("status.memory.active")}</span>
                    <span class="chip-count tabular">{statusCounts.active}</span>
                  </button>
                  <button
                    type="button"
                    class="filter-chip"
                    class:active={statusFilter === "tentative"}
                    onclick={() => (statusFilter = "tentative")}
                  >
                    <span>{t("status.memory.tentative")}</span>
                    <span class="chip-count tabular">{statusCounts.tentative}</span>
                  </button>
                  <button
                    type="button"
                    class="filter-chip"
                    class:active={statusFilter === "archived"}
                    onclick={() => (statusFilter = "archived")}
                  >
                    <span>{t("memory.filter.archivedDeleted")}</span>
                    <span class="chip-count tabular">{statusCounts.archived}</span>
                  </button>
                </div>
              </div>

              <div class="lib-controls-right">
                <select
                  class="compact-select"
                  aria-label={t("memory.sortLabel")}
                  bind:value={sortBy}
                >
                  <option value="updated">{t("memory.sort.updated")}</option>
                  <option value="recalls">{t("memory.sort.recalls")}</option>
                  <option value="confidence">{t("memory.sort.confidence")}</option>
                </select>

                <div class="segmented view-toggle" role="tablist" aria-label={t("memory.viewLabel")}>
                  <button
                    type="button"
                    role="tab"
                    class:active={libraryView === "list"}
                    aria-selected={libraryView === "list"}
                    aria-label={t("memory.view.list")}
                    title={t("memory.view.listTitle")}
                    onclick={() => (libraryView = "list")}
                  >
                    <List size={14} />
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class:active={libraryView === "graph"}
                    aria-selected={libraryView === "graph"}
                    aria-label={t("memory.view.graph")}
                    title={t("memory.view.graphTitle")}
                    onclick={() => (libraryView = "graph")}
                  >
                    <Network size={14} />
                  </button>
                </div>
              </div>
            </div>

            <div class="lib-subfilters">
              <div class="purpose-filters" role="group" aria-label={t("memory.purposeFilters")}>
                <button
                  type="button"
                  class="filter-chip"
                  class:active={purposeFilter === "all"}
                  onclick={() => (purposeFilter = "all")}
                >
                  <span>{t("memory.purpose.all")}</span>
                  <span class="chip-count tabular">{purposeCounts.all}</span>
                </button>
                {#each MEMORY_PURPOSES as purpose (purpose)}
                  <button
                    type="button"
                    class="filter-chip"
                    class:active={purposeFilter === purpose}
                    onclick={() => (purposeFilter = purpose)}
                  >
                    <span>{purposeLabel(purpose)}</span>
                    <span class="chip-count tabular">{purposeCounts[purpose]}</span>
                  </button>
                {/each}
              </div>

              <div class="subfilter-actions">
                <label class="locked-toggle" class:active={lockedOnly}>
                  <input type="checkbox" bind:checked={lockedOnly} />
                  <Lock size={11} />
                  <span>{t("memory.lockedOnly")}</span>
                  <span class="chip-count tabular">{lockedCount}</span>
                </label>

                {#if hasFilters}
                  <button
                    type="button"
                    class="filter-reset-btn"
                    onclick={resetLibraryFilters}
                  >
                    <RotateCcw size={11} />
                    <span>{t("memory.resetFilters")}</span>
                  </button>
                {/if}
              </div>
            </div>
          </div>

          {#if libraryView === "list"}
            <div class="lib-list-scroll">
              {#if pagedRecords.length > 0}
                <div class="mem-card-list">
                  {#each pagedRecords as record (record.id)}
                    {@const recalls = recallCounts.get(record.id) ?? 0}
                    {@const titleParts = buildHighlightParts(record.title || t("common.untitled"), search)}
                    {@const excerptParts = buildExcerptHighlightParts(record.content, search)}
                    <button
                      type="button"
                      class="mem-card"
                      class:selected={selectedId === record.id}
                      data-memory-card-id={record.id}
                      onclick={() => pick(record)}
                    >
                      <div class="mem-card-head">
                        <div class="mem-card-titles">
                          <strong class="mem-card-title">
                            {#each titleParts as part}
                              {#if part.match}
                                <mark class="search-hit">{part.text}</mark>
                              {:else}
                                {part.text}
                              {/if}
                            {/each}
                          </strong>
                          {#if isRecordLocked(record)}
                            <span
                              class="mem-lock-icon"
                              title={t("memory.lockedBadge")}
                              aria-label={t("memory.lockedBadge")}
                            >
                              <Lock size={11} />
                            </span>
                          {/if}
                          {#if record.purpose}
                            <span class="purpose-badge">
                              {purposeLabel(record.purpose)}
                            </span>
                          {/if}
                          {#if record.status !== "active"}
                            <span class={`pill sm-pill ${statusTone(record.status)}`}>
                              {statuses[record.status] ?? record.status}
                            </span>
                          {/if}
                        </div>
                        {#if record.updated_at || record.created_at}
                          <span class="mem-card-time tabular">
                            {formatDateTime(record.updated_at || record.created_at)}
                          </span>
                        {/if}
                      </div>

                      {#if record.content}
                        <p class="mem-card-excerpt">
                          {#each excerptParts as part}
                            {#if part.match}
                              <mark class="search-hit">{part.text}</mark>
                            {:else}
                              {part.text}
                            {/if}
                          {/each}
                        </p>
                      {/if}

                      <div class="mem-card-meta">
                        <span class="mem-card-scope" title={record.scope}>
                          {shortPath(record.scope)}
                        </span>
                        <span class="meta-stat tabular" title={t("memory.recallCountTitle", { count: recalls })}>
                          <Sparkles size={11} />
                          {recalls}
                        </span>
                        <span class="meta-stat tabular" title={t("memory.confidence")}>
                          <Gauge size={11} />
                          {Math.round(record.confidence * 100)}%
                        </span>
                      </div>
                    </button>
                  {/each}
                </div>

                {#if pagedRecords.length < filteredRecords.length}
                  <div class="load-more">
                    <button
                      type="button"
                      class="sm"
                      onclick={() => (pageLimit += pageRows)}
                    >
                      {t("memory.loadMore", { shown: pagedRecords.length, total: filteredRecords.length })}
                    </button>
                  </div>
                {/if}
              {:else}
                <div class="list-empty">
                  <p>
                    {hasFilters
                      ? t("memory.emptyFiltered")
                      : t("memory.empty")}
                  </p>
                  {#if hasFilters}
                    <button
                      type="button"
                      class="sm"
                      onclick={resetLibraryFilters}
                    >
                      <RotateCcw size={12} />
                      <span>{t("memory.resetFilters")}</span>
                    </button>
                  {/if}
                </div>
              {/if}
            </div>
          {:else}
            <div class="graph-host">
              {#if filteredRecords.length > pageLimit}
                <div class="graph-cap-banner">
                  <span>
                    {t("memory.graphShowing", { shown: graphRecords.length, total: filteredRecords.length })} <button class="sm" type="button" onclick={() => (pageLimit += pageRows)}>{t("memory.graphShowMore")}</button>
                  </span>
                </div>
              {/if}
              <MemoryGraph
                records={graphRecords}
                usages={snapshot?.usages ?? []}
                matches={graphMatches}
                {selectedId}
                onSelect={pick}
              />
            </div>
          {/if}
        </section>

        {#if draft}
          <section class="lib-editor-pane" aria-label={t("memory.detailLabel")}>
            <div class="inspector-bar">
              <div class="row-gap">
                <strong>{t("memory.detailLabel")}</strong>
                {#if current}
                  <span class="pill sm-pill tabular">v{current.version}</span>
                {:else}
                  <span class="pill sm-pill accent">{t("memory.newDraft")}</span>
                {/if}
              </div>
              <div class="inspector-actions">
                {#if selectedIndex >= 0}
                  <span class="inspector-pos tabular" data-inspector-position>
                    {t("memory.recordPosition", {
                      index: selectedIndex + 1,
                      total: filteredRecords.length,
                    })}
                  </span>
                  <button
                    type="button"
                    class="icon-btn"
                    aria-label={t("memory.prevRecord")}
                    title={t("memory.prevRecord")}
                    disabled={selectedIndex <= 0}
                    onclick={() => void stepSelection(-1)}
                  >
                    <ChevronUp size={15} />
                  </button>
                  <button
                    type="button"
                    class="icon-btn"
                    aria-label={t("memory.nextRecord")}
                    title={t("memory.nextRecord")}
                    disabled={selectedIndex >= filteredRecords.length - 1}
                    onclick={() => void stepSelection(1)}
                  >
                    <ChevronDown size={15} />
                  </button>
                {/if}
                <button
                  type="button"
                  class="icon-btn"
                  class:is-copied={copiedContent}
                  aria-label={copiedContent ? t("memory.copiedContent") : t("memory.copyContent")}
                  title={copiedContent ? t("memory.copiedContent") : t("memory.copyContent")}
                  onclick={() => void copyDraftContent()}
                >
                  {#if copiedContent}
                    <Check size={14} />
                  {:else}
                    <Copy size={14} />
                  {/if}
                </button>
                <button
                  type="button"
                  class="icon-btn"
                  aria-label={t("memory.closeDetail")}
                  title={t("memory.closeDetail")}
                  onclick={closeDetail}
                >
                  <X size={15} />
                </button>
              </div>
            </div>
            <div class="editor-scroll">
              {#if current && current.version !== draft.version}
                <div class="version-banner">
                  <span>{t("memory.newerVersion", { version: current.version })}</span>
                  <button type="button" class="sm" onclick={() => pick(current!)}>
                    {t("memory.loadLatest")}
                  </button>
                </div>
              {/if}

              {#if current && draft.status === "conflict"}
                <div class="conflict-banner">
                  <span>{t("memory.conflictHint")}</span>
                  <button
                    type="button"
                    class="sm"
                    disabled={busy}
                    onclick={() => setRecordStatus(current!, "active")}
                  >
                    {t("memory.markActive")}
                  </button>
                </div>
              {/if}

              {#if current && draft.status === "tentative"}
                <div class="tentative-banner">
                  <span>{t("memory.tentativeHint")}</span>
                  <div class="banner-actions">
                    <button
                      type="button"
                      class="sm primary"
                      disabled={busy}
                      onclick={() => setRecordStatus(current!, "active")}
                    >
                      {t("memory.confirmActive")}
                    </button>
                    <button
                      type="button"
                      class="sm"
                      disabled={busy}
                      onclick={() => setRecordStatus(current!, "archived")}
                    >
                      {t("common.archive")}
                    </button>
                  </div>
                </div>
              {/if}

              <div class="editor-head">
                <input
                  class="editor-title-input"
                  aria-label={t("memory.titleInputLabel")}
                  bind:value={draft.title}
                  placeholder={t("memory.titlePlaceholder")}
                />
                {#if current?.updated_at}
                  <span class="muted tabular">
                    {t("memory.updatedAt", { time: formatDateTime(current.updated_at) })}
                  </span>
                {/if}
              </div>

              <div class="field">
                <label class="field-label" for="mem-content">{t("memory.contentLabel")}</label>
                <textarea
                  id="mem-content"
                  rows="8"
                  bind:value={draft.content}
                  placeholder={t("memory.contentPlaceholder")}
                ></textarea>
              </div>

              <div class="field-grid">
                <div class="field">
                  <label class="field-label" for="mem-scope">{t("memory.scopeLabel")}</label>
                  <input
                    id="mem-scope"
                    bind:value={draft.scope}
                    placeholder={t("memory.scopePlaceholder")}
                  />
                </div>
                <div class="field">
                  <label class="field-label" for="mem-status">{t("memory.statusLabel")}</label>
                  <select id="mem-status" bind:value={draft.status}>
                    {#each Object.entries(statuses) as [v, label]}
                      <option value={v}>{label}</option>
                    {/each}
                  </select>
                </div>
              </div>

              <div class="field">
                <label class="field-label" for="mem-confidence">
                  {t("memory.confidence")}
                  <span class="tabular confidence-val">
                    {Math.round(draft.confidence * 100)}%
                  </span>
                </label>
                <div class="confidence-control">
                  <input
                    id="mem-confidence"
                    type="range"
                    min="0"
                    max="1"
                    step="0.05"
                    bind:value={draft.confidence}
                  />
                  <input
                    aria-label={t("memory.confidenceValueLabel")}
                    class="confidence-num"
                    type="number"
                    min="0"
                    max="1"
                    step="0.05"
                    bind:value={draft.confidence}
                  />
                </div>
              </div>

              <div class="toggle-strip">
                <label class="switch-row">
                  <input type="checkbox" bind:checked={draft.inference} />
                  <span>{t("memory.inferred")}</span>
                </label>
              </div>

              {#if current}
                <details class="disclosure" bind:open={historyOpen}>
                  <summary>
                    <span class="row-gap">
                      <History size={14} />
                      <span>
                        {t("memory.evidenceAndHistory")}
                        {#if history} ({history.evidence.length} / {history.revisions.length}){/if}
                      </span>
                    </span>
                    <ChevronDown size={14} />
                  </summary>
                  <div class="disclosure-body">
                    {#if stability}
                      <div class="sub-list">
                        <span class="sub-heading">{t("memory.stability")}</span>
                        <div class="sub-card">
                          <strong class="tabular">
                            {t("memory.stabilityScore", {
                              strength: stability.resistance.toFixed(2),
                              tasks: Math.round(stability.half_life_tasks),
                              days: Math.round(stability.half_life_days),
                            })}
                          </strong>
                          <span class="muted tabular">
                            {t("memory.stabilityClock", {
                              weight: stability.activity_weight_pct,
                              subsequent: stability.subsequent_tasks,
                              inapplicable: stability.inapplicable_tasks,
                            })}
                          </span>
                          <span class="muted">
                            {t("memory.stabilityEvidence", {
                              tasks: stability.independent_tasks,
                              date: formatDateTime(stability.last_supported_at),
                            })}
                          </span>
                          {#if stability.dormant_protected}
                            <span class="muted">{t("memory.stabilityDormantProtected")}</span>
                          {/if}
                          <span>{t("memory.stabilityHint")}</span>
                        </div>
                      </div>
                    {/if}
                    {#if (history?.evidence.length ?? 0) > 0}
                      <div class="sub-list">
                        <span class="sub-heading">{t("memory.sourceEvidence")}</span>
                        {#each history?.evidence ?? [] as e}
                          <article class="sub-card">
                            <div class="row-between">
                              <strong>{e.kind}</strong>
                              <span class="muted tabular">
                                {formatDateTime(e.created_at)}
                              </span>
                            </div>
                            <code class="muted">
                              {e.id}{e.truncated ? t("memory.truncated") : ""}
                            </code>
                            <pre class="code-well">{e.content}</pre>
                          </article>
                        {/each}
                      </div>
                    {/if}

                    {#if (history?.revisions.length ?? 0) > 0}
                      <div class="sub-list">
                        <span class="sub-heading">{t("memory.revisionHistory")}</span>
                        {#each history?.revisions ?? [] as rev}
                          <article class="sub-card">
                            <div class="row-between">
                              <div class="row-gap">
                                <span class="pill sm-pill tabular">
                                  v{rev.version}
                                </span>
                                <strong>{rev.actor}</strong>
                                <span class="muted">{rev.reason}</span>
                              </div>
                              <button
                                type="button"
                                class="sm"
                                disabled={busy ||
                                  !current ||
                                  rev.memory_id !== current.id ||
                                  rev.version === current.version}
                                onclick={() =>
                                  run(
                                    {
                                      type: "restore_memory",
                                      memory_id: current!.id,
                                      revision: rev.version,
                                      expected_version: current!.version,
                                    },
                                    true,
                                    t("memory.notice.restoredVersion", { version: rev.version }),
                                  )}
                              >
                                <RotateCcw size={12} />
                                {t("memory.restoreVersion")}
                              </button>
                            </div>
                            <p class="rev-content">{rev.record.content}</p>
                          </article>
                        {/each}
                      </div>
                    {/if}

                    {#if historyError}
                      <p role="alert">{tDynamic(historyError)}</p>
                    {:else if !history}
                      <p class="muted">{t("memory.loadingHistory")}</p>
                    {:else if !history.evidence.length && !history.revisions.length}
                      <p class="muted">{t("memory.noEvidenceOrHistory")}</p>
                    {/if}
                  </div>
                </details>
              {/if}

              <details class="disclosure">
                <summary>
                  <span class="row-gap">
                    <SlidersHorizontal size={14} />
                    <span>{t("memory.advanced")}</span>
                  </span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  <div class="field-grid">
                    <div class="field">
                      <label class="field-label" for="mem-scope-reason">
                        {t("memory.scopeReason")}
                      </label>
                      <input
                        id="mem-scope-reason"
                        bind:value={draft.scope_reason}
                      />
                    </div>
                    <div class="field">
                      <label class="field-label" for="mem-valid-until">
                        {t("memory.validUntil")}
                      </label>
                      <input
                        id="mem-valid-until"
                        value={draft.valid_until || ""}
                        oninput={(e) => {
                          if (draft)
                            draft.valid_until = e.currentTarget.value || null;
                        }}
                        placeholder="2026-12-01T00:00:00Z"
                      />
                    </div>
                  </div>
                  <div class="field">
                    <label class="field-label" for="mem-relations">
                      {t("memory.relationsLabel")}
                    </label>
                    <textarea
                      id="mem-relations"
                      class="mono-field"
                      rows="3"
                      bind:value={relations}
                    ></textarea>
                  </div>
                  <div class="field">
                    <label class="field-label" for="mem-paths">
                      {t("memory.locatorsLabel")}
                    </label>
                    <textarea
                      id="mem-paths"
                      class="mono-field"
                      rows="5"
                      bind:value={paths}
                    ></textarea>
                  </div>
                </div>
              </details>
            </div>

            <footer class="editor-footer">
              <div class="row-gap">
                {#if current}
                  <button
                    type="button"
                    class="sm"
                    disabled={busy}
                    onclick={() =>
                      setRecordStatus(
                        current!,
                        current!.status === "archived" ||
                          current!.status === "deleted"
                          ? "active"
                          : "archived",
                      )}
                  >
                    {#if ["archived", "deleted"].includes(current.status)}
                      <RotateCcw size={13} />
                      <span>{t("common.restore")}</span>
                    {:else}
                      <Archive size={13} />
                      <span>{t("common.archive")}</span>
                    {/if}
                  </button>
                  <button
                    type="button"
                    class="sm danger"
                    disabled={busy || current.status === "deleted"}
                    onclick={() => setRecordStatus(current!, "deleted")}
                  >
                    <Trash2 size={13} />
                    <span>{t("common.delete")}</span>
                  </button>
                {/if}
              </div>

              <button
                type="button"
                class="primary sm"
                disabled={busy || !connected || !draft.title.trim()}
                onclick={save}
              >
                <Save size={13} />
                <span>{busy ? t("common.saving") : t("memory.saveMemory")}</span>
              </button>
            </footer>
          </section>
        {/if}
      </div>
    {:else if tab === "changes"}
      <div class="mem-scroll-tab">
        <div class="mem-container">
          <div class="tab-toolbar">
            <div class="search-box tab-search">
              <span class="search-icon"><Search size={13} /></span>
              <input
                aria-label={t("memory.changesSearchLabel")}
                placeholder={t("memory.changesSearchPlaceholder")}
                bind:value={changesSearch}
              />
              {#if changesSearch}
                <button
                  type="button"
                  class="search-clear-btn"
                  aria-label={t("memory.clearSearch")}
                  title={t("memory.clearSearch")}
                  onclick={() => (changesSearch = "")}
                >
                  <X size={12} />
                </button>
              {/if}
            </div>
          </div>

          {#each filteredChanges as c (c.id)}
            {@const diff = computeLineDiffPanels(c.before?.content, c.after.content)}
            {@const canJump = recordById.has(c.memory_id)}
            <article class="change-card">
              <div class="row-between change-head">
                <div class="row-gap">
                  {#if canJump}
                    <button
                      type="button"
                      class="memory-jump-btn"
                      title={t("memory.viewMemory")}
                      onclick={() => void jumpToMemory(c.memory_id)}
                    >
                      <span>{c.after.title}</span>
                      <ArrowUpRight size={13} />
                    </button>
                  {:else}
                    <strong>{c.after.title}</strong>
                  {/if}
                  <span class="pill sm-pill tabular">v{c.after.version}</span>
                  <span class="muted">
                    {c.actor} · {formatDateTime(c.created_at)}
                  </span>
                </div>
                <button
                  type="button"
                  class="sm"
                  disabled={busy ||
                    !snapshot?.records.some(
                      (r) => r.id === c.memory_id && r.version === c.after.version,
                    )}
                  onclick={() =>
                    run(
                      {
                        type: "undo_memory_change",
                        change_id: c.id,
                        expected_version: c.after.version,
                      },
                      false,
                      t("memory.notice.changeUndone"),
                    )}
                >
                  <RotateCcw size={12} />
                  {t("memory.undoChange")}
                </button>
              </div>

              {#if c.reason}
                <p class="change-reason">{c.reason}</p>
              {/if}

              <div class="diff-grid">
                <div class="diff-pane before">
                  <div class="diff-pane-head">
                    <span>{t("memory.before")}</span>
                    <div class="row-gap">
                      {#if diff.removedCount > 0}
                        <span class="diff-stat removed tabular">-{diff.removedCount}</span>
                      {/if}
                      {#if c.before?.status}
                        <span class="muted">
                          {statuses[c.before.status] ?? c.before.status}
                        </span>
                      {/if}
                    </div>
                  </div>
                  {#if diff.before.length > 0}
                    <div class="diff-lines" role="region" aria-label={t("memory.before")}>
                      {#each diff.before as line (`b-${line.lineNo}`)}
                        <div class={`diff-line ${line.kind}`} data-diff-kind={line.kind}>
                          <span class="diff-gutter tabular">{line.lineNo}</span>
                          <span class="diff-sign" aria-hidden="true">{line.kind === "removed" ? "-" : " "}</span>
                          <span class="diff-text">{line.text || " "}</span>
                        </div>
                      {/each}
                    </div>
                  {:else}
                    <pre class="diff-empty-note">{t("memory.newEntry")}</pre>
                  {/if}
                </div>
                <div class="diff-pane after">
                  <div class="diff-pane-head">
                    <span>{t("memory.after")}</span>
                    <div class="row-gap">
                      {#if diff.addedCount > 0}
                        <span class="diff-stat added tabular">+{diff.addedCount}</span>
                      {/if}
                      <span class="muted">
                        {statuses[c.after.status] ?? c.after.status}
                      </span>
                    </div>
                  </div>
                  <div class="diff-lines" role="region" aria-label={t("memory.after")}>
                    {#each diff.after as line (`a-${line.lineNo}`)}
                      <div class={`diff-line ${line.kind}`} data-diff-kind={line.kind}>
                        <span class="diff-gutter tabular">{line.lineNo}</span>
                        <span class="diff-sign" aria-hidden="true">{line.kind === "added" ? "+" : " "}</span>
                        <span class="diff-text">{line.text || " "}</span>
                      </div>
                    {/each}
                  </div>
                </div>
              </div>

              <details class="disclosure">
                <summary>
                  <span>{t("memory.sourcesAndRaw")}</span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  <pre class="code-well">{JSON.stringify(c, null, 2)}</pre>
                </div>
              </details>
            </article>
          {:else}
            <div class="tab-empty">
              {changesSearch.trim()
                ? t("memory.noMatchingChanges")
                : t("memory.noChanges")}
            </div>
          {/each}
        </div>
      </div>
    {:else if tab === "recall"}
      <div class="mem-scroll-tab">
        <div class="mem-container">
          <div class="tab-toolbar">
            <div class="search-box tab-search">
              <span class="search-icon"><Search size={13} /></span>
              <input
                aria-label={t("memory.recallsSearchLabel")}
                placeholder={t("memory.recallsSearchPlaceholder")}
                bind:value={recallsSearch}
              />
              {#if recallsSearch}
                <button
                  type="button"
                  class="search-clear-btn"
                  aria-label={t("memory.clearSearch")}
                  title={t("memory.clearSearch")}
                  onclick={() => (recallsSearch = "")}
                >
                  <X size={12} />
                </button>
              {/if}
            </div>
          </div>

          {#each filteredUsages as u (u.id)}
            <article class="recall-card">
              <header class="row-between recall-head">
                <div class="row-gap">
                  <strong>{u.packet.role}</strong>
                  {#if resolveTaskLink(u.task_id)}
                    {@const taskLink = resolveTaskLink(u.task_id)!}
                    <a
                      class="conversation-link entity-chip entity-chip-conv entity-chip-compact"
                      href={taskLink.href}
                      title={t("markdown.taskIdTooltip", { id: taskLink.id })}
                      data-conversation-id={taskLink.id}
                      onclick={(event) => followConversationLink(event, taskLink.href)}
                    >
                      {taskLink.resolved ? taskLink.title : t("memory.taskRef", { id: taskLink.title })}
                    </a>
                  {:else}
                    <span class="pill sm-pill mono">
                      {t("memory.taskRef", { id: u.task_id.slice(0, 8) })}
                    </span>
                  {/if}
                  <span class="muted tabular">
                    {formatDateTime(u.created_at)}
                  </span>
                </div>
                <span class="muted tabular">
                  {t("memory.recallSummary", {
                    scope: shortPath(u.packet.scope),
                    chars: u.packet.estimated_chars,
                  })}
                </span>
              </header>

              <div class="recall-items">
                {#each u.packet.items as item, idx}
                  {@const itemKey = `${u.id}:${item.memory_id}:${idx}`}
                  {@const activeFeedback = pendingFeedback?.key === itemKey ? pendingFeedback : null}
                  {@const canJump = recordById.has(item.memory_id)}
                  <section class="recall-item">
                    <div class="row-between">
                      <div class="row-gap">
                        {#if canJump}
                          <button
                            type="button"
                            class="memory-jump-btn"
                            title={t("memory.viewMemory")}
                            onclick={() => void jumpToMemory(item.memory_id)}
                          >
                            <span>{item.title}</span>
                            <ArrowUpRight size={13} />
                          </button>
                        {:else}
                          <strong>{item.title}</strong>
                        {/if}
                        <span class="pill sm-pill tabular">v{item.version}</span>
                        {#if item.status !== "active"}
                          <span class={`pill sm-pill ${statusTone(item.status)}`}>
                            {statuses[item.status] ?? item.status}
                          </span>
                        {/if}
                        <span class="muted tabular" title={t("memory.confidence")}>
                          {Math.round(item.confidence * 100)}%
                        </span>
                      </div>
                    </div>
                    <p class="recall-content">{item.content}</p>
                    <div class="row-between recall-foot">
                      <span class="muted">
                        {item.purpose} · {item.reason}
                      </span>
                      <div class="recall-feedback-actions">
                        <button
                          type="button"
                          class="icon-btn recall-fb-btn"
                          aria-label={t("memory.feedback.accurate")}
                          title={t("memory.feedback.accurate")}
                          disabled={busy || !connected}
                          onclick={() =>
                            void submitFeedback(u.id, item.memory_id, "correct")}
                        >
                          <CheckCircle2 size={14} />
                        </button>
                        <button
                          type="button"
                          class="icon-btn recall-fb-btn"
                          class:is-active={activeFeedback?.kind === "inapplicable"}
                          aria-label={t("memory.feedback.irrelevant")}
                          title={t("memory.feedback.irrelevant")}
                          aria-pressed={activeFeedback?.kind === "inapplicable"}
                          disabled={busy || !connected}
                          onclick={() =>
                            openFeedbackComposer(
                              itemKey,
                              u.id,
                              item.memory_id,
                              "inapplicable",
                            )}
                        >
                          <Slash size={14} />
                        </button>
                        <button
                          type="button"
                          class="icon-btn recall-fb-btn is-danger"
                          class:is-active={activeFeedback?.kind === "error"}
                          aria-label={t("memory.feedback.wrong")}
                          title={t("memory.feedback.wrong")}
                          aria-pressed={activeFeedback?.kind === "error"}
                          disabled={busy || !connected}
                          onclick={() =>
                            openFeedbackComposer(
                              itemKey,
                              u.id,
                              item.memory_id,
                              "error",
                            )}
                        >
                          <AlertCircle size={14} />
                        </button>
                      </div>
                    </div>
                    {#if pendingFeedback && pendingFeedback.key === itemKey}
                      <form
                        class="recall-note-form"
                        onsubmit={(event) => {
                          event.preventDefault();
                          void submitPendingFeedback();
                        }}
                      >
                        <input
                          use:focusInput
                          use:protectComposition
                          aria-label={t("memory.feedbackNoteLabel")}
                          placeholder={pendingFeedback.kind === "error"
                            ? t("memory.feedbackWrongPlaceholder")
                            : t("memory.feedbackIrrelevantPlaceholder")}
                          bind:value={pendingFeedback.note}
                          onkeydown={(event) => {
                            if (event.isComposing || event.keyCode === 229) return;
                            if (event.key === "Escape") {
                              event.stopPropagation();
                              pendingFeedback = null;
                            }
                          }}
                        />
                        <button
                          type="submit"
                          class={pendingFeedback.kind === "error"
                            ? "sm danger"
                            : "sm primary"}
                          disabled={busy || !connected}
                        >
                          {t("common.submit")}
                        </button>
                        <button
                          type="button"
                          class="sm ghost"
                          disabled={busy}
                          onclick={() => (pendingFeedback = null)}
                        >
                          {t("common.cancel")}
                        </button>
                      </form>
                    {/if}
                  </section>
                {:else}
                  <p class="muted">{t("memory.noMemoryUsed")}</p>
                {/each}
              </div>

              {#if Object.keys(u.excluded).length > 0}
                <details class="disclosure">
                  <summary>
                    <span>{t("memory.excludedReasons")}</span>
                    <ChevronDown size={14} />
                  </summary>
                  <div class="disclosure-body">
                    {#each Object.entries(u.excluded) as [reason, count]}
                      <div class="excluded-row">
                        <span>{reason}</span>
                        <span class="secondary">{t("memory.countItems", { count })}</span>
                      </div>
                    {/each}
                  </div>
                </details>
              {/if}
            </article>
          {:else}
            <div class="tab-empty">
              {recallsSearch.trim()
                ? t("memory.noMatchingRecalls")
                : t("memory.noRecalls")}
            </div>
          {/each}
        </div>
      </div>
    {:else}
      <div class="mem-scroll-tab">
        <div class="mem-container">
          <div class="tab-toolbar">
            <div class="status-filters" role="group" aria-label={t("memory.jobsStatusFilters")}>
              <button
                type="button"
                class="filter-chip"
                class:active={jobsStatusFilter === "all"}
                onclick={() => (jobsStatusFilter = "all")}
              >
                <span>{t("memory.jobs.filter.all")}</span>
                <span class="chip-count tabular">{jobStatusCounts.all}</span>
              </button>
              <button
                type="button"
                class="filter-chip conflict"
                class:active={jobsStatusFilter === "failed"}
                onclick={() => (jobsStatusFilter = "failed")}
              >
                <span>{t("memory.jobs.filter.failed")}</span>
                <span class="chip-count tabular">{jobStatusCounts.failed}</span>
              </button>
              <button
                type="button"
                class="filter-chip"
                class:active={jobsStatusFilter === "running"}
                onclick={() => (jobsStatusFilter = "running")}
              >
                <span>{t("memory.jobs.filter.running")}</span>
                <span class="chip-count tabular">{jobStatusCounts.running}</span>
              </button>
              <button
                type="button"
                class="filter-chip"
                class:active={jobsStatusFilter === "succeeded"}
                onclick={() => (jobsStatusFilter = "succeeded")}
              >
                <span>{t("memory.jobs.filter.succeeded")}</span>
                <span class="chip-count tabular">{jobStatusCounts.succeeded}</span>
              </button>
            </div>
          </div>

          {#each filteredJobs as job (job.id)}
            <article class="job-card">
              <div class="row-between">
                <div class="row-gap">
                  <span
                    class="pill sm-pill"
                    class:running={job.status === "running"}
                    class:succeeded={job.status === "succeeded" ||
                      job.status === "completed"}
                    class:failed={job.status === "failed"}
                  >
                    {jobStatusLabel(job.status)}
                  </span>
                  {#if job.task_id}
                    {@const jobLink = resolveTaskLink(job.task_id)}
                    {#if jobLink}
                      <a
                        class="conversation-link entity-chip entity-chip-conv entity-chip-compact"
                        href={jobLink.href}
                        title={t("markdown.taskIdTooltip", { id: jobLink.id })}
                        data-conversation-id={jobLink.id}
                        onclick={(event) => followConversationLink(event, jobLink.href)}
                      >
                        {jobLink.resolved ? jobLink.title : t("memory.taskRef", { id: jobLink.title })}
                      </a>
                    {:else}
                      <strong class="mono">
                        {t("memory.taskRef", { id: job.task_id.slice(0, 8) })}
                      </strong>
                    {/if}
                  {:else}
                    <strong>{t("memory.consolidation")}</strong>
                  {/if}
                  <span class="muted tabular">{t("memory.attempts", { count: job.attempts })}</span>
                  {#if job.input_tokens !== null}
                    <span class="muted tabular">
                      {t("memory.jobTokens", {
                        input: formatTokens(job.input_tokens),
                        output: formatTokens(job.output_tokens ?? 0),
                      })}
                    </span>
                    {#if job.cached_input_tokens !== null}
                      <span class="muted tabular">
                        {t("memory.jobCacheHit", { count: formatTokens(job.cached_input_tokens) })}
                      </span>
                    {/if}
                  {:else if job.tokens_used && !job.unconfirmed_tokens}
                    <span class="muted tabular">
                      {formatTokens(job.tokens_used)} tokens
                    </span>
                  {/if}
                  {#if job.unconfirmed_tokens}
                    <span class="muted tabular">
                      {t("memory.jobUnconfirmed", { count: formatTokens(job.unconfirmed_tokens) })}
                    </span>
                  {/if}
                </div>
                {#if job.status === "failed"}
                  <button
                    type="button"
                    class="sm primary"
                    disabled={busy}
                    onclick={() =>
                      run(
                        { type: "retry_memory_job", job_id: job.id },
                        false,
                        t("memory.notice.requeued"),
                      )}
                  >
                    <RotateCcw size={12} />
                    {t("common.retry")}
                  </button>
                {/if}
              </div>
              {#if job.metrics}
                {@const m = job.metrics}
                <div class="job-metrics muted tabular">
                  {#if m.last_model}
                    <span class="mono">{m.last_model}{m.last_effort ? ` · ${m.last_effort}` : ""}</span>
                  {/if}
                  {#if m.requests > 1 || m.reused_sessions > 0}
                    <span>{t("memory.jobReused", { reused: m.reused_sessions, total: m.requests })}</span>
                  {/if}
                  {#if m.timeouts > 0}
                    <span class="metric-warn">{t("memory.jobTimeouts", { count: m.timeouts })}</span>
                  {/if}
                  {#if m.tool_rounds > 0}
                    <span>{t("memory.jobToolRounds", { count: m.tool_rounds })}</span>
                  {/if}
                  {#if m.last_duration_ms !== null && m.last_duration_ms !== undefined}
                    <span>
                      {t("memory.jobTiming", {
                        progress: formatPhaseMs(m.last_first_progress_ms),
                        text: formatPhaseMs(m.last_first_text_ms),
                        total: formatPhaseMs(m.last_finished_ms ?? m.last_duration_ms),
                      })}
                    </span>
                  {/if}
                </div>
              {/if}
              {#if job.message}
                <p class="job-message">{tDynamic(job.message)}</p>
              {/if}
            </article>
          {:else}
            <div class="tab-empty">
              {jobsStatusFilter !== "all"
                ? t("memory.noMatchingJobs")
                : t("memory.noJobs")}
            </div>
          {/each}
        </div>
      </div>
    {/if}
  </div>
{/if}

<style>
  .memory-disconnected {
    flex: 1;
    display: grid;
    place-items: center;
    padding: 32px;
  }

  .empty-card {
    max-width: 440px;
    text-align: center;
    padding: 32px 28px;
    border-radius: var(--radius-xl);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-md);
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 12px;
  }

  .empty-card p {
    text-wrap: balance;
    line-height: 1.6;
  }

  .empty-icon {
    width: 48px;
    height: 48px;
    border-radius: 14px;
    display: grid;
    place-items: center;
    background: var(--bg-surface-2);
    color: var(--text-muted);
  }

  .memory-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }

  .mem-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    min-height: 54px;
    padding: 10px 20px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
    flex-wrap: wrap;
  }

  .mem-header h1 {
    font-size: 16px;
    font-weight: 640;
  }

  .mem-header-left {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }

  .mem-badges {
    display: flex;
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
  }

  .status-pill-btn {
    cursor: pointer;
  }

  .health-dot-btn {
    width: 24px;
    height: 24px;
    padding: 0;
    border-radius: var(--radius-pill);
    border: 1px solid transparent;
    background: transparent;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
  }

  .health-dot-btn:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border-subtle);
  }

  .mem-subbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 20px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    flex-shrink: 0;
    flex-wrap: wrap;
  }

  .tab-num {
    font-size: 11px;
    color: var(--text-muted);
  }

  .fail-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--status-danger);
  }

  .inline-status {
    font-size: 12.5px;
    color: var(--status-success);
    font-weight: 500;
  }

  .inline-status.is-error {
    color: var(--status-danger);
  }

  /* Library 3-pane shell: Scope Rail + Main List/Graph + Optional Editor */
  .library-shell {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 188px minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr);
    overflow: hidden;
  }

  .library-shell.has-draft {
    grid-template-columns: 188px minmax(0, 1fr) clamp(320px, 36%, 480px);
  }

  .scope-rail {
    display: flex;
    flex-direction: column;
    min-height: 0;
    border-right: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    padding: 10px 8px;
    gap: 6px;
    overflow-y: auto;
  }

  .scope-rail-title {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    letter-spacing: 0.04em;
    text-transform: uppercase;
    padding: 2px 8px;
  }

  .scope-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .scope-item {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 7px 9px;
    border-radius: var(--radius-xs);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-secondary);
    font-size: 12.5px;
    text-align: left;
  }

  .scope-item:hover {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .scope-item.active {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .scope-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .scope-count {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .lib-main-pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
    background: var(--bg-canvas);
  }

  .lib-controls {
    padding: 9px 14px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    display: flex;
    flex-direction: column;
    gap: 7px;
    flex-shrink: 0;
  }

  .lib-controls-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-width: 0;
  }

  .lib-subfilters {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 6px 10px;
    padding-top: 6px;
    border-top: 1px solid var(--border-subtle);
    min-width: 0;
  }

  .purpose-filters {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    min-width: 0;
  }

  .subfilter-actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    flex-shrink: 0;
  }

  .locked-toggle {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 3px 8px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border-subtle);
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
    cursor: pointer;
    user-select: none;
    transition: background 0.14s ease, border-color 0.14s ease, color 0.14s ease;
  }

  .locked-toggle:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .locked-toggle.active {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .locked-toggle input[type="checkbox"] {
    width: 13px;
    height: 13px;
    margin: 0;
    accent-color: var(--link-color);
  }

  .filter-reset-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 8px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    font-size: 11.5px;
  }

  .filter-reset-btn:hover {
    color: var(--text-primary);
    background: var(--bg-surface);
  }

  .lib-search {
    position: relative;
  }

  .lib-search input,
  .tab-search input {
    padding-right: 26px !important;
  }

  .search-clear-btn {
    position: absolute;
    right: 4px;
    top: 50%;
    transform: translateY(-50%);
    width: 20px;
    height: 20px;
    padding: 0;
    border: 0;
    border-radius: var(--radius-xs);
    background: transparent;
    color: var(--text-muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  .search-clear-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .chip-count {
    font-size: 10.5px;
    color: var(--text-muted);
    margin-left: 3px;
  }

  .lib-controls-left {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    flex: 1 1 280px;
    min-width: 0;
  }

  .lib-controls-right {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .lib-search {
    flex: 1 1 180px;
    max-width: 260px;
  }

  .compact-select {
    width: auto !important;
    padding: 5px 9px !important;
    font-size: 12px !important;
    border-radius: var(--radius-xs) !important;
  }

  .mobile-scope-select {
    display: none;
  }

  .status-filters {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
  }

  .filter-chip {
    padding: 4px 8px;
    font-size: 11.5px;
    border-radius: var(--radius-xs);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
  }

  .filter-chip:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .filter-chip.active {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .filter-chip.conflict {
    color: var(--status-danger);
  }

  .filter-chip.conflict.active {
    background: var(--status-danger-soft);
    border-color: color-mix(in srgb, var(--status-danger) 32%, transparent);
  }

  .view-toggle {
    padding: 2px;
  }

  .view-toggle button {
    padding: 4px 7px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  /* List View */
  .lib-list-scroll {
    flex: 1;
    overflow-y: auto;
    padding: 14px 16px 28px;
  }

  .mem-card-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .mem-card {
    width: 100%;
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 6px;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
    transition: border-color 0.14s ease, background 0.14s ease;
  }

  .mem-card:hover {
    border-color: var(--border);
    background: var(--bg-surface-2);
  }

  .mem-card.selected {
    border-color: var(--link-color);
    background: var(--link-soft);
  }

  .mem-card-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
  }

  .mem-card-titles {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    min-width: 0;
  }

  .mem-card-title {
    font-size: 13.5px;
    font-weight: 600;
    color: var(--text-primary);
    overflow-wrap: anywhere;
  }

  .mem-card-time {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .mem-card-excerpt {
    font-size: 12.5px;
    line-height: 1.55;
    color: var(--text-secondary);
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    overflow-wrap: anywhere;
  }

  .mem-card-meta {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    font-size: 11px;
    color: var(--text-muted);
  }

  .mem-card-scope {
    font-family: var(--font-mono);
  }

  .meta-stat {
    display: inline-flex;
    align-items: center;
    gap: 3px;
  }

  .load-more {
    display: flex;
    justify-content: center;
    padding-top: 14px;
  }

  .list-empty {
    padding: 48px 20px;
    text-align: center;
    font-size: 13px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }

  .graph-host {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .graph-cap-banner {
    padding: 6px 14px;
    font-size: 11.5px;
    color: var(--text-muted);
    background: var(--bg-surface-2);
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .sm-pill {
    font-size: 10.5px;
    padding: 1px 7px;
  }

  /* Editor Drawer */
  .lib-editor-pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
    border-left: 1px solid var(--border-subtle);
    background: var(--bg-rail);
  }

  .inspector-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 14px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    font-size: 13px;
    flex-shrink: 0;
  }

  .inspector-actions {
    display: inline-flex;
    align-items: center;
    gap: 2px;
  }

  .editor-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 16px 18px 24px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .editor-scroll > * {
    flex-shrink: 0;
  }

  .version-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 9px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-warn-soft);
    color: var(--status-warn);
    font-size: 12px;
  }

  .conflict-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 9px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-danger-soft);
    color: var(--status-danger);
    font-size: 12px;
  }

  .editor-head {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .editor-title-input {
    font-family: var(--font-display);
    font-size: 16px !important;
    font-weight: 620;
    padding: 8px 10px !important;
    background: var(--bg-surface) !important;
  }

  .confidence-val {
    color: var(--text-primary);
    margin-left: auto;
  }

  .confidence-control {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .confidence-control input[type="range"] {
    flex: 1;
    accent-color: var(--link-color);
  }

  .confidence-num {
    width: 72px !important;
    flex-shrink: 0;
    text-align: center;
  }

  .toggle-strip {
    display: flex;
    flex-wrap: wrap;
    gap: 14px;
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
  }

  .mono-field {
    font-family: var(--font-mono);
    font-size: 12px !important;
  }

  .sub-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .sub-heading {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }

  .sub-card {
    padding: 10px;
    border-radius: var(--radius-xs);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .code-well {
    padding: 8px 10px;
    border-radius: var(--radius-xs);
    background: var(--bg-code);
    border: 1px solid var(--border-subtle);
    max-height: 220px;
    overflow: auto;
  }

  .rev-content {
    font-size: 12.5px;
    line-height: 1.55;
    color: var(--text-secondary);
    white-space: pre-wrap;
  }

  .editor-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 10px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  /* Other Tabs (Changes / Recall / Jobs) */
  .mem-scroll-tab {
    flex: 1;
    overflow-y: auto;
    padding: 18px 22px 36px;
  }

  .mem-container {
    max-width: 960px;
    margin: 0 auto;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .change-card,
  .recall-card,
  .job-card {
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    padding: 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .change-head,
  .recall-head {
    flex-wrap: wrap;
  }

  .change-reason {
    font-size: 12.5px;
    color: var(--text-secondary);
  }

  .diff-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px;
  }

  .diff-pane {
    border-radius: var(--radius-xs);
    border: 1px solid var(--border-subtle);
    background: var(--bg-code);
    overflow: hidden;
  }

  .diff-pane-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 5px 10px;
    font-size: 11px;
    font-weight: 600;
    border-bottom: 1px solid var(--border-subtle);
  }

  .diff-pane.before .diff-pane-head {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .diff-pane.after .diff-pane-head {
    background: var(--status-success-soft);
    color: var(--status-success);
  }

  .diff-pane pre {
    padding: 9px 11px;
    max-height: 220px;
    overflow: auto;
  }

  .recall-items {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .recall-item {
    padding: 11px 13px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 7px;
  }

  .recall-content {
    font-size: 13px;
    line-height: 1.55;
    color: var(--text-secondary);
    white-space: pre-wrap;
  }

  .recall-foot {
    flex-wrap: wrap;
    padding-top: 2px;
  }

  .recall-feedback-actions {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }

  .recall-fb-btn {
    width: 26px;
    height: 26px;
  }

  .recall-fb-btn.is-active {
    background: var(--bg-surface);
    color: var(--text-primary);
    border-color: var(--border);
  }

  .recall-fb-btn.is-danger:hover:not(:disabled),
  .recall-fb-btn.is-danger.is-active {
    color: var(--status-danger);
    background: var(--status-danger-soft);
    border-color: color-mix(in srgb, var(--status-danger) 30%, transparent);
  }

  .recall-note-form {
    display: flex;
    align-items: center;
    gap: 6px;
    padding-top: 6px;
    border-top: 1px solid var(--border-subtle);
  }

  .recall-note-form input {
    flex: 1 1 180px;
    min-width: 0;
    padding: 5px 9px !important;
    font-size: 12.5px !important;
  }

  .excluded-row {
    display: flex;
    align-items: baseline;
    gap: 10px;
    font-size: 12px;
    padding: 3px 0;
  }

  .job-metrics {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 12px;
    font-size: 11.5px;
    margin-top: 6px;
  }

  .job-metrics .metric-warn {
    color: var(--status-warn, #d97706);
  }

  .job-message {
    font-size: 12.5px;
    color: var(--text-secondary);
    line-height: 1.55;
  }

  .mono {
    font-family: var(--font-mono);
  }

  .tab-empty {
    text-align: center;
    padding: 48px 20px;
    color: var(--text-muted);
    font-size: 13px;
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }

  .purpose-badge {
    display: inline-flex;
    align-items: center;
    padding: 1px 6px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    font-size: 10.5px;
    font-weight: 500;
    line-height: 1.4;
  }

  .mem-lock-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .search-hit {
    background: color-mix(in srgb, var(--status-warn) 26%, transparent);
    color: inherit;
    border-radius: 2px;
    padding: 0 1px;
  }

  .list-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
  }

  .inspector-pos {
    font-size: 11.5px;
    color: var(--text-muted);
    margin-right: 4px;
  }

  .icon-btn.is-copied {
    color: var(--status-success);
  }

  .tentative-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 10px;
    padding: 9px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-warn-soft);
    border: 1px solid color-mix(in srgb, var(--status-warn) 28%, transparent);
    color: var(--status-warn);
    font-size: 12px;
  }

  .banner-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .tab-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px;
  }

  .tab-search {
    position: relative;
    flex: 1 1 260px;
    max-width: 420px;
  }

  .memory-jump-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 6px;
    margin-left: -6px;
    border: 1px solid transparent;
    border-radius: var(--radius-xs);
    background: transparent;
    color: var(--text-primary);
    font-size: 13.5px;
    font-weight: 600;
    text-align: left;
  }

  .memory-jump-btn:hover {
    background: var(--bg-surface-2);
    border-color: var(--border-subtle);
    color: var(--link-color);
  }

  .diff-stat {
    font-size: 10.5px;
    font-weight: 600;
  }

  .diff-stat.removed {
    color: var(--status-danger);
  }

  .diff-stat.added {
    color: var(--status-success);
  }

  .diff-lines {
    max-height: 240px;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.5;
    padding: 4px 0;
  }

  .diff-line {
    display: grid;
    grid-template-columns: 32px 14px minmax(0, 1fr);
    gap: 4px;
    padding: 1px 10px 1px 6px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .diff-line.removed {
    background: color-mix(in srgb, var(--status-danger) 14%, transparent);
    color: var(--text-primary);
  }

  .diff-line.removed .diff-sign {
    color: var(--status-danger);
    font-weight: 700;
  }

  .diff-line.added {
    background: color-mix(in srgb, var(--status-success) 14%, transparent);
    color: var(--text-primary);
  }

  .diff-line.added .diff-sign {
    color: var(--status-success);
    font-weight: 700;
  }

  .diff-line.unchanged {
    color: var(--text-secondary);
  }

  .diff-gutter {
    color: var(--text-muted);
    text-align: right;
    user-select: none;
    font-size: 11px;
  }

  .diff-sign {
    text-align: center;
    user-select: none;
  }

  .diff-text {
    min-width: 0;
  }

  .diff-empty-note {
    padding: 9px 11px;
    color: var(--text-muted);
    font-style: italic;
  }

  @media (max-width: 1080px) {
    .library-shell {
      grid-template-columns: minmax(0, 1fr);
    }
    .library-shell.has-draft {
      grid-template-columns: minmax(0, 1fr) clamp(310px, 42%, 440px);
    }
    .scope-rail {
      display: none;
    }
    .mobile-scope-select {
      display: block;
    }
  }

  @media (max-width: 820px) {
    .library-shell.has-draft {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: minmax(0, 42%) minmax(0, 1fr);
    }
    .lib-editor-pane {
      border-left: 0;
      border-top: 1px solid var(--border-subtle);
    }
    .diff-grid {
      grid-template-columns: 1fr;
    }
  }

  @media (max-width: 600px) {
    .mem-header,
    .mem-subbar {
      padding-left: 12px;
      padding-right: 12px;
    }
    .mem-subbar .segmented {
      flex-wrap: wrap;
    }
    .mem-scroll-tab {
      padding: 14px 12px 28px;
    }
  }
</style>
