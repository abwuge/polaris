<script lang="ts">
  import { getContext, tick, untrack } from "svelte";
  import { SvelteMap } from "svelte/reactivity";
  import type { ToolGroupState } from "../lib/session.svelte";
  import type { AutoCollapsePauseReason, RecentRunTracker } from "../lib/recent-runs.svelte";
  import {
    ArrowRight,
    Check,
    ChevronDown,
    ChevronsDownUp,
    ChevronsUpDown,
    FilePenLine,
    FileText,
    FolderSearch,
    GitBranch,
    Image,
    Layers,
    Link2,
    MessageSquare,
    Plug,
    Search,
    Terminal,
    X,
  } from "@lucide/svelte";
  import type { ChatMessage, ChatQuoteSource, ToolStepKind } from "../lib/protocol/generated";
  import { protectComposition } from "../lib/composition";
  import { formatShortTime } from "../lib/format";
  import {
    conversationReferenceContext,
    conversationTitleContext,
    followConversationLink,
    formatDocumentEntitiesPlainText,
    parseConversationTarget,
    resolveConversationLink,
    type ConversationReferenceResolver,
    type ConversationTitleResolver,
  } from "../lib/conversation-link";
  import { t } from "../lib/i18n";
  import { uiPreferences } from "../lib/ui-preferences.svelte";
  import {
    countToolCategories,
    formatCommandTimeoutSummary,
    runExitLabel,
    groupToolChapters,
    hasNamedPhases,
    matchesToolCategory,
    matchesToolQuery,
    shouldShowToolFilterBar,
    toStepView,
    type PhaseChapter,
    type ToolStepFilterCategory,
    type ToolStepView,
  } from "../lib/tool-steps";
  import EntityText from "./EntityText.svelte";
  import ToolStepDetail from "./ToolStepDetail.svelte";

  let {
    expansion,
    messages,
    liveSummary = null,
    recentRuns,
    oncontextmenu,
  }: {
    expansion: ToolGroupState;
    messages: ChatMessage[];
    liveSummary?: string | null;
    recentRuns?: RecentRunTracker;
    oncontextmenu: (
      event: MouseEvent,
      opts: { id: string; text: string; source: ChatQuoteSource },
    ) => void;
  } = $props();

  const views = $derived(messages.map(toStepView));
  const chapters = $derived(groupToolChapters(views));
  const phaseMode = $derived(hasNamedPhases(chapters));
  const isRunning = $derived(Boolean(liveSummary));
  const latest = $derived(views.at(-1)!);
  const hasUnhealedError = $derived(chapters.some((chapter) => chapter.unhealed));
  const hasUnhealedTimeout = $derived(chapters.some((chapter) => chapter.unhealedTimedOut));
  const retryCount = $derived(views.filter((view) => view.failed).length);
  const breadcrumbSignature = $derived(
    chapters
      .map((chapter) => `${chapter.key}:${chapter.label ?? ""}:${chapter.steps.length}`)
      .join("|"),
  );

  let breadcrumbsEl = $state<HTMLDivElement>();
  let breadcrumbsCanScrollLeft = $state(false);
  let breadcrumbsCanScrollRight = $state(false);
  let breadcrumbsDragging = $state(false);
  let breadcrumbsPinnedRight = true;
  let suppressSummaryClick = false;

  function syncBreadcrumbScrollState(el: HTMLElement): void {
    const maxScroll = Math.max(0, el.scrollWidth - el.clientWidth);
    breadcrumbsCanScrollLeft = el.scrollLeft > 2;
    breadcrumbsCanScrollRight = maxScroll - el.scrollLeft > 2;
  }

  function scrollBreadcrumbsToEnd(el: HTMLElement): void {
    const maxScroll = Math.max(0, el.scrollWidth - el.clientWidth);
    el.scrollLeft = maxScroll;
    breadcrumbsPinnedRight = true;
    syncBreadcrumbScrollState(el);
  }

  function onBreadcrumbsScroll(): void {
    const el = breadcrumbsEl;
    if (!el) return;
    const maxScroll = Math.max(0, el.scrollWidth - el.clientWidth);
    breadcrumbsPinnedRight = maxScroll - el.scrollLeft <= 2;
    syncBreadcrumbScrollState(el);
  }

  function dragScrollBreadcrumbs(node: HTMLElement) {
    let dragPointerId: number | null = null;
    let dragStartX = 0;
    let dragStartScrollLeft = 0;

    const onPointerDown = (event: PointerEvent) => {
      if (event.pointerType !== "mouse" || event.button !== 0) return;
      if (node.scrollWidth <= node.clientWidth + 1) return;
      dragPointerId = event.pointerId;
      dragStartX = event.clientX;
      dragStartScrollLeft = node.scrollLeft;
      suppressSummaryClick = false;
    };

    const onPointerMove = (event: PointerEvent) => {
      if (dragPointerId !== event.pointerId) return;
      const dx = event.clientX - dragStartX;
      if (!breadcrumbsDragging && Math.abs(dx) > 4) {
        breadcrumbsDragging = true;
        suppressSummaryClick = true;
        try {
          node.setPointerCapture(event.pointerId);
        } catch {
          // Pointer capture may not be available in synthetic events.
        }
      }
      if (breadcrumbsDragging) {
        node.scrollLeft = dragStartScrollLeft - dx;
        onBreadcrumbsScroll();
      }
    };

    const finishDrag = (event: PointerEvent) => {
      if (dragPointerId !== event.pointerId) return;
      const wasDragging = breadcrumbsDragging;
      if (wasDragging) {
        try {
          if (node.hasPointerCapture(event.pointerId)) {
            node.releasePointerCapture(event.pointerId);
          }
        } catch {
          // Ignore release errors when pointer capture was not active.
        }
        window.setTimeout(() => {
          suppressSummaryClick = false;
        }, 0);
      }
      dragPointerId = null;
      breadcrumbsDragging = false;
    };

    node.addEventListener("pointerdown", onPointerDown);
    node.addEventListener("pointermove", onPointerMove);
    node.addEventListener("pointerup", finishDrag);
    node.addEventListener("pointercancel", finishDrag);

    return {
      destroy() {
        node.removeEventListener("pointerdown", onPointerDown);
        node.removeEventListener("pointermove", onPointerMove);
        node.removeEventListener("pointerup", finishDrag);
        node.removeEventListener("pointercancel", finishDrag);
        breadcrumbsDragging = false;
      },
    };
  }

  const resolveConversationTitle = getContext<ConversationTitleResolver | undefined>(
    conversationTitleContext,
  );
  const resolveConversationReference = getContext<ConversationReferenceResolver | undefined>(
    conversationReferenceContext,
  );
  const desktop = typeof window !== "undefined" && Boolean(window.__POLARIS_BOOTSTRAP__);

  type ResolvedTargetChip = {
    id: string;
    href: string;
    label: string;
    tooltip: string;
  };

  function resolveTargetConversationChip(step: ToolStepView): ResolvedTargetChip | null {
    const target = step.tool?.target;
    if (!target) return null;
    const parsed = parseConversationTarget(target);
    if (!parsed) return null;
    const link = resolveConversationLink(
      parsed.taskId,
      window.location,
      desktop,
      resolveConversationTitle,
    );
    if (!link) return null;
    const parts = [parsed.prefix, link.title, parsed.suffix].filter(Boolean);
    const label = parts.length > 1 ? `${parts[0]} · ${parts.slice(1).join(" ")}` : link.title;
    return {
      id: link.id,
      href: link.href,
      label,
      tooltip: `${link.title} (${t("markdown.taskIdTooltip", { id: link.id })})`,
    };
  }

  function formatPlainEntityText(value: string): string {
    return formatDocumentEntitiesPlainText(value, window.location, {
      desktop,
      resolveTitle: resolveConversationTitle,
      resolveReference: resolveConversationReference,
    });
  }

  function handleSummaryClick(event: MouseEvent): void {
    if (suppressSummaryClick) {
      suppressSummaryClick = false;
      return;
    }
    if (event.target instanceof Element && event.target.closest("a, button")) {
      return;
    }
    toggleRoot();
  }

  function handleSummaryKeydown(event: KeyboardEvent): void {
    if (event.target !== event.currentTarget) return;
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      toggleRoot();
    }
  }

  let railRevealEl = $state<HTMLDivElement>();
  let highlightedChapterKey = $state<string | null>(null);
  let highlightTimer = 0;

  let filterCategory = $state<ToolStepFilterCategory>("all");
  let filterQuery = $state("");
  const filterChapterOverrides = new SvelteMap<string, boolean>();
  let filterInputEl = $state<HTMLInputElement>();

  const showFilterBar = $derived(shouldShowToolFilterBar(views));
  const categoryCounts = $derived(countToolCategories(views));
  const normalizedQuery = $derived(filterQuery.trim());
  const isFiltering = $derived(
    showFilterBar && (filterCategory !== "all" || normalizedQuery.length > 0),
  );

  type FilterChipDef = {
    id: ToolStepFilterCategory;
    label: string;
    count: number;
    isErr?: boolean;
  };

  const filterChips = $derived.by<FilterChipDef[]>(() => {
    const defs: FilterChipDef[] = [
      { id: "all", label: t("tool.filterAll"), count: categoryCounts.all },
    ];
    if (categoryCounts.errors > 0) {
      defs.push({
        id: "errors",
        label: t("tool.filterErrors"),
        count: categoryCounts.errors,
        isErr: true,
      });
    }
    if (categoryCounts.edits > 0) {
      defs.push({ id: "edits", label: t("tool.filterEdits"), count: categoryCounts.edits });
    }
    if (categoryCounts.commands > 0) {
      defs.push({
        id: "commands",
        label: t("tool.filterCommands"),
        count: categoryCounts.commands,
      });
    }
    if (categoryCounts.reads > 0) {
      defs.push({ id: "reads", label: t("tool.filterReads"), count: categoryCounts.reads });
    }
    return defs;
  });

  type DisplayChapter = {
    chapter: PhaseChapter;
    index: number;
    steps: ToolStepView[];
  };

  const visibleChapters = $derived.by<DisplayChapter[]>(() => {
    if (!phaseMode) return [];
    if (!isFiltering) {
      return chapters.map((chapter, index) => ({
        chapter,
        index,
        steps: chapter.steps,
      }));
    }
    const result: DisplayChapter[] = [];
    chapters.forEach((chapter, index) => {
      const matched = chapter.steps.filter(
        (step) =>
          matchesToolCategory(step, filterCategory) &&
          matchesToolQuery(step, normalizedQuery, chapter.label),
      );
      if (matched.length > 0) {
        result.push({ chapter, index, steps: matched });
      }
    });
    return result;
  });

  const visibleFlatSteps = $derived.by<ToolStepView[]>(() => {
    if (phaseMode) return [];
    if (!isFiltering) return views;
    return views.filter(
      (step) =>
        matchesToolCategory(step, filterCategory) &&
        matchesToolQuery(step, normalizedQuery),
    );
  });

  const visibleStepEntries = $derived.by<Array<{ step: ToolStepView; chapterKey?: string }>>(() => {
    if (phaseMode) {
      return visibleChapters.flatMap(({ chapter, steps }) =>
        steps.map((step) => ({ step, chapterKey: chapter.key })),
      );
    }
    return visibleFlatSteps.map((step) => ({ step }));
  });

  const hasVisibleSteps = $derived(visibleStepEntries.length > 0);

  $effect(() => {
    if (filterCategory !== "all" && categoryCounts[filterCategory] === 0) {
      filterCategory = "all";
    }
  });

  $effect(() => {
    void filterCategory;
    void normalizedQuery;
    void isFiltering;
    untrack(() => {
      filterChapterOverrides.clear();
    });
  });

  $effect(() => {
    return () => {
      window.clearTimeout(highlightTimer);
    };
  });

  function resetFilters(): void {
    filterCategory = "all";
    filterQuery = "";
    filterChapterOverrides.clear();
  }

  function handleFilterKeydown(event: KeyboardEvent): void {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape" && filterQuery.length > 0) {
      event.preventDefault();
      event.stopPropagation();
      filterQuery = "";
    }
  }

  $effect(() => {
    const el = breadcrumbsEl;
    if (!el || !phaseMode) {
      breadcrumbsCanScrollLeft = false;
      breadcrumbsCanScrollRight = false;
      return;
    }
    void breadcrumbSignature;
    scrollBreadcrumbsToEnd(el);
  });

  $effect(() => {
    const el = breadcrumbsEl;
    if (!el || !phaseMode || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (breadcrumbsPinnedRight) {
        scrollBreadcrumbsToEnd(el);
      } else {
        syncBreadcrumbScrollState(el);
      }
    });
    observer.observe(el);
    return () => observer.disconnect();
  });

  function isAutoExpanded(id: string, chapterKey?: string): boolean {
    if (!recentRuns?.has(id)) return false;
    if (expansion.root === false) return false;
    if (chapterKey !== undefined && expansion.chapters.get(chapterKey) === false) return false;
    return true;
  }

  function isStepOpen(id: string, chapterKey?: string): boolean {
    return expansion.steps.has(id) || isAutoExpanded(id, chapterKey);
  }

  function dismissAutoStep(id: string): void {
    recentRuns?.dismiss(id);
  }

  function holdAutoCollapse(
    node: HTMLElement,
    params: { id: string; chapterKey?: string },
  ) {
    let current = params;
    let pointer = false;
    let focus = false;

    const setPause = (reason: AutoCollapsePauseReason, paused: boolean) => {
      const held = reason === "pointer" ? pointer : focus;
      if (paused) {
        if (held || !isAutoExpanded(current.id, current.chapterKey)) return;
        if (reason === "pointer") pointer = true;
        else focus = true;
        recentRuns?.pause(current.id, reason);
      } else if (held) {
        if (reason === "pointer") pointer = false;
        else focus = false;
        recentRuns?.resume(current.id, reason);
      }
    };

    const onEnter = () => setPause("pointer", true);
    const onLeave = () => setPause("pointer", false);
    const onFocusIn = () => setPause("focus", true);
    const onFocusOut = (event: FocusEvent) => {
      if (!(event.relatedTarget instanceof Node) || !node.contains(event.relatedTarget)) {
        setPause("focus", false);
      }
    };

    node.addEventListener("pointerenter", onEnter);
    node.addEventListener("pointerleave", onLeave);
    node.addEventListener("focusin", onFocusIn);
    node.addEventListener("focusout", onFocusOut);

    return {
      update(next: { id: string; chapterKey?: string }) {
        if (next.id !== current.id) {
          setPause("pointer", false);
          setPause("focus", false);
        }
        current = next;
      },
      destroy() {
        node.removeEventListener("pointerenter", onEnter);
        node.removeEventListener("pointerleave", onLeave);
        node.removeEventListener("focusin", onFocusIn);
        node.removeEventListener("focusout", onFocusOut);
        setPause("pointer", false);
        setPause("focus", false);
      },
    };
  }

  const single = $derived(
    views.length === 1 && !phaseMode && !isRunning && expansion.root === undefined ? views[0] : null,
  );
  const rootOpen = $derived(
    expansion.root ?? (!single && (
      isRunning || hasUnhealedError || views.some((step) => isStepOpen(step.message.id))
    )),
  );

  function isChapterOpen(chapter: PhaseChapter, index: number): boolean {
    return expansion.chapters.get(chapter.key) ?? (
      chapter.unhealed ||
      (isRunning && index === chapters.length - 1) ||
      chapter.steps.some((step) => isStepOpen(step.message.id, chapter.key))
    );
  }

  function isEffectiveChapterOpen(chapter: PhaseChapter, index: number): boolean {
    if (isFiltering) {
      return filterChapterOverrides.get(chapter.key) ?? true;
    }
    return isChapterOpen(chapter, index);
  }

  const allVisibleExpanded = $derived.by(() => {
    if (!hasVisibleSteps) return false;
    if (phaseMode) {
      return (
        visibleChapters.every(({ chapter, index }) => isEffectiveChapterOpen(chapter, index)) &&
        visibleStepEntries.every(({ step, chapterKey }) => isStepOpen(step.message.id, chapterKey))
      );
    }
    return visibleStepEntries.every(({ step }) => isStepOpen(step.message.id));
  });

  function toggleExpandAllVisible(): void {
    if (!hasVisibleSteps) return;
    const expand = !allVisibleExpanded;
    if (expand) {
      if (phaseMode) {
        for (const { chapter } of visibleChapters) {
          if (isFiltering) {
            filterChapterOverrides.set(chapter.key, true);
          } else {
            expansion.chapters.set(chapter.key, true);
            expansion.peek.delete(chapter.key);
          }
        }
      }
      for (const { step } of visibleStepEntries) {
        expansion.steps.add(step.message.id);
      }
    } else {
      for (const { step } of visibleStepEntries) {
        dismissAutoStep(step.message.id);
        expansion.steps.delete(step.message.id);
      }
      if (phaseMode) {
        for (const { chapter } of visibleChapters) {
          if (isFiltering) {
            filterChapterOverrides.set(chapter.key, false);
          } else {
            expansion.chapters.set(chapter.key, false);
            expansion.peek.delete(chapter.key);
          }
        }
      }
    }
    expansion.save();
  }

  function handleBreadcrumbClick(chapter: PhaseChapter, event: MouseEvent): void {
    event.stopPropagation();
    if (suppressSummaryClick) {
      suppressSummaryClick = false;
      return;
    }
    void jumpToChapter(chapter);
  }

  async function jumpToChapter(chapter: PhaseChapter): Promise<void> {
    const hiddenByFilter =
      isFiltering && !visibleChapters.some((entry) => entry.chapter.key === chapter.key);
    if (hiddenByFilter) {
      resetFilters();
    }

    if (expansion.root === false && uiPreferences.cascadeCollapse && phaseMode) {
      for (const item of chapters) {
        if (!expansion.chapters.has(item.key)) {
          expansion.chapters.set(item.key, false);
        }
      }
    }

    expansion.root = true;
    if (isFiltering && !hiddenByFilter) {
      filterChapterOverrides.set(chapter.key, true);
    }
    expansion.chapters.set(chapter.key, true);
    expansion.peek.delete(chapter.key);
    expansion.save();

    highlightedChapterKey = null;
    await tick();

    const targetEl = railRevealEl?.querySelector<HTMLElement>(
      `section.chapter-item[data-chapter-key="${CSS.escape(chapter.key)}"]`,
    );
    if (targetEl) {
      const reducedMotion =
        typeof window !== "undefined" &&
        window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      targetEl.scrollIntoView({
        behavior: reducedMotion ? "auto" : "smooth",
        block: "nearest",
      });
    }

    highlightedChapterKey = chapter.key;
    window.clearTimeout(highlightTimer);
    highlightTimer = window.setTimeout(() => {
      if (highlightedChapterKey === chapter.key) {
        highlightedChapterKey = null;
      }
    }, 1400);
  }

  // Respect explicit user collapse: a run that finishes inside an already
  // collapsed root or chapter must not queue a pending auto-expansion.
  $effect(() => {
    if (!recentRuns) return;
    if (expansion.root === false) {
      for (const step of views) {
        if (recentRuns.has(step.message.id)) {
          untrack(() => dismissAutoStep(step.message.id));
        }
      }
      return;
    }
    if (phaseMode) {
      for (const chapter of chapters) {
        if (expansion.chapters.get(chapter.key) === false) {
          for (const step of chapter.steps) {
            if (recentRuns.has(step.message.id)) {
              untrack(() => dismissAutoStep(step.message.id));
            }
          }
        }
      }
    }
  });

  // Keep a live or failed section open once the reader has seen it. An
  // explicit false remains authoritative when more tools or errors arrive.
  $effect(() => {
    if (!rootOpen) return;
    let changed = expansion.root === undefined;
    if (changed) expansion.root = true;
    if (phaseMode && !isFiltering) {
      chapters.forEach((chapter, index) => {
        if (!expansion.chapters.has(chapter.key) && isChapterOpen(chapter, index)) {
          expansion.chapters.set(chapter.key, true);
          changed = true;
        }
      });
    }
    if (changed) untrack(() => expansion.save());
  });

  function toggleRoot(): void {
    const next = !rootOpen;
    if (!next) {
      for (const step of views) dismissAutoStep(step.message.id);
      if (uiPreferences.cascadeCollapse) {
        for (const key of expansion.chapters.keys()) {
          expansion.chapters.set(key, false);
        }
        if (phaseMode) {
          for (const chapter of chapters) {
            expansion.chapters.set(chapter.key, false);
          }
        }
        expansion.peek.clear();
        expansion.steps.clear();
      }
    } else if (next && expansion.root === false && uiPreferences.cascadeCollapse && phaseMode) {
      for (const chapter of chapters) {
        if (!expansion.chapters.has(chapter.key)) {
          expansion.chapters.set(chapter.key, false);
        }
      }
    }
    expansion.root = next;
    expansion.save();
  }

  function toggleChapter(chapter: PhaseChapter, index: number): void {
    if (isFiltering) {
      const next = !isEffectiveChapterOpen(chapter, index);
      filterChapterOverrides.set(chapter.key, next);
      if (!next) {
        for (const step of chapter.steps) dismissAutoStep(step.message.id);
      }
      return;
    }
    const next = !isChapterOpen(chapter, index);
    expansion.chapters.set(chapter.key, next);
    if (next) {
      expansion.peek.delete(chapter.key);
    } else {
      for (const step of chapter.steps) dismissAutoStep(step.message.id);
      if (uiPreferences.cascadeCollapse) {
        expansion.peek.delete(chapter.key);
        for (const step of chapter.steps) {
          expansion.steps.delete(step.message.id);
        }
      }
    }
    expansion.save();
  }

  function togglePeek(chapterKey: string, stepId: string, event: MouseEvent): void {
    event.stopPropagation();
    if (expansion.peek.get(chapterKey) === stepId) expansion.peek.delete(chapterKey);
    else expansion.peek.set(chapterKey, stepId);
    expansion.save();
  }

  function toggleStep(id: string, chapterKey?: string): void {
    if (isAutoExpanded(id, chapterKey)) {
      dismissAutoStep(id);
      if (expansion.steps.delete(id)) expansion.save();
      return;
    }
    if (!expansion.steps.delete(id)) expansion.steps.add(id);
    expansion.save();
  }

  function stepTone(step: ToolStepView): "err" | "ok" | "accent" | "neutral" {
    if (step.failed) return "err";
    if (step.kind === "edit" || step.kind === "replace") return "accent";
    if (step.kind === "run" && step.tool?.required) return "ok";
    return "neutral";
  }

  function chapterTone(chapter: PhaseChapter, isLiveChapter: boolean): "run" | "err" | "ok" {
    if (isLiveChapter) return "run";
    if (chapter.unhealed) return "err";
    return "ok";
  }

  function chapterIconKind(chapter: PhaseChapter): ToolStepKind | "unknown" {
    if (chapter.steps.some((step) => step.kind === "edit" || step.kind === "replace")) {
      return "replace";
    }
    if (chapter.steps.some((step) => step.kind === "run" && step.tool?.required)) {
      return "run";
    }
    if (chapter.steps.some((step) => step.kind === "delegate")) {
      return "delegate";
    }
    return chapter.steps[0]?.kind ?? "unknown";
  }

  function openMenu(event: MouseEvent, step: ToolStepView): void {
    oncontextmenu(event, {
      id: step.message.id,
      text: step.message.content,
      source: { type: "message", message_id: step.message.id },
    });
  }
</script>

{#snippet toolIcon(kind: ToolStepKind | "unknown", size: number)}
  {#if kind === "inspect"}
    <FolderSearch {size} />
  {:else if kind === "read"}
    <FileText {size} />
  {:else if kind === "edit" || kind === "replace"}
    <FilePenLine {size} />
  {:else if kind === "run"}
    <Terminal {size} />
  {:else if kind === "delegate"}
    <GitBranch {size} />
  {:else if kind === "generate_image"}
    <Image {size} />
  {:else if kind === "plugin_tool"}
    <Plug {size} />
  {:else if kind === "list_models"}
    <Layers {size} />
  {:else if kind === "critique"}
    <Search {size} />
  {:else if kind === "recall"}
    <Search {size} />
  {:else if kind === "conversation"}
    <MessageSquare {size} />
  {:else}
    <Terminal {size} />
  {/if}
{/snippet}

{#snippet railStepRow(step: ToolStepView, subRail: boolean, chapterKey?: string)}
  {@const autoExpanded = isAutoExpanded(step.message.id, chapterKey)}
  {@const expanded = expansion.steps.has(step.message.id) || autoExpanded}
  {@const tone = stepTone(step)}
  {@const targetConv = resolveTargetConversationChip(step)}
  <article
    class="msg is-tool rail-step"
    class:is-sub={subRail}
    id={`chat-message-${step.message.id}`}
    tabindex="-1"
    oncontextmenu={(event) => openMenu(event, step)}
  >
    <span class="rail-node" class:is-sub={subRail} data-tone={tone}>
      {@render toolIcon(step.kind, subRail ? 11 : 12)}
    </span>

    <div
      class="rail-step-shell"
      class:is-open={expanded}
      use:holdAutoCollapse={{ id: step.message.id, chapterKey }}
    >
      <div
        role="button"
        tabindex="0"
        class="rail-step-head"
        aria-expanded={expanded}
        onclick={(event) => {
          if (event.target instanceof Element && event.target.closest("a, button")) return;
          toggleStep(step.message.id, chapterKey);
        }}
        onkeydown={(event) => {
          if (event.target !== event.currentTarget) return;
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            toggleStep(step.message.id, chapterKey);
          }
        }}
      >
        <span class="rail-step-left">
          <span class="rail-step-intent" data-quote-content>
            <EntityText text={step.intent} stopPropagation compact />
          </span>
          {#if targetConv}
            <a
              class="step-chip step-chip-link conversation-link"
              href={targetConv.href}
              title={targetConv.tooltip}
              data-conversation-id={targetConv.id}
              onclick={(event) => {
                event.stopPropagation();
                followConversationLink(event, targetConv.href);
              }}
            >
              <Link2 size={11} aria-hidden="true" />
              <span class="step-chip-link-text">{targetConv.label}</span>
            </a>
          {:else if step.chip}
            <span class="step-chip" title={step.chipTitle ? formatPlainEntityText(step.chipTitle) : step.chip}>
              <EntityText text={step.chip} interactive={false} compact />
            </span>
          {/if}
        </span>
        <span class="rail-step-right">
          {#if step.tool?.kind === "run" && step.tool.exit_code !== undefined}
            <span
              class="step-badge tabular"
              data-tone={step.failed ? "err" : "ok"}
              title={step.tool.timeout && formatCommandTimeoutSummary(step.tool.timeout)}
            >
              {runExitLabel(step.tool)}
            </span>
          {:else if step.diffStats}
            <span class="step-diff-badge tabular">
              {#if step.diffStats.added > 0}
                <span class="step-diff-add">+{step.diffStats.added}</span>
              {/if}
              {#if step.diffStats.removed > 0}
                <span class="step-diff-del">-{step.diffStats.removed}</span>
              {/if}
            </span>
          {:else if step.tool?.lines_changed !== undefined}
            <span class="step-badge tabular" data-tone="accent">
              {t("tool.linesCount", { count: step.tool.lines_changed })}
            </span>
          {:else if step.failed}
            <span class="step-badge" data-tone="err">{t("tool.failed")}</span>
          {/if}
          {#if step.durationLabel}
            <span class="step-duration tabular">{step.durationLabel}</span>
          {:else}
            <time class="step-duration tabular" datetime={step.message.timestamp}>
              {formatShortTime(step.message.timestamp)}
            </time>
          {/if}
          <span class="rail-chevron" class:is-open={expanded}><ChevronDown size={13} /></span>
        </span>
      </div>

      {#if expanded}
        <div class="rail-step-body">
          <ToolStepDetail {step} stickToBottom={autoExpanded} />
        </div>
      {/if}
    </div>
  </article>
{/snippet}

{#snippet liveStepRow(summary: string, subRail: boolean)}
  <div class="rail-step live-step" class:is-sub={subRail}>
    <span class="rail-node live-node" class:is-sub={subRail} aria-hidden="true">
      <span class="pulse-ring"></span>
      <span class="pulse-dot"></span>
    </span>
    <div class="live-row-content">
      <span class="shimmer-text"><EntityText text={summary} stopPropagation compact /></span>
    </div>
  </div>
{/snippet}

<div class="tool-group-row" id={`chat-tool-group-${messages[0].id}`} tabindex="-1">
  {#if single}
    <div class="single-rail">
      {@render railStepRow(single, false)}
    </div>
  {:else}
    <div class="phase-rail-root">
      <!-- Compact Fluid Header -->
      <div
        role="button"
        tabindex="0"
        class="rail-summary-bar"
        aria-expanded={rootOpen}
        onclick={handleSummaryClick}
        onkeydown={handleSummaryKeydown}
      >
        <span class="rail-summary-left">
          {#if isRunning}
            <span class="summary-status-dot is-live" aria-hidden="true">
              <span class="pulse-ring"></span>
              <span class="pulse-dot"></span>
            </span>
          {:else if hasUnhealedError}
            <span class="summary-status-dot is-err" aria-hidden="true"></span>
          {:else}
            <span class="summary-status-check" aria-hidden="true"><Check size={11} /></span>
          {/if}

          <span class="summary-count tabular" class:shimmer-text={isRunning}>
            {t("tool.stepCount", { count: views.length })}
          </span>

          {#if phaseMode}
            <div
              class="summary-breadcrumbs"
              class:fade-left={breadcrumbsCanScrollLeft}
              class:fade-right={breadcrumbsCanScrollRight}
              class:is-dragging={breadcrumbsDragging}
              bind:this={breadcrumbsEl}
              use:dragScrollBreadcrumbs
              onscroll={onBreadcrumbsScroll}
            >
              {#each chapters as chapter, idx (chapter.key)}
                {@const chapterTitle = chapter.label ?? t("tool.chapter.other")}
                {#if idx > 0}
                  <span class="crumb-sep" aria-hidden="true"><ArrowRight size={10} /></span>
                {/if}
                <button
                  type="button"
                  class="crumb-item"
                  class:is-live={isRunning && idx === chapters.length - 1}
                  class:is-err={chapter.unhealed}
                  data-chapter-key={chapter.key}
                  title={t("tool.jumpToChapter", { chapter: chapterTitle })}
                  onclick={(event) => handleBreadcrumbClick(chapter, event)}
                >
                  {chapterTitle}
                  <span class="crumb-count tabular">({chapter.steps.length})</span>
                </button>
              {/each}
            </div>
          {:else}
            <span class="summary-latest">
              <EntityText
                text={isRunning && liveSummary ? liveSummary : latest.intent}
                stopPropagation
                compact
              />
            </span>
          {/if}
        </span>

        <span class="rail-summary-right">
          {#if !isRunning && hasUnhealedTimeout}
            <span class="step-badge" data-tone="err">{t("tool.timedOut")}</span>
          {:else if retryCount > 0 && !hasUnhealedError}
            <span class="step-badge tabular" data-tone="warn">{t("tool.retryCount", { count: retryCount })}</span>
          {/if}
          <time class="step-duration tabular" datetime={latest.message.timestamp}>
            {formatShortTime(latest.message.timestamp)}
          </time>
          <span class="rail-chevron" class:is-open={rootOpen}><ChevronDown size={14} /></span>
        </span>
      </div>

      <!-- Expandable Rail Content -->
      {#if rootOpen}
        <div class="rail-reveal" bind:this={railRevealEl}>
          {#if showFilterBar}
            <div class="rail-filter-bar" role="toolbar" aria-label={t("tool.filterToolbar")}>
              <div class="filter-chips" role="group" aria-label={t("tool.filterToolbar")}>
                {#each filterChips as chip (chip.id)}
                  <button
                    type="button"
                    class="filter-chip"
                    class:is-active={filterCategory === chip.id}
                    class:is-err={Boolean(chip.isErr)}
                    data-filter-category={chip.id}
                    aria-pressed={filterCategory === chip.id}
                    onclick={() => (filterCategory = chip.id)}
                  >
                    <span>{chip.label}</span>
                    <span class="filter-chip-count tabular">{chip.count}</span>
                  </button>
                {/each}
              </div>

              <div class="filter-controls">
                <div class="filter-search">
                  <span class="filter-search-icon" aria-hidden="true">
                    <Search size={12} />
                  </span>
                  <input
                    bind:this={filterInputEl}
                    bind:value={filterQuery}
                    use:protectComposition
                    type="text"
                    class="filter-search-input"
                    placeholder={t("tool.filterPlaceholder")}
                    aria-label={t("tool.filterPlaceholder")}
                    autocomplete="off"
                    spellcheck="false"
                    onkeydown={handleFilterKeydown}
                  />
                  {#if filterQuery.length > 0}
                    <button
                      type="button"
                      class="filter-clear-btn"
                      aria-label={t("tool.filterClear")}
                      title={t("tool.filterClear")}
                      onclick={() => {
                        filterQuery = "";
                        filterInputEl?.focus();
                      }}
                    >
                      <X size={11} />
                    </button>
                  {/if}
                </div>

                <button
                  type="button"
                  class="filter-expand-btn"
                  disabled={!hasVisibleSteps}
                  aria-pressed={allVisibleExpanded}
                  title={allVisibleExpanded ? t("tool.collapseAllSteps") : t("tool.expandAllSteps")}
                  onclick={toggleExpandAllVisible}
                >
                  {#if allVisibleExpanded}
                    <ChevronsDownUp size={12} />
                    <span>{t("tool.collapseAllSteps")}</span>
                  {:else}
                    <ChevronsUpDown size={12} />
                    <span>{t("tool.expandAllSteps")}</span>
                  {/if}
                </button>
              </div>
            </div>
          {/if}

          {#if isFiltering && !hasVisibleSteps}
            <div class="filter-empty" aria-live="polite">
              <span class="filter-empty-text">{t("tool.filterNoMatches")}</span>
              <button type="button" class="filter-reset-btn" onclick={resetFilters}>
                {t("tool.filterReset")}
              </button>
            </div>
          {:else if phaseMode}
            <div class="outer-rail">
              <div class="rail-track" aria-hidden="true">
                {#if isRunning}
                  <span class="rail-flow"></span>
                {/if}
              </div>

              {#each visibleChapters as { chapter, index: idx, steps: displaySteps } (chapter.key)}
                {@const isLast = idx === chapters.length - 1}
                {@const isLiveChapter = isRunning && isLast}
                {@const expanded = isEffectiveChapterOpen(chapter, idx)}
                {@const peekId = !expanded ? expansion.peek.get(chapter.key) : undefined}
                {@const peekStep = peekId
                  ? displaySteps.find((s) => s.message.id === peekId)
                  : undefined}
                {@const lastStep = displaySteps.at(-1)}

                <section class="chapter-item" data-chapter-key={chapter.key}>
                  <span
                    class="chapter-node"
                    data-tone={chapterTone(chapter, isLiveChapter)}
                    aria-hidden="true"
                  >
                    {#if isLiveChapter}
                      <span class="pulse-ring"></span>
                    {/if}
                    {@render toolIcon(chapterIconKind(chapter), 12)}
                  </span>

                  <div
                    class="chapter-shell"
                    class:is-live={isLiveChapter}
                    class:is-framed={expanded || Boolean(peekStep)}
                    class:is-highlighted={highlightedChapterKey === chapter.key}
                  >
                    <div class="chapter-head">
                      <button
                        type="button"
                        class="chapter-title-btn"
                        aria-expanded={expanded}
                        onclick={() => toggleChapter(chapter, idx)}
                      >
                        <span class="chapter-title">{chapter.label ?? t("tool.chapter.steps")}</span>
                        <span class="chapter-count tabular">
                          {#if isFiltering && displaySteps.length !== chapter.steps.length}
                            {displaySteps.length}/{chapter.steps.length}
                          {:else}
                            {t("tool.stepCount", { count: chapter.steps.length })}
                          {/if}
                        </span>
                        {#if chapter.linesChanged > 0}
                          <span class="step-badge tabular" data-tone="accent">
                            {t("tool.linesCount", { count: chapter.linesChanged })}
                          </span>
                        {/if}
                        {#if chapter.healed}
                          <span class="step-badge" data-tone="warn">{t("tool.retriedPassed")}</span>
                        {:else if chapter.unhealedTimedOut}
                          <span class="step-badge" data-tone="err">{t("tool.timedOut")}</span>
                        {:else if chapter.unhealed}
                          <span class="step-badge" data-tone="err">{t("tool.failed")}</span>
                        {/if}
                      </button>

                      {#if !expanded}
                        <div class="chapter-chips">
                          {#each displaySteps as step (step.message.id)}
                            {@const targetConv = resolveTargetConversationChip(step)}
                            {@const chipLabel = targetConv
                              ? targetConv.label
                              : formatPlainEntityText(step.chip ?? step.intent)}
                            {@const intentTitle = formatPlainEntityText(step.intent)}
                            <button
                              type="button"
                              class="mini-chip"
                              class:is-active={peekId === step.message.id}
                              class:is-err={step.failed}
                              class:is-conv={Boolean(targetConv)}
                              title={step.tool?.timeout ? `${intentTitle} · ${formatCommandTimeoutSummary(step.tool.timeout)}` : intentTitle}
                              onclick={(event) => togglePeek(chapter.key, step.message.id, event)}
                            >
                              {#if step.failed}
                                <span class="mini-chip-dot" aria-hidden="true"></span>
                              {/if}
                              <span class="mini-chip-label">{chipLabel}</span>
                            </button>
                          {/each}
                        </div>
                      {:else}
                        <span class="chapter-subtitle" class:shimmer-text={isLiveChapter}>
                          <EntityText
                            text={isLiveChapter && liveSummary ? liveSummary : lastStep?.intent ?? ""}
                            stopPropagation
                            compact
                          />
                        </span>
                      {/if}

                      <button
                        type="button"
                        class="chapter-toggle-btn"
                        aria-expanded={expanded}
                        aria-label={expanded ? t("tool.collapseChapter") : t("tool.expandChapter")}
                        title={expanded ? t("tool.collapseChapter") : t("tool.expandChapter")}
                        onclick={() => toggleChapter(chapter, idx)}
                      >
                        <span class="rail-chevron" class:is-open={expanded}>
                          <ChevronDown size={13} />
                        </span>
                      </button>
                    </div>

                    {#if !expanded && peekStep}
                      <article
                        class="msg is-tool chapter-peek"
                        data-quote-message-id={peekStep.message.id}
                        tabindex="-1"
                        oncontextmenu={(event) => openMenu(event, peekStep)}
                      >
                        <ToolStepDetail
                          step={peekStep}
                          showHeader={true}
                          onclose={() => expansion.peek.delete(chapter.key)}
                        />
                      </article>
                    {/if}

                    {#if expanded}
                      <div class="sub-rail">
                        <div class="sub-rail-track" aria-hidden="true">
                          {#if isLiveChapter}
                            <span class="rail-flow"></span>
                          {/if}
                        </div>
                        {#each displaySteps as step (step.message.id)}
                          {@render railStepRow(step, true, chapter.key)}
                        {/each}
                        {#if !isFiltering && isLiveChapter && liveSummary}
                          {@render liveStepRow(liveSummary, true)}
                        {/if}
                      </div>
                    {/if}
                  </div>
                </section>
              {/each}
            </div>
          {:else}
            <div class="flat-rail">
              <div class="rail-track flat-track" aria-hidden="true">
                {#if isRunning}
                  <span class="rail-flow"></span>
                {/if}
              </div>
              {#each visibleFlatSteps as step (step.message.id)}
                {@render railStepRow(step, false)}
              {/each}
              {#if !isFiltering && isRunning && liveSummary}
                {@render liveStepRow(liveSummary, false)}
              {/if}
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .tool-group-row {
    padding: 4px 24px 4px 70px;
    max-width: 930px;
  }

  .msg.is-tool {
    margin: 0;
    min-width: 0;
  }

  .tool-group-row:focus,
  .msg.is-tool:focus {
    outline: none;
  }

  .tool-group-row:focus-visible,
  .msg.is-tool:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -3px;
    border-radius: var(--radius-sm);
  }

  .single-rail,
  .phase-rail-root {
    min-width: 0;
  }

  /* Top compact summary bar */
  .rail-summary-bar {
    width: 100%;
    box-sizing: border-box;
    border: none;
    background: transparent;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 6px 10px;
    border-radius: var(--radius-sm);
    cursor: pointer;
    user-select: none;
    text-align: left;
    color: var(--text-secondary);
    transition: background 0.15s ease, color 0.15s ease;
  }

  .rail-summary-bar:hover {
    background: var(--msg-hover-bg);
    color: var(--text-primary);
  }

  .rail-summary-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    flex: 1;
  }

  .rail-summary-right {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    flex-shrink: 0;
  }

  .summary-status-dot {
    position: relative;
    width: 16px;
    height: 16px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
  }

  .summary-status-dot.is-err::after {
    content: "";
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--status-danger);
  }

  .summary-status-check {
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--status-success-soft);
    color: var(--status-success);
    display: grid;
    place-items: center;
    flex-shrink: 0;
  }

  .summary-count {
    font-size: 12px;
    font-weight: 550;
    color: var(--text-primary);
    flex-shrink: 0;
  }

  .summary-latest {
    font-size: 12px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    flex: 1;
  }

  .summary-breadcrumbs {
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 12px;
    color: var(--text-muted);
    overflow-x: auto;
    overflow-y: hidden;
    white-space: nowrap;
    min-width: 0;
    flex: 1;
    scrollbar-width: none;
    overscroll-behavior-x: contain;
    -webkit-overflow-scrolling: touch;
  }

  .summary-breadcrumbs::-webkit-scrollbar {
    display: none;
  }

  .summary-breadcrumbs.is-dragging {
    cursor: grabbing;
  }

  .summary-breadcrumbs.fade-left:not(.fade-right) {
    -webkit-mask-image: linear-gradient(to right, transparent 0, #000 18px, #000 100%);
    mask-image: linear-gradient(to right, transparent 0, #000 18px, #000 100%);
  }

  .summary-breadcrumbs.fade-right:not(.fade-left) {
    -webkit-mask-image: linear-gradient(to right, #000 0, #000 calc(100% - 18px), transparent 100%);
    mask-image: linear-gradient(to right, #000 0, #000 calc(100% - 18px), transparent 100%);
  }

  .summary-breadcrumbs.fade-left.fade-right {
    -webkit-mask-image: linear-gradient(
      to right,
      transparent 0,
      #000 18px,
      #000 calc(100% - 18px),
      transparent 100%
    );
    mask-image: linear-gradient(
      to right,
      transparent 0,
      #000 18px,
      #000 calc(100% - 18px),
      transparent 100%
    );
  }

  .crumb-sep {
    display: inline-flex;
    opacity: 0.45;
    flex-shrink: 0;
  }

  .crumb-item {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
    white-space: nowrap;
    border: none;
    background: transparent;
    color: inherit;
    font: inherit;
    padding: 1px 5px;
    border-radius: 5px;
    cursor: pointer;
    box-sizing: border-box;
    transition: background 0.14s ease, color 0.14s ease;
  }

  .crumb-item:hover,
  .crumb-item:focus-visible {
    background: var(--bg-surface-2);
    color: var(--text-primary);
    outline: none;
  }

  .crumb-item:focus-visible {
    box-shadow: 0 0 0 1.5px var(--accent);
  }

  .crumb-item.is-live {
    color: var(--status-running);
    font-weight: 550;
  }

  .crumb-item.is-err {
    color: var(--status-danger);
  }

  .summary-breadcrumbs.is-dragging .crumb-item {
    cursor: grabbing;
  }

  .crumb-count {
    opacity: 0.72;
    font-size: 11px;
    flex-shrink: 0;
  }

  /* Inline filter toolbar for long tool groups */
  .rail-filter-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 6px;
    margin: 4px 0 6px 8px;
    padding: 5px 8px;
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    min-width: 0;
  }

  .filter-chips {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    min-width: 0;
  }

  .filter-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    border: 1px solid transparent;
    border-radius: var(--radius-pill);
    padding: 2px 8px;
    background: transparent;
    color: var(--text-muted);
    font-size: 11px;
    font-weight: 500;
    line-height: 1.4;
    cursor: pointer;
    transition: background 0.14s ease, color 0.14s ease, border-color 0.14s ease;
  }

  .filter-chip:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .filter-chip.is-active {
    background: var(--bg-surface-2);
    border-color: var(--border-strong, var(--border-subtle));
    color: var(--text-primary);
    font-weight: 550;
  }

  .filter-chip.is-err {
    color: var(--status-danger);
    background: color-mix(in srgb, var(--status-danger) 8%, transparent);
  }

  .filter-chip.is-err:hover {
    background: color-mix(in srgb, var(--status-danger) 14%, transparent);
    color: var(--status-danger);
  }

  .filter-chip.is-err.is-active {
    background: var(--status-danger-soft);
    border-color: color-mix(in srgb, var(--status-danger) 40%, transparent);
    color: var(--status-danger);
  }

  .filter-chip-count {
    font-size: 10.5px;
    opacity: 0.78;
  }

  .filter-controls {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    margin-left: auto;
    min-width: 0;
    flex: 1 1 180px;
    justify-content: flex-end;
  }

  .filter-search {
    position: relative;
    display: inline-flex;
    align-items: center;
    min-width: 110px;
    max-width: 220px;
    flex: 1 1 130px;
    height: 24px;
    padding: 0 6px;
    gap: 5px;
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
    background: var(--bg-code);
    transition: border-color 0.14s ease;
  }

  .filter-search:focus-within {
    border-color: var(--accent);
  }

  .filter-search-icon {
    display: inline-flex;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .filter-search-input {
    border: none;
    background: transparent;
    color: var(--text-primary);
    font-size: 11.5px;
    min-width: 0;
    width: 100%;
    padding: 0;
    outline: none;
  }

  .filter-search-input::placeholder {
    color: var(--text-muted);
    opacity: 0.8;
  }

  .filter-clear-btn {
    display: inline-grid;
    place-items: center;
    width: 16px;
    height: 16px;
    border: none;
    border-radius: 4px;
    padding: 0;
    background: transparent;
    color: var(--text-muted);
    cursor: pointer;
    flex-shrink: 0;
    transition: background 0.14s ease, color 0.14s ease;
  }

  .filter-clear-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .filter-expand-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 24px;
    padding: 0 8px;
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
    background: transparent;
    color: var(--text-secondary);
    font-size: 11px;
    font-weight: 500;
    white-space: nowrap;
    cursor: pointer;
    flex-shrink: 0;
    transition: background 0.14s ease, color 0.14s ease, border-color 0.14s ease;
  }

  .filter-expand-btn:hover:not(:disabled) {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .filter-expand-btn:disabled {
    opacity: 0.45;
    cursor: default;
  }

  .filter-empty {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    margin: 2px 0 4px 8px;
    padding: 9px 12px;
    border: 1px dashed var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: 12px;
    color: var(--text-muted);
  }

  .filter-reset-btn {
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
    padding: 3px 9px;
    background: var(--bg-surface-2);
    color: var(--text-primary);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    flex-shrink: 0;
    transition: background 0.14s ease, border-color 0.14s ease;
  }

  .filter-reset-btn:hover {
    background: var(--bg-elevated);
    border-color: var(--border-strong, var(--border-subtle));
  }

  /* Outer & flat rails */
  .outer-rail,
  .flat-rail {
    position: relative;
    margin-left: 8px;
    padding: 4px 0 4px 4px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .flat-rail {
    gap: 2px;
  }

  .rail-track,
  .sub-rail-track {
    position: absolute;
    left: 13.5px;
    top: 14px;
    bottom: 14px;
    width: 1px;
    background: var(--border-subtle);
    overflow: hidden;
    pointer-events: none;
  }

  .flat-track {
    left: 11.5px;
  }

  .sub-rail-track {
    left: 9.5px;
    top: 12px;
    bottom: 12px;
  }

  .rail-flow {
    display: block;
    width: 100%;
    height: 36px;
    background: linear-gradient(
      to bottom,
      transparent,
      var(--status-running),
      transparent
    );
    animation: railFlow 1.65s cubic-bezier(0.4, 0, 0.2, 1) infinite;
  }

  /* Phase chapters */
  .chapter-item {
    position: relative;
    padding-left: 30px;
    min-width: 0;
  }

  .chapter-node {
    position: absolute;
    left: 0;
    top: 8px;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    display: grid;
    place-items: center;
    z-index: 1;
    background: var(--bg-surface-2);
    color: var(--text-muted);
  }

  .chapter-node[data-tone="run"] {
    background: var(--status-running-soft);
    color: var(--status-running);
  }

  .chapter-node[data-tone="ok"] {
    background: var(--status-success-soft);
    color: var(--status-success);
  }

  .chapter-node[data-tone="err"] {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .chapter-shell {
    border: 1px solid transparent;
    border-radius: var(--radius-md);
    transition: border-color 0.24s ease, background 0.24s ease, box-shadow 0.24s ease;
    min-width: 0;
  }

  .chapter-shell:hover {
    border-color: var(--border-subtle);
  }

  .chapter-shell.is-framed {
    border-color: var(--border-subtle);
    background: var(--bg-surface);
  }

  .chapter-shell.is-live {
    border-color: color-mix(in srgb, var(--status-running) 34%, var(--border-subtle));
    background: color-mix(in srgb, var(--status-running) 3.5%, var(--bg-surface));
  }

  .chapter-shell.is-highlighted {
    border-color: color-mix(in srgb, var(--accent) 65%, var(--border-subtle));
    box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 20%, transparent);
    background: color-mix(in srgb, var(--accent) 5%, var(--bg-surface));
  }

  .chapter-head {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 10px;
    min-width: 0;
  }

  .chapter-title-btn {
    border: none;
    background: transparent;
    padding: 0;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    cursor: pointer;
    flex-shrink: 0;
    color: var(--text-primary);
  }

  .chapter-title {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .chapter-count {
    font-size: 11px;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    color: var(--text-muted);
  }

  .chapter-chips {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    flex: 1;
    overflow-x: auto;
    scrollbar-width: none;
  }

  .chapter-chips::-webkit-scrollbar {
    display: none;
  }

  .mini-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 2px 7px;
    background: var(--bg-surface-2);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: 11px;
    white-space: nowrap;
    cursor: pointer;
    flex-shrink: 0;
    transition: background 0.14s ease, border-color 0.14s ease, color 0.14s ease;
  }

  .mini-chip:hover {
    color: var(--text-primary);
    background: var(--bg-elevated);
  }

  .mini-chip.is-active {
    background: var(--status-running-soft);
    border-color: color-mix(in srgb, var(--status-running) 42%, transparent);
    color: var(--text-primary);
  }

  .mini-chip.is-conv {
    font-family: inherit;
    color: var(--link-color);
    background: var(--status-info-soft);
    border-color: color-mix(in srgb, var(--link-color) 24%, transparent);
  }

  .mini-chip-label {
    overflow: hidden;
    text-overflow: ellipsis;
    max-width: 180px;
  }

  .mini-chip-dot {
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: var(--status-danger);
    flex-shrink: 0;
  }

  .chapter-subtitle {
    font-size: 12px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    flex: 1;
  }

  .chapter-toggle-btn {
    border: none;
    background: transparent;
    padding: 2px 4px;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    color: var(--text-muted);
    font-size: 11.5px;
    cursor: pointer;
    flex-shrink: 0;
    transition: color 0.14s ease;
  }

  .chapter-toggle-btn:hover {
    color: var(--text-primary);
  }

  .chapter-peek {
    border-top: 1px solid var(--border-subtle);
    padding: 10px 11px;
    animation: peekIn 200ms cubic-bezier(0.22, 1, 0.36, 1) both;
  }

  .sub-rail {
    position: relative;
    border-top: 1px solid var(--border-subtle);
    padding: 6px 10px 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  /* Individual rail steps */
  .rail-step {
    position: relative;
    padding-left: 26px;
    min-width: 0;
  }

  .rail-step.is-sub {
    padding-left: 22px;
  }

  .rail-node {
    position: absolute;
    left: 0;
    top: 7px;
    width: 18px;
    height: 18px;
    border-radius: 50%;
    display: grid;
    place-items: center;
    z-index: 1;
    background: var(--bg-surface-2);
    color: var(--text-muted);
  }

  .rail-node.is-sub {
    width: 16px;
    height: 16px;
    left: 1px;
    top: 7px;
  }

  .rail-node[data-tone="accent"] {
    background: var(--status-running-soft);
    color: var(--status-running);
  }

  .rail-node[data-tone="ok"] {
    background: var(--status-success-soft);
    color: var(--status-success);
  }

  .rail-node[data-tone="err"] {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .live-node {
    background: transparent;
  }

  .rail-step-shell {
    border: 1px solid transparent;
    border-radius: var(--radius-sm);
    transition: border-color 0.16s ease, background 0.16s ease;
    min-width: 0;
  }

  .rail-step-shell.is-open {
    border-color: var(--border-subtle);
    background: var(--bg-surface);
    margin: 3px 0;
    padding: 4px 8px 8px;
  }

  .rail-step-head {
    width: 100%;
    border: none;
    background: transparent;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 7px;
    border-radius: var(--radius-xs);
    cursor: pointer;
    user-select: none;
    text-align: left;
    color: var(--text-secondary);
    transition: background 0.14s ease, color 0.14s ease;
  }

  .rail-step-shell.is-open > .rail-step-head {
    padding: 3px 2px;
  }

  .rail-step-head:hover {
    background: var(--msg-hover-bg);
    color: var(--text-primary);
  }

  .rail-step-shell.is-open > .rail-step-head:hover {
    background: transparent;
  }

  .rail-step-left {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    flex: 1;
  }

  .rail-step-intent {
    font-size: 12.5px;
    font-weight: 500;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .step-chip {
    font-family: var(--font-mono);
    font-size: 11px;
    padding: 1px 6px;
    border-radius: 5px;
    background: var(--bg-surface-2);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 210px;
    flex-shrink: 1;
  }

  .step-chip-link {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-family: inherit;
    font-weight: 520;
    color: var(--link-color);
    background: var(--status-info-soft);
    border: 1px solid color-mix(in srgb, var(--link-color) 28%, transparent);
    text-decoration: none;
    max-width: 260px;
    transition: background 0.12s ease, border-color 0.12s ease;
  }

  .step-chip-link:hover,
  .step-chip-link:focus-visible {
    background: color-mix(in srgb, var(--link-color) 18%, transparent);
    border-color: color-mix(in srgb, var(--link-color) 48%, transparent);
    text-decoration: none;
  }

  .step-chip-link :global(svg) {
    flex-shrink: 0;
  }

  .step-chip-link-text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .rail-step-right {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .step-badge {
    font-size: 11px;
    font-weight: 550;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    flex-shrink: 0;
  }

  .step-badge[data-tone="ok"] {
    background: var(--status-success-soft);
    color: var(--status-success);
  }

  .step-badge[data-tone="err"] {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .step-badge[data-tone="warn"] {
    background: var(--status-warn-soft);
    color: var(--status-warn);
  }

  .step-badge[data-tone="accent"] {
    background: var(--status-running-soft);
    color: var(--status-running);
  }

  .step-duration {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .rail-chevron {
    display: flex;
    flex-shrink: 0;
    color: var(--text-muted);
    transition: transform 220ms cubic-bezier(0.22, 1, 0.36, 1);
  }

  .rail-chevron.is-open {
    transform: rotate(180deg);
  }

  .rail-step-body {
    padding-top: 7px;
    animation: peekIn 180ms cubic-bezier(0.22, 1, 0.36, 1) both;
  }

  .rail-reveal,
  .sub-rail {
    animation: peekIn 190ms cubic-bezier(0.22, 1, 0.36, 1) both;
  }

  /* Live running row */
  .live-row-content {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 7px;
    min-width: 0;
  }

  .step-diff-badge {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .step-diff-add {
    color: var(--status-success);
  }

  .step-diff-del {
    color: var(--status-danger);
  }

  .pulse-ring {
    position: absolute;
    inset: 2px;
    border-radius: 50%;
    background: color-mix(in srgb, var(--status-running) 35%, transparent);
    animation: livePulse 1.8s cubic-bezier(0.2, 0.8, 0.2, 1) infinite;
    pointer-events: none;
  }

  .pulse-dot {
    position: relative;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--status-running);
  }

  .shimmer-text {
    font-size: 12.5px;
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    background: linear-gradient(
      105deg,
      var(--text-muted) 0%,
      var(--text-muted) 36%,
      var(--text-primary) 50%,
      var(--text-muted) 64%,
      var(--text-muted) 100%
    );
    background-size: 240% 100%;
    -webkit-background-clip: text;
    background-clip: text;
    color: transparent;
    animation: textShimmer 2.3s linear infinite;
  }

  @keyframes livePulse {
    0% {
      transform: scale(1);
      opacity: 0.72;
    }
    70%,
    100% {
      transform: scale(2.15);
      opacity: 0;
    }
  }

  @keyframes textShimmer {
    0% {
      background-position: 180% 0;
    }
    100% {
      background-position: -180% 0;
    }
  }

  @keyframes railFlow {
    0% {
      transform: translateY(-100%);
      opacity: 0;
    }
    30%,
    70% {
      opacity: 0.9;
    }
    100% {
      transform: translateY(280%);
      opacity: 0;
    }
  }

  @keyframes peekIn {
    0% {
      opacity: 0;
      transform: translateY(-4px);
    }
    100% {
      opacity: 1;
      transform: translateY(0);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .pulse-ring,
    .rail-flow,
    .shimmer-text,
    .chapter-peek,
    .rail-step-body,
    .rail-reveal,
    .sub-rail {
      animation: none;
    }

    .shimmer-text {
      background: none;
      color: var(--text-primary);
    }

    .rail-chevron {
      transition: none;
    }
  }

  @media (max-width: 600px) {
    .tool-group-row {
      padding: 4px 12px;
    }

    .summary-breadcrumbs,
    .chapter-subtitle {
      display: none;
    }

    .step-chip {
      max-width: 130px;
    }
  }
</style>
