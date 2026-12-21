<script lang="ts">
  import { tick, untrack } from "svelte";
  import { protectComposition } from "../lib/composition";
  import {
    Archive,
    BrainCircuit,
    CheckSquare,
    Copy,
    Folder,
    Keyboard,
    PanelLeft,
    Plus,
    Search,
    Settings,
    SunMoon,
    X,
  } from "@lucide/svelte";
  import type {
    ConversationSearchHit,
    TaskRow,
    TaskStatus,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { t, tDynamic, taskStatusLabel } from "../lib/i18n";
  import {
    formatRelativeTime,
    isRunningStatus,
    sanitizeTaskGoal,
    taskDisplayTitle,
    workspaceShortName,
  } from "../lib/sidebar-tasks";

  type ScopeFilter = "all" | "active" | "archived";

  interface QuickActionItem {
    kind: "action";
    id: string;
    label: string;
    keywords: string;
    shortcut?: string;
    icon: "new" | "find" | "copy" | "sidebar" | "memory" | "todos" | "settings" | "theme" | "shortcuts";
    run: () => void;
  }

  interface HitItem {
    kind: "hit";
    hit: ConversationSearchHit;
  }

  type PaletteEntry = QuickActionItem | HitItem;

  interface HighlightSegment {
    text: string;
    hit: boolean;
  }

  let {
    open = false,
    session,
    shortcutMod = "⌘",
    canCopyLatestReply = false,
    onClose,
    onSelectHit,
    onNewTask,
    onFindInConversation,
    onCopyLatestReply,
    onToggleSidebar,
    onOpenMemory,
    onOpenTodos,
    onOpenSettings,
    onToggleTheme,
    onOpenShortcuts,
  }: {
    open: boolean;
    session: Session;
    shortcutMod?: string;
    canCopyLatestReply?: boolean;
    onClose: () => void;
    onSelectHit: (taskId: string, messageId: string | null, findQuery: string | null) => void;
    onNewTask: () => void;
    onFindInConversation: () => void;
    onCopyLatestReply?: () => void;
    onToggleSidebar: () => void;
    onOpenMemory: () => void;
    onOpenTodos: () => void;
    onOpenSettings: () => void;
    onToggleTheme: () => void;
    onOpenShortcuts?: () => void;
  } = $props();

  let query = $state("");
  let scope = $state<ScopeFilter>("all");
  let workspaceFilter = $state("");
  let statusFilter = $state<"" | TaskStatus>("");
  let activeIndex = $state(0);
  let loading = $state(false);
  let serverHits = $state<ConversationSearchHit[]>([]);
  let totalMatches = $state<number | null>(null);
  let elapsedMs = $state<number | null>(null);
  let searchError = $state("");

  let dialogEl = $state<HTMLDivElement>();
  let inputEl = $state<HTMLInputElement>();
  let listEl = $state<HTMLDivElement>();
  let previousFocus: HTMLElement | null = null;
  let wasOpen = false;
  let skipRestoreFocusOnClose = false;
  let requestSeq = 0;

  const listboxId = "command-palette-listbox";
  function optionId(index: number): string {
    return `command-palette-option-${index}`;
  }

  const isMac = $derived(shortcutMod === "⌘");

  const workspaceOptions = $derived.by(() => {
    const seen = new Set<string>();
    const list: { path: string; label: string }[] = [];
    for (const task of session.tasks) {
      if (task.autonomous_background) continue;
      const ws = task.workspace?.trim();
      if (!ws || seen.has(ws)) continue;
      seen.add(ws);
      list.push({ path: ws, label: workspaceShortName(ws) });
    }
    list.sort((a, b) => a.label.localeCompare(b.label));
    return list;
  });

  const statusOptions: TaskStatus[] = [
    "running",
    "succeeded",
    "failed",
    "halted",
    "aborted",
  ];

  const allQuickActions = $derived.by<QuickActionItem[]>(() => {
    const items: QuickActionItem[] = [
      {
        kind: "action",
        id: "new-task",
        label: t("palette.action.newTask"),
        keywords: "new task conversation chat 新建 任务 对话",
        shortcut: `${shortcutMod}N`,
        icon: "new",
        run: () => {
          closePalette(false);
          onNewTask();
        },
      },
    ];
    if (session.selected && session.view === "tasks") {
      items.push({
        kind: "action",
        id: "find-in-conversation",
        label: t("palette.action.findInConversation"),
        keywords: "find search in conversation current chat 会话内 查找 搜索",
        shortcut: `${shortcutMod}F`,
        icon: "find",
        run: () => {
          closePalette(false);
          onFindInConversation();
        },
      });
      if (canCopyLatestReply && onCopyLatestReply) {
        items.push({
          kind: "action",
          id: "copy-latest-reply",
          label: t("palette.action.copyLatestReply"),
          keywords: "copy latest reply assistant response answer 复制 最新 回复 助手 答案",
          shortcut: isMac ? "⌘⇧C" : "Ctrl+Shift+C",
          icon: "copy",
          run: () => {
            closePalette(true);
            onCopyLatestReply();
          },
        });
      }
    }
    items.push(
      {
        kind: "action",
        id: "toggle-sidebar",
        label: t("palette.action.toggleSidebar"),
        keywords: "sidebar collapse expand toggle 侧栏 折叠 展开 收起",
        shortcut: `${shortcutMod}B`,
        icon: "sidebar",
        run: () => {
          closePalette(true);
          onToggleSidebar();
        },
      },
      {
        kind: "action",
        id: "open-memory",
        label: t("palette.action.openMemory"),
        keywords: "memory knowledge graph 记忆",
        icon: "memory",
        run: () => {
          closePalette(false);
          onOpenMemory();
        },
      },
      {
        kind: "action",
        id: "open-todos",
        label: t("palette.action.openTodos"),
        keywords: "todos backlog tasks 待办",
        icon: "todos",
        run: () => {
          closePalette(false);
          onOpenTodos();
        },
      },
      {
        kind: "action",
        id: "open-settings",
        label: t("palette.action.openSettings"),
        keywords: "settings preferences models theme 设置 模型 偏好",
        icon: "settings",
        run: () => {
          closePalette(false);
          onOpenSettings();
        },
      },
      {
        kind: "action",
        id: "toggle-theme",
        label: t("palette.action.toggleTheme"),
        keywords: "theme dark light mode 主题 深色 浅色 明暗",
        icon: "theme",
        run: () => {
          closePalette(true);
          onToggleTheme();
        },
      },
    );
    if (onOpenShortcuts) {
      items.push({
        kind: "action",
        id: "open-shortcuts",
        label: t("palette.action.shortcuts"),
        keywords: "keyboard shortcuts hotkeys keybindings help 快捷键 速查 帮助 键位",
        shortcut: `${shortcutMod}/`,
        icon: "shortcuts",
        run: () => {
          closePalette(false);
          onOpenShortcuts();
        },
      });
    }
    return items;
  });

  const hasActiveFilter = $derived(
    scope !== "all" || workspaceFilter !== "" || statusFilter !== "",
  );
  const trimmedQuery = $derived(query.trim());
  const queryTerms = $derived(
    trimmedQuery
      .split(/\s+/)
      .map((term) => term.trim())
      .filter(Boolean),
  );

  const visibleActions = $derived.by(() => {
    if (hasActiveFilter) return [];
    if (!trimmedQuery) return allQuickActions;
    const terms = queryTerms.map((term) => term.toLowerCase());
    return allQuickActions.filter((action) => {
      const hay = `${action.label} ${action.keywords}`.toLowerCase();
      return terms.every((term) => hay.includes(term));
    });
  });

  function taskRowToHit(task: TaskRow): ConversationSearchHit {
    return {
      task_id: task.id,
      title: taskDisplayTitle(task),
      workspace: task.workspace,
      status: task.status,
      archived: Boolean(task.archived_at),
      updated_at: task.updated_at,
      match_kind: "title",
      message_match_count: 0,
    };
  }

  function localFallbackHits(): ConversationSearchHit[] {
    const terms = queryTerms.map((term) => term.toLowerCase());
    const filtered = session.tasks.filter((task) => {
      if (task.autonomous_background) return false;
      if (scope === "active" && task.archived_at) return false;
      if (scope === "archived" && !task.archived_at) return false;
      if (workspaceFilter && task.workspace !== workspaceFilter) return false;
      if (statusFilter) {
        if (statusFilter === "running") {
          if (!isRunningStatus(task.status)) return false;
        } else if (task.status !== statusFilter) {
          return false;
        }
      }
      if (!terms.length) return true;
      const hay = [
        taskDisplayTitle(task),
        sanitizeTaskGoal(task.goal_text),
        task.workspace,
        workspaceShortName(task.workspace),
      ]
        .join("\n")
        .toLowerCase();
      return terms.every((term) => hay.includes(term));
    });
    filtered.sort(
      (a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at),
    );
    return filtered.slice(0, 30).map(taskRowToHit);
  }

  const displayedHits = $derived.by<ConversationSearchHit[]>(() => {
    if (!trimmedQuery && !hasActiveFilter) {
      return localFallbackHits().slice(0, 8);
    }
    if (!session.connected) {
      return localFallbackHits();
    }
    return serverHits;
  });

  const entries = $derived.by<PaletteEntry[]>(() => [
    ...visibleActions,
    ...displayedHits.map((hit): HitItem => ({ kind: "hit", hit })),
  ]);

  const activeOptionId = $derived(
    entries.length > 0 && activeIndex >= 0 && activeIndex < entries.length
      ? optionId(activeIndex)
      : undefined,
  );

  $effect(() => {
    if (open) {
      if (!wasOpen) {
        wasOpen = true;
        skipRestoreFocusOnClose = false;
        previousFocus =
          document.activeElement instanceof HTMLElement
            ? document.activeElement
            : null;
        activeIndex = 0;
        searchError = "";
        void tick().then(() => {
          inputEl?.focus();
          inputEl?.select();
        });
      }
    } else {
      requestSeq++;
      loading = false;
      if (wasOpen) {
        wasOpen = false;
        const target = !skipRestoreFocusOnClose ? previousFocus : null;
        previousFocus = null;
        skipRestoreFocusOnClose = false;
        if (target?.isConnected) {
          void tick().then(() => {
            if (!open && target.isConnected && !document.querySelector("dialog[open]")) {
              target.focus();
            }
          });
        }
      }
    }
  });

  $effect(() => {
    if (!open) return;
    const q = trimmedQuery;
    const currentScope = scope;
    const currentWorkspace = workspaceFilter;
    const currentStatus = statusFilter;
    const connected = session.connected;

    if (!q && currentScope === "all" && !currentWorkspace && !currentStatus) {
      requestSeq++;
      loading = false;
      serverHits = [];
      totalMatches = null;
      elapsedMs = null;
      searchError = "";
      return;
    }

    if (!connected) {
      requestSeq++;
      loading = false;
      const local = localFallbackHits();
      serverHits = local;
      totalMatches = local.length;
      elapsedMs = null;
      searchError = "";
      return;
    }

    const seq = ++requestSeq;
    const archivedParam =
      currentScope === "all" ? null : currentScope === "archived";
    const delay = q ? 85 : 0;
    loading = true;
    searchError = "";

    const timer = window.setTimeout(() => {
      void untrack(() =>
        session.searchConversations({
          query: q,
          workspace: currentWorkspace || null,
          status: currentStatus || null,
          archived: archivedParam,
          limit: 30,
        }),
      )
        .then((res) => {
          if (seq !== requestSeq) return;
          serverHits = res.hits;
          totalMatches = res.total_matches;
          elapsedMs = res.elapsed_ms;
          loading = false;
          activeIndex = 0;
        })
        .catch((err) => {
          if (seq !== requestSeq) return;
          loading = false;
          searchError = err instanceof Error ? err.message : String(err);
          serverHits = localFallbackHits();
          totalMatches = serverHits.length;
          elapsedMs = null;
        });
    }, delay);

    return () => window.clearTimeout(timer);
  });

  $effect(() => {
    if (entries.length === 0) {
      activeIndex = 0;
    } else if (activeIndex >= entries.length) {
      activeIndex = entries.length - 1;
    }
  });

  function closePalette(restoreFocus = true): void {
    skipRestoreFocusOnClose = !restoreFocus;
    if (!restoreFocus) {
      previousFocus = null;
    }
    onClose();
  }

  export function close(restoreFocus = true): void {
    closePalette(restoreFocus);
  }

  function openHit(hit: ConversationSearchHit, openInSessionFind: boolean): void {
    const findQuery = openInSessionFind && trimmedQuery ? trimmedQuery : null;
    const messageId = hit.message_id ?? null;
    closePalette(false);
    onSelectHit(hit.task_id, messageId, findQuery);
  }

  function activateEntry(entry: PaletteEntry, shiftKey = false): void {
    if (entry.kind === "action") {
      entry.run();
    } else {
      openHit(entry.hit, shiftKey);
    }
  }

  function scrollActiveIntoView(index: number): void {
    void tick().then(() => {
      const el = listEl?.querySelector<HTMLElement>(`[data-palette-index="${index}"]`);
      el?.scrollIntoView({ block: "nearest" });
    });
  }

  function getFocusableElements(): HTMLElement[] {
    if (!dialogEl) return [];
    const selector =
      'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
    return Array.from(dialogEl.querySelectorAll<HTMLElement>(selector)).filter((el) => {
      if (el.tabIndex < 0) return false;
      const style = window.getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden") return false;
      return el.getClientRects().length > 0;
    });
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (event.isComposing) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closePalette(true);
      return;
    }
    if (event.key === "Tab") {
      const focusables = getFocusableElements();
      if (focusables.length === 0) {
        event.preventDefault();
        dialogEl?.focus();
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const active =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      if (event.shiftKey) {
        if (!active || active === first || !dialogEl?.contains(active)) {
          event.preventDefault();
          last.focus();
        }
      } else if (!active || active === last || !dialogEl?.contains(active)) {
        event.preventDefault();
        first.focus();
      }
      return;
    }

    const target = event.target instanceof HTMLElement ? event.target : null;
    const isNativeControl =
      target instanceof HTMLSelectElement ||
      target instanceof HTMLButtonElement ||
      Boolean(target?.closest("button, select, a[href], textarea"));
    if (isNativeControl) {
      return;
    }

    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (entries.length === 0) return;
      activeIndex = (activeIndex + 1) % entries.length;
      scrollActiveIntoView(activeIndex);
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      if (entries.length === 0) return;
      activeIndex = (activeIndex - 1 + entries.length) % entries.length;
      scrollActiveIntoView(activeIndex);
      return;
    }
    if (event.key === "Enter") {
      const selected = entries[activeIndex];
      if (!selected) return;
      event.preventDefault();
      activateEntry(selected, event.shiftKey);
    }
  }

  function highlightSegments(text: string): HighlightSegment[] {
    if (!text) return [];
    if (!queryTerms.length) return [{ text, hit: false }];
    const escaped = queryTerms
      .map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
      .sort((a, b) => b.length - a.length);
    const pattern = new RegExp(`(${escaped.join("|")})`, "gi");
    const out: HighlightSegment[] = [];
    let last = 0;
    for (const match of text.matchAll(pattern)) {
      const idx = match.index ?? 0;
      if (idx > last) {
        out.push({ text: text.slice(last, idx), hit: false });
      }
      if (match[0]) {
        out.push({ text: match[0], hit: true });
      }
      last = idx + match[0].length;
    }
    if (last < text.length) {
      out.push({ text: text.slice(last), hit: false });
    }
    return out.length ? out : [{ text, hit: false }];
  }

  function hitDisplayTitle(hit: ConversationSearchHit): string {
    const raw = hit.title?.trim();
    if (raw) return tDynamic(raw);
    const local = session.tasks.find((task) => task.id === hit.task_id);
    return local ? taskDisplayTitle(local) : t("app.imageConversation");
  }

  function clearAll(): void {
    query = "";
    inputEl?.focus();
  }

  function resetFilters(): void {
    scope = "all";
    workspaceFilter = "";
    statusFilter = "";
    inputEl?.focus();
  }
</script>

{#if open}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="palette-backdrop"
    role="presentation"
    onpointerdown={(event) => {
      if (event.target === event.currentTarget) closePalette(true);
    }}
  >
    <div
      bind:this={dialogEl}
      class="palette-dialog"
      role="dialog"
      tabindex="-1"
      aria-modal="true"
      aria-label={t("palette.title")}
      data-command-palette
      onkeydown={handleKeydown}
    >
      <div class="palette-head">
        <span class="palette-search-icon" aria-hidden="true">
          <Search size={15} />
        </span>
        <input
          bind:this={inputEl}
          bind:value={query}
          use:protectComposition
          type="text"
          class="palette-input"
          role="combobox"
          aria-expanded={open}
          aria-controls={listboxId}
          aria-activedescendant={activeOptionId}
          placeholder={t("palette.placeholder")}
          aria-label={t("palette.inputLabel")}
          aria-autocomplete="list"
          autocomplete="off"
          spellcheck="false"
        />
        {#if query}
          <button
            type="button"
            class="icon-btn palette-clear-btn"
            aria-label={t("palette.clearQuery")}
            title={t("palette.clearQuery")}
            onclick={clearAll}
          >
            <X size={13} />
          </button>
        {/if}
        <button
          type="button"
          class="icon-btn palette-close-btn"
          aria-label={t("palette.close")}
          title={t("palette.close")}
          onclick={() => closePalette(true)}
        >
          <span class="kbd">Esc</span>
        </button>
      </div>

      <div class="palette-filters">
        <div
          class="palette-scope-seg"
          role="group"
          aria-label={t("palette.scopeLabel")}
        >
          <button
            type="button"
            class:active={scope === "all"}
            aria-pressed={scope === "all"}
            onclick={() => (scope = "all")}
          >
            {t("palette.scopeAll")}
          </button>
          <button
            type="button"
            class:active={scope === "active"}
            aria-pressed={scope === "active"}
            onclick={() => (scope = "active")}
          >
            {t("palette.scopeActive")}
          </button>
          <button
            type="button"
            class:active={scope === "archived"}
            aria-pressed={scope === "archived"}
            onclick={() => (scope = "archived")}
          >
            {t("palette.scopeArchived")}
          </button>
        </div>

        <select
          class="palette-select"
          aria-label={t("palette.workspaceLabel")}
          bind:value={workspaceFilter}
        >
          <option value="">{t("palette.allWorkspaces")}</option>
          {#each workspaceOptions as ws (ws.path)}
            <option value={ws.path} title={ws.path}>{ws.label}</option>
          {/each}
        </select>

        <select
          class="palette-select"
          aria-label={t("palette.statusLabel")}
          bind:value={statusFilter}
        >
          <option value="">{t("palette.allStatuses")}</option>
          {#each statusOptions as st (st)}
            <option value={st}>{taskStatusLabel(st)}</option>
          {/each}
        </select>

        {#if hasActiveFilter}
          <button
            type="button"
            class="palette-reset-filters-btn"
            data-palette-reset-filters
            onclick={resetFilters}
          >
            {t("palette.resetFilters")}
          </button>
        {/if}

        <span class="palette-meta tabular" aria-live="polite">
          {#if loading}
            {t("palette.searching")}
          {:else if !session.connected && (trimmedQuery || hasActiveFilter)}
            {t("palette.offlineHint")}
          {:else if totalMatches !== null && (trimmedQuery || hasActiveFilter)}
            {#if elapsedMs !== null}
              {t("palette.stats", { count: totalMatches, ms: elapsedMs })}
            {:else}
              {t("palette.statsCountOnly", { count: totalMatches })}
            {/if}
          {/if}
        </span>
      </div>

      <div
        id={listboxId}
        class="palette-list"
        bind:this={listEl}
        role="listbox"
        aria-label={t("palette.title")}
      >
        {#if searchError}
          <div class="palette-notice" role="status">{tDynamic(searchError)}</div>
        {/if}

        {#if visibleActions.length > 0}
          <div class="palette-section-label">{t("palette.sectionActions")}</div>
          {#each visibleActions as action, idx (action.id)}
            <button
              type="button"
              id={optionId(idx)}
              role="option"
              aria-selected={activeIndex === idx}
              class="palette-row palette-action-row"
              class:active={activeIndex === idx}
              data-palette-index={idx}
              onmouseenter={() => (activeIndex = idx)}
              onfocus={() => (activeIndex = idx)}
              onclick={() => activateEntry(action)}
            >
              <span class="palette-action-left">
                <span class="palette-row-icon" aria-hidden="true">
                  {#if action.icon === "new"}
                    <Plus size={14} />
                  {:else if action.icon === "find"}
                    <Search size={14} />
                  {:else if action.icon === "copy"}
                    <Copy size={14} />
                  {:else if action.icon === "sidebar"}
                    <PanelLeft size={14} />
                  {:else if action.icon === "memory"}
                    <BrainCircuit size={14} />
                  {:else if action.icon === "todos"}
                    <CheckSquare size={14} />
                  {:else if action.icon === "settings"}
                    <Settings size={14} />
                  {:else if action.icon === "shortcuts"}
                    <Keyboard size={14} />
                  {:else}
                    <SunMoon size={14} />
                  {/if}
                </span>
                <span class="palette-action-label">
                  {#each highlightSegments(action.label) as seg, sIdx (sIdx)}
                    {#if seg.hit}<mark class="palette-mark">{seg.text}</mark>{:else}{seg.text}{/if}
                  {/each}
                </span>
              </span>
              {#if action.shortcut}
                <span class="kbd">{action.shortcut}</span>
              {/if}
            </button>
          {/each}
        {/if}

        {#if displayedHits.length > 0}
          <div class="palette-section-label">
            {trimmedQuery || hasActiveFilter
              ? t("palette.sectionResults")
              : t("palette.sectionRecent")}
          </div>
          {#each displayedHits as hit, hIdx (hit.task_id)}
            {@const flatIndex = visibleActions.length + hIdx}
            {@const titleText = hitDisplayTitle(hit)}
            <div
              class="palette-hit-item"
              class:active={activeIndex === flatIndex}
              data-palette-index={flatIndex}
              data-palette-hit={hit.task_id}
              onmouseenter={() => (activeIndex = flatIndex)}
            >
              <div
                id={optionId(flatIndex)}
                role="option"
                tabindex="-1"
                aria-selected={activeIndex === flatIndex}
                class="palette-row palette-hit-row"
                onclick={() => openHit(hit, false)}
                onkeydown={(event) => {
                  if (event.key === "Enter") {
                    event.preventDefault();
                    openHit(hit, event.shiftKey);
                  }
                }}
              >
                <div class="palette-hit-top">
                  <div class="palette-hit-title-wrap">
                    <span
                      class="status-dot"
                      class:running={isRunningStatus(hit.status)}
                      class:succeeded={hit.status === "succeeded"}
                      class:failed={hit.status === "failed"}
                      class:halted={hit.status === "halted"}
                      aria-hidden="true"
                    ></span>
                    <span class="palette-hit-title">
                      {#each highlightSegments(titleText) as seg, sIdx (sIdx)}
                        {#if seg.hit}<mark class="palette-mark">{seg.text}</mark>{:else}{seg.text}{/if}
                      {/each}
                    </span>
                    {#if hit.archived}
                      <span
                        class="palette-archived-icon"
                        title={t("app.nav.archive")}
                        aria-label={t("app.nav.archive")}
                      >
                        <Archive size={12} />
                      </span>
                    {/if}
                  </div>

                  <div class="palette-hit-right">
                    {#if hit.message_match_count > 1}
                      <span class="palette-hit-count tabular">
                        {t("palette.matchCount", { count: hit.message_match_count })}
                      </span>
                    {/if}
                    <span class="palette-hit-ws" title={hit.workspace}>
                      <Folder size={11} />
                      <span>{workspaceShortName(hit.workspace)}</span>
                    </span>
                    <span class="palette-hit-time tabular">
                      {formatRelativeTime(hit.updated_at)}
                    </span>
                  </div>
                </div>

                {#if hit.excerpt}
                  <div class="palette-hit-excerpt">
                    {#each highlightSegments(hit.excerpt) as seg, sIdx (sIdx)}
                      {#if seg.hit}<mark class="palette-mark">{seg.text}</mark>{:else}{seg.text}{/if}
                    {/each}
                  </div>
                {/if}
              </div>

              {#if trimmedQuery}
                <button
                  type="button"
                  class="icon-btn palette-find-in-chat-btn"
                  aria-label={t("palette.openAndFind")}
                  title={t("palette.openAndFind")}
                  onclick={(event) => {
                    event.stopPropagation();
                    openHit(hit, true);
                  }}
                >
                  <Search size={12} />
                </button>
              {/if}
            </div>
          {/each}
        {:else if !loading && visibleActions.length === 0}
          <div class="palette-empty">
            <span>{t("palette.empty")}</span>
            {#if hasActiveFilter}
              <button
                type="button"
                class="palette-empty-reset-btn"
                data-palette-empty-reset
                onclick={resetFilters}
              >
                {t("palette.resetFilters")}
              </button>
            {/if}
          </div>
        {/if}
      </div>

      <footer class="palette-footer">
        <span>{t("palette.hintNavigate")}</span>
        <span>{t("palette.hintOpen")}</span>
        {#if trimmedQuery}
          <span>{t("palette.hintFindInChat")}</span>
        {/if}
        <span>{t("palette.hintClose")}</span>
        <span class="palette-footer-spacer"></span>
        <span class="kbd">{isMac ? "⌘K" : "Ctrl+K"}</span>
      </footer>
    </div>
  </div>
{/if}

<style>
  .palette-backdrop {
    position: fixed;
    inset: 0;
    z-index: 90;
    background: rgba(8, 10, 15, 0.48);
    backdrop-filter: blur(4px);
    -webkit-backdrop-filter: blur(4px);
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding: min(11vh, 88px) 16px 24px;
  }

  .palette-dialog {
    width: min(640px, 100%);
    max-height: min(74vh, 620px);
    display: flex;
    flex-direction: column;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: 14px;
    box-shadow: var(--shadow-lg);
    overflow: hidden;
  }

  .palette-head {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 12px 10px 14px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .palette-search-icon {
    color: var(--text-muted);
    display: inline-flex;
    flex-shrink: 0;
  }

  .palette-input {
    flex: 1;
    min-width: 0;
    border: 0 !important;
    outline: 0 !important;
    box-shadow: none !important;
    background: transparent !important;
    color: var(--text-primary);
    font-size: 14px;
    padding: 4px 0 !important;
  }

  .palette-clear-btn,
  .palette-close-btn {
    padding: 3px 5px;
    flex-shrink: 0;
  }

  .palette-filters {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    padding: 7px 12px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-rail);
  }

  .palette-scope-seg {
    display: inline-flex;
    gap: 2px;
    padding: 2px;
    border-radius: 7px;
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .palette-scope-seg button {
    border: 0;
    background: transparent;
    color: var(--text-secondary);
    font-size: 11.5px;
    font-weight: 500;
    padding: 3px 8px;
    border-radius: 5px;
  }

  .palette-scope-seg button.active {
    background: var(--bg-surface);
    color: var(--text-primary);
    box-shadow: var(--shadow-sm);
  }

  .palette-select {
    font-size: 11.5px;
    padding: 3px 8px;
    border-radius: 7px;
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    max-width: 150px;
    height: 26px;
  }

  .palette-reset-filters-btn {
    font-size: 11.5px;
    padding: 3px 8px;
    height: 26px;
    border-radius: 7px;
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    cursor: pointer;
    white-space: nowrap;
  }

  .palette-reset-filters-btn:hover,
  .palette-reset-filters-btn:focus-visible {
    color: var(--text-primary);
    border-color: var(--border);
    background: var(--bg-surface-2);
  }

  .palette-meta {
    margin-left: auto;
    font-size: 11px;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .palette-list {
    flex: 1;
    min-height: 120px;
    overflow-y: auto;
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .palette-section-label {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    padding: 6px 8px 3px;
    letter-spacing: 0.01em;
    user-select: none;
  }

  .palette-row {
    width: 100%;
    text-align: left;
    border: 1px solid transparent;
    background: transparent;
    border-radius: 9px;
    padding: 8px 10px;
    cursor: pointer;
    color: var(--text-primary);
    transition: background 0.1s ease, border-color 0.1s ease;
  }

  .palette-row.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
  }

  .palette-action-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .palette-action-left {
    display: inline-flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
  }

  .palette-row-icon {
    color: var(--text-secondary);
    display: inline-flex;
    flex-shrink: 0;
  }

  .palette-action-label {
    font-size: 13px;
    font-weight: 500;
  }

  .palette-hit-item {
    display: flex;
    align-items: flex-start;
    gap: 2px;
    border: 1px solid transparent;
    border-radius: 9px;
    transition: background 0.1s ease, border-color 0.1s ease;
  }

  .palette-hit-item.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
  }

  .palette-hit-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
  }

  .palette-hit-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    min-width: 0;
  }

  .palette-hit-title-wrap {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    flex: 1;
  }

  .palette-hit-title {
    font-size: 13px;
    font-weight: 550;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .palette-archived-icon {
    color: var(--text-muted);
    display: inline-flex;
    flex-shrink: 0;
  }

  .palette-hit-right {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
    font-size: 11px;
    color: var(--text-muted);
  }

  .palette-hit-count {
    font-size: 10.5px;
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
  }

  .palette-find-in-chat-btn {
    margin: 7px 6px 0 0;
    padding: 2px 4px;
    flex-shrink: 0;
    opacity: 0;
    transition: opacity 0.12s ease;
  }

  .palette-hit-item:hover .palette-find-in-chat-btn,
  .palette-hit-item.active .palette-find-in-chat-btn,
  .palette-find-in-chat-btn:focus-visible {
    opacity: 1;
  }

  @media (hover: none) {
    .palette-find-in-chat-btn {
      opacity: 1;
    }
  }

  .palette-hit-ws {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 116px;
    overflow: hidden;
  }

  .palette-hit-ws span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .palette-hit-time {
    white-space: nowrap;
  }

  .palette-hit-excerpt {
    font-size: 12px;
    color: var(--text-secondary);
    line-height: 1.45;
    padding-left: 15px;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .palette-mark {
    background: color-mix(in srgb, var(--warn, #f59e0b) 28%, transparent);
    color: inherit;
    border-radius: 3px;
    padding: 0 1px;
  }

  .palette-empty,
  .palette-notice {
    padding: 24px 16px;
    text-align: center;
    font-size: 12.5px;
    color: var(--text-muted);
  }

  .palette-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
  }

  .palette-empty-reset-btn {
    font-size: 12px;
    padding: 4px 10px;
    border-radius: 7px;
    border: 1px solid var(--border);
    background: var(--bg-surface-2);
    color: var(--text-primary);
    cursor: pointer;
  }

  .palette-empty-reset-btn:hover,
  .palette-empty-reset-btn:focus-visible {
    border-color: var(--accent-border);
    background: var(--accent-soft);
  }

  .palette-footer {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 7px 12px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    font-size: 11px;
    color: var(--text-muted);
    user-select: none;
  }

  .palette-footer-spacer {
    flex: 1;
  }

  @media (max-width: 600px) {
    .palette-backdrop {
      padding: 12px 10px;
    }
    .palette-hit-ws {
      display: none;
    }
    .palette-footer {
      gap: 8px;
      font-size: 10.5px;
    }
  }
</style>
