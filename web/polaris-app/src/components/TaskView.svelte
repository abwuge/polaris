<script lang="ts">
  import { protectComposition } from "../lib/composition";
  import { tick } from "svelte";
  import {
    ArrowUp,
    ArrowUpRight,
    Sparkles,
    Timer,
    AlertTriangle,
    WifiOff,
    LoaderCircle,
    Link2,
    Paperclip,
    PanelLeftOpen,
    Search,
    Maximize2,
    Minimize2,
    Eraser,
    RotateCcw,
  } from "@lucide/svelte";
  import type { ModelOption, TaskReasoning } from "../lib/protocol/generated";
  import { computeDraftMetrics } from "../lib/chat-interaction";
  import {
    followConversationLink,
    pastedConversationLink,
  } from "../lib/conversation-link";
  import { hasDraggedFiles } from "../lib/clipboard-images.svelte";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import { extractUserConversationLinks } from "../lib/user-markdown";
  import AutonomousLaunchpad from "./AutonomousLaunchpad.svelte";
  import ImagePreviews from "./ImagePreviews.svelte";
  import PendingFiles from "./PendingFiles.svelte";
  import TaskMemoryToggle from "./TaskMemoryToggle.svelte";
  import TaskModelMenu from "./TaskModelMenu.svelte";
  import WorkspacePicker from "./WorkspacePicker.svelte";
  import TaskWorkspace from "./TaskWorkspace.svelte";

  let {
    session,
    onOpen,
    onNewTask,
    onNewTaskInWorkspace,
    sidebarCollapsed = false,
    shortcutMod = "⌘",
    onExpandSidebar,
    onOpenPalette,
    canGoBack = false,
    canGoForward = false,
    backTitle = null,
    forwardTitle = null,
    onNavigateBack,
    onNavigateForward,
  }: {
    session: Session;
    onOpen: (id: string) => void;
    onNewTask?: () => void;
    onNewTaskInWorkspace?: (workspace: string) => void;
    sidebarCollapsed?: boolean;
    shortcutMod?: string;
    onExpandSidebar?: () => void;
    onOpenPalette?: () => void;
    canGoBack?: boolean;
    canGoForward?: boolean;
    backTitle?: string | null;
    forwardTitle?: string | null;
    onNavigateBack?: () => void;
    onNavigateForward?: () => void;
  } = $props();

  const temporaryHintId = $props.id();
  const draft = $derived(session.taskDraft);
  const clipboard = $derived(draft.clipboard);
  let goalInput = $state<HTMLTextAreaElement>();
  let fileInput = $state<HTMLInputElement>();
  let dragDepth = $state(0);
  let changingModel = $state(false);
  let expanded = $state(false);
  let clearedGoal = $state<string | null>(null);
  let clearUndoTimer: number | null = null;

  const goalMetrics = $derived(computeDraftMetrics(draft.goal));
  const submitShortcutLabel = $derived(`${shortcutMod}↵`);

  $effect(() => {
    return () => {
      if (clearUndoTimer !== null) {
        window.clearTimeout(clearUndoTimer);
        clearUndoTimer = null;
      }
    };
  });

  function dismissClearUndo(): void {
    if (clearUndoTimer !== null) {
      window.clearTimeout(clearUndoTimer);
      clearUndoTimer = null;
    }
    clearedGoal = null;
  }

  function clearGoalDraft(): void {
    if (!draft.goal || busy) return;
    const prev = draft.goal;
    draft.goal = "";
    dismissClearUndo();
    clearedGoal = prev;
    clearUndoTimer = window.setTimeout(() => {
      clearedGoal = null;
      clearUndoTimer = null;
    }, 8000);
    void tick().then(() => goalInput?.focus());
  }

  function undoClearGoal(): void {
    if (clearedGoal === null || busy) return;
    const restored = clearedGoal;
    dismissClearUndo();
    draft.goal = restored;
    void tick().then(() => {
      if (!goalInput) return;
      goalInput.focus();
      const end = goalInput.value.length;
      goalInput.setSelectionRange(end, end);
    });
  }

  $effect(() => {
    if (!session.focusTaskGoal || session.selected || !goalInput) return;
    const input = goalInput;
    session.focusTaskGoal = false;
    void tick().then(() => {
      if (goalInput !== input) return;
      input.focus();
      const end = input.value.length;
      input.setSelectionRange(end, end);
      input.scrollTop = input.scrollHeight;
    });
  });
  const reasoningStorageKey = "polaris.task-reasoning";
  let preferences = $state(readReasoningPreferences());
  const primary = $derived(session.primaryProvider?.profile);
  const primaryModel = $derived(primary && session.modelCatalogs[primary.id]?.models
    .find((entry) => entry.id === primary.default_model));

  function modelKey(providerId: string, model: string): string {
    return JSON.stringify([session.connectionProfileId, providerId, model]);
  }

  function getEffort(providerId: string, model: string, option: ModelOption | undefined): string {
    const saved = preferences[modelKey(providerId, model)];
    const levels = option?.reasoning_efforts;
    if (typeof saved === "string" && saved &&
      (session.modelCatalogs[providerId]?.status === "loading" || levels?.includes(saved))) {
      return saved;
    }
    const preferred = option?.default_reasoning_effort;
    if (preferred && (!levels?.length || levels.includes(preferred))) return preferred;
    if (!levels?.length || levels.includes("medium")) return "medium";
    return levels[Math.floor(levels.length / 2)];
  }

  const reasoning: TaskReasoning | undefined = $derived(primary && {
    provider_id: primary.id,
    model: primary.default_model,
    effort: getEffort(primary.id, primary.default_model, primaryModel),
    ...(draft.allRoles ? { all_roles: true } : {}),
  });

  function readReasoningPreferences(): Record<string, unknown> {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem(reasoningStorageKey) ?? "{}");
      if (saved && typeof saved === "object" && !Array.isArray(saved)) {
        return saved as Record<string, unknown>;
      }
    } catch {
      // Preferences remain usable for the session when storage is unavailable.
    }
    return {};
  }

  function chooseReasoning(providerId: string, model: string, effort: string): void {
    const key = modelKey(providerId, model);
    if (preferences[key] === effort) return;
    preferences[key] = effort;
    try {
      localStorage.setItem(reasoningStorageKey, JSON.stringify(preferences));
    } catch {
      // Keep the choice in memory if it cannot be saved.
    }
  }
  const busy = $derived(draft.busy);
  const draggingFiles = $derived(dragDepth > 0 && !busy);

  const resolvedWorkspace = $derived(session.projectWorkspace);
  const waitingForEffort = $derived(primary && session.modelCatalogs[primary.id]?.status === "loading");
  const budgetConflict = $derived(session.primaryIsAgent && session.settings?.task_budget.max_tokens != null);
  const cappedRoles = $derived(draft.allRoles ? "" : session.cappedAgentRoles(session.settings));
  const unavailable = $derived(session.primaryIsAgent && !waitingForEffort &&
    !primaryModel?.default_reasoning_effort && !primaryModel?.reasoning_efforts?.length);

  const canStart = $derived(
    session.ready && !session.updating && !waitingForEffort && !budgetConflict && !unavailable &&
    Boolean(draft.goal.trim() || clipboard.hasAny) && !clipboard.reading &&
    Boolean(resolvedWorkspace) && !busy && !changingModel,
  );

  const draftLinks = $derived(
    extractUserConversationLinks(draft.goal, window.location, (id) => session.conversationTitle(id)),
  );

  function handleGoalPaste(event: ClipboardEvent): void {
    void clipboard.paste(event, busy);
    if (busy || event.defaultPrevented || !event.clipboardData) return;
    const link = pastedConversationLink(event.clipboardData, window.location);
    if (!link) return;
    event.preventDefault();
    const start = goalInput?.selectionStart ?? draft.goal.length;
    const end = goalInput?.selectionEnd ?? start;
    draft.goal = draft.goal.slice(0, start) + link.href + draft.goal.slice(end);
    const nextCaret = start + link.href.length;
    void tick().then(() => {
      goalInput?.focus();
      goalInput?.setSelectionRange(nextCaret, nextCaret);
    });
  }

  function handleFileInputChange(event: Event): void {
    const input = event.currentTarget as HTMLInputElement;
    if (input.files?.length) {
      void clipboard.addFiles(input.files, busy);
    }
    input.value = "";
  }

  function handleDragEnter(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    dragDepth += 1;
  }

  function handleDragOver(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.dataTransfer) {
      event.dataTransfer.dropEffect = busy ? "none" : "copy";
    }
  }

  function handleDragLeave(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    dragDepth = Math.max(0, dragDepth - 1);
  }

  function handleDrop(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    event.stopPropagation();
    dragDepth = 0;
    void clipboard.drop(event, busy);
  }

  async function start(): Promise<void> {
    if (!canStart) return;
    const submitted = draft;
    submitted.busy = true;
    const nav = session.navigationRevision;
    let startedTaskId: string | null = null;
    const ok = await session.perform(async () => {
      const result = await session.request({
        type: "start_task",
        request_id: crypto.randomUUID(),
        goal: submitted.goal.trim(),
        workspace: resolvedWorkspace,
        use_memory: submitted.useMemory,
        temporary: submitted.temporary,
        reasoning,
        ...(clipboard.images.length ? { images: [...clipboard.images] } : {}),
        ...(clipboard.files.length ? { files: [...clipboard.files] } : {}),
      });
      if (result.type === "task_started") {
        startedTaskId = result.task_id;
      }
    });
    if (ok) {
      submitted.clear();
      if (
        startedTaskId &&
        session.navigationRevision === nav &&
        session.view === "tasks" &&
        session.selected === null
      ) {
        session.archiveOpen = false;
        onOpen(startedTaskId);
      }
    }
    submitted.busy = false;
  }
  const loadingBoot = $derived(
    (!session.connected && session.connection === "connecting") ||
      (session.connected && !session.settingsError && !session.settings),
  );
</script>

{#if session.selected}
  {#key session.selected}
    <TaskWorkspace
      {session}
      {onOpen}
      {onNewTask}
      {onNewTaskInWorkspace}
      {sidebarCollapsed}
      {shortcutMod}
      {onExpandSidebar}
      {canGoBack}
      {canGoForward}
      {backTitle}
      {forwardTitle}
      {onNavigateBack}
      {onNavigateForward}
    />
  {/key}
{:else}
  {#if sidebarCollapsed && onExpandSidebar}
    <div class="desktop-collapsed-float">
      <button
        type="button"
        class="icon-btn desktop-sidebar-expand-btn"
        aria-label={t("sidebar.expandRail", { shortcut: `${shortcutMod}B` })}
        title={t("sidebar.expandRail", { shortcut: `${shortcutMod}B` })}
        onclick={onExpandSidebar}
      >
        <PanelLeftOpen size={15} />
      </button>
      {#if onOpenPalette}
        <button
          type="button"
          class="icon-btn desktop-sidebar-expand-btn"
          aria-label={t("sidebar.openSearch", { shortcut: `${shortcutMod}K` })}
          title={t("sidebar.openSearch", { shortcut: `${shortcutMod}K` })}
          onclick={onOpenPalette}
        >
          <Search size={15} />
        </button>
      {/if}
    </div>
  {/if}
  <AutonomousLaunchpad {session} {onOpen}>
      {#if !session.connected && session.connection !== "connecting"}
        <section class="setup-callout">
          <div class="setup-callout-icon">
            <WifiOff size={18} />
          </div>
          <div class="setup-callout-body">
            <strong>{t("launch.disconnected")}</strong>
          </div>
          <button
            class="primary sm"
            onclick={() => session.openSettings("connection")}
          >
            {t("launch.connectionSettings")}
            <ArrowUpRight size={14} />
          </button>
        </section>
      {:else if session.connected && session.settingsError}
        <section class="setup-callout warn">
          <div class="setup-callout-icon">
            <AlertTriangle size={18} />
          </div>
          <div class="setup-callout-body">
            <strong>{t("launch.settingsError")}</strong>
          </div>
          <button
            class="primary sm"
            onclick={() => session.openSettings("models")}
          >
            {t("launch.openSettings")}
            <ArrowUpRight size={14} />
          </button>
        </section>
      {:else if session.connected && session.settings && !session.ready}
        <section class="setup-callout accent">
          <div class="setup-callout-icon">
            <Sparkles size={18} />
          </div>
          <div class="setup-callout-body">
            <strong>{t("launch.noModel")}</strong>
          </div>
          <button
            class="primary sm"
            onclick={() => session.openSettings("models")}
          >
            {t("launch.configureModel")}
            <ArrowUpRight size={14} />
          </button>
        </section>
      {:else if session.connected && session.settings && budgetConflict}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>{t("launch.tokenLimitUnsupported")}</strong>
          </div>
          <button class="primary sm" onclick={() => session.openSettings("execution")}>
            {t("launch.adjustLimits")} <ArrowUpRight size={14} />
          </button>
        </section>
      {:else if session.connected && session.settings && unavailable}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>{t("launch.effortUnavailable")}</strong>
          </div>
          <button class="primary sm"
            onclick={() => session.primaryProvider && session.refreshModelCatalog(session.primaryProvider)}>
            {t("common.reload")}
          </button>
        </section>
      {:else if session.connected && session.settings && cappedRoles}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>{t("launch.rolesTokenLimitUnsupported", { roles: cappedRoles })}</strong>
          </div>
          <button class="primary sm" disabled={busy || changingModel} onclick={() => (draft.allRoles = true)}>
            {t("launch.usePrimaryForAll")}
          </button>
        </section>
      {:else if session.connected && session.settings && draft.useMemory && session.reflectionBudgetConflict(session.settings.memory)}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>{t("launch.reflectionTokenLimitUnsupported")}</strong>
          </div>
          <button class="primary sm" onclick={() => session.openSettings("memory")}>
            {t("launch.adjustReflectionLimits")} <ArrowUpRight size={14} />
          </button>
        </section>
      {/if}

      <form
        class="composer-card"
        class:is-loading={loadingBoot}
        class:is-drag-over={draggingFiles}
        ondragenter={handleDragEnter}
        ondragover={handleDragOver}
        ondragleave={handleDragLeave}
        ondrop={handleDrop}
        onsubmit={(e) => {
          e.preventDefault();
          void start();
        }}
      >
        {#if draggingFiles}
          <div class="drop-overlay" aria-hidden="true">
            <Paperclip size={18} />
            <span>{t("composer.dropFilesHint")}</span>
          </div>
        {/if}
        <input
          bind:this={fileInput}
          class="file-input-hidden"
          type="file"
          multiple
          hidden
          aria-hidden="true"
          tabindex="-1"
          onchange={handleFileInputChange}
        />
        <div class="composer-editor">
          <textarea
            use:protectComposition
            bind:this={goalInput}
            class="goal-textarea"
            class:is-expanded={expanded}
            aria-label={t("launch.goalLabel")}
            rows="4"
            bind:value={draft.goal}
            readonly={busy}
            oninput={() => {
              if (clearedGoal !== null && draft.goal.length > 0) {
                dismissClearUndo();
              }
            }}
            onpaste={handleGoalPaste}
            placeholder={t("launch.goalPlaceholder")}
            onkeydown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                void start();
              }
            }}
          ></textarea>
          {#if draftLinks.length > 0}
            <div class="draft-links" aria-label={t("composer.referencedConversations")}>
              {#each draftLinks as link (link.id)}
                <a
                  class="draft-link-chip"
                  href={link.href}
                  title={link.href}
                  onclick={(event) => followConversationLink(event, link.href)}
                >
                  <Link2 size={11} />
                  <span>{link.title}</span>
                </a>
              {/each}
            </div>
          {/if}
          <ImagePreviews images={clipboard.images} remove={(index) => clipboard.remove(index)} disabled={busy} />
          <PendingFiles files={clipboard.files} remove={(index) => clipboard.removeFile(index)} disabled={busy} />
          {#if clipboard.error}<div role="alert">{clipboard.error}</div>{/if}
        </div>

        <div class="composer-footer">
          <div class="composer-meta">
            <button
              type="button"
              class="attach-btn"
              aria-label={t("composer.attachFiles")}
              title={t("composer.attachFilesTitle")}
              disabled={busy || clipboard.reading}
              onclick={() => fileInput?.click()}
            >
              <Paperclip size={15} />
            </button>
            {#if reasoning?.model}
              <TaskModelMenu {session} {reasoning} {primaryModel} bind:allRoles={draft.allRoles} bind:busy={changingModel} disabled={busy}
                getEffort={(id, model) => getEffort(id, model.id, model)} onEffortChange={chooseReasoning} />
            {/if}
            <WorkspacePicker {session} current={resolvedWorkspace} onChoose={(path) => session.chooseProjectWorkspace(path)} />
            {#if session.settings?.memory.enabled}
              <TaskMemoryToggle enabled={draft.useMemory} disabled={busy} tooltipAlign="start"
                ontoggle={(enabled) => { draft.useMemory = enabled; }} />
            {/if}
            <button
              type="button"
              class="temporary-toggle"
              aria-pressed={draft.temporary}
              aria-label={t("app.temporaryTask")}
              aria-describedby={temporaryHintId}
              title={session.temporaryHint}
              disabled={busy}
              onclick={() => { draft.temporary = !draft.temporary; }}
            >
              <Timer size={15} />
              {#if draft.temporary}<span>{t("app.temporaryTask")}</span>{/if}
            </button>
            <span hidden id={temporaryHintId}>{session.temporaryHint}</span>
            {#if clearedGoal !== null}
              <div class="goal-undo-pill" role="status">
                <span>{t("composer.draftCleared")}</span>
                <button
                  type="button"
                  class="goal-undo-btn"
                  aria-label={t("composer.undoClear")}
                  onclick={undoClearGoal}
                >
                  <RotateCcw size={11} />
                  <span>{t("composer.undo")}</span>
                </button>
              </div>
            {/if}
          </div>

          <div class="composer-submit">
            {#if goalMetrics.showBadge}
              <span class="goal-draft-stats" data-draft-stats>
                {t("composer.draftStats", {
                  chars: goalMetrics.chars,
                  lines: goalMetrics.lines,
                })}
              </span>
            {/if}
            {#if draft.goal.length > 0 && !busy}
              <button
                type="button"
                class="goal-clear-btn"
                aria-label={t("composer.clearDraft")}
                title={t("composer.clearDraft")}
                onclick={clearGoalDraft}
              >
                <Eraser size={13} />
                <span>{t("composer.clear")}</span>
              </button>
            {/if}
            <button
              type="button"
              class="attach-btn expand-goal-btn"
              class:active={expanded}
              aria-pressed={expanded}
              aria-label={expanded ? t("composer.collapseEditor") : t("composer.expandEditor")}
              title={expanded ? t("composer.collapseEditor") : t("composer.expandEditor")}
              onclick={() => {
                expanded = !expanded;
                void tick().then(() => goalInput?.focus());
              }}
            >
              {#if expanded}
                <Minimize2 size={14} />
              {:else}
                <Maximize2 size={14} />
              {/if}
            </button>
            {#if session.updating}
              <span role="status">{t("launch.updating")}</span>
            {:else}
              <kbd class="composer-shortcut-hint" aria-hidden="true">{submitShortcutLabel}</kbd>
            {/if}
            <button
              type="submit"
              class="primary launch-btn"
              aria-label={busy ? t("launch.starting") : waitingForEffort ? t("launch.loadingEffort") : t("launch.startTask")}
              title={busy ? t("launch.starting") : waitingForEffort ? t("launch.loadingEffort") : t("launch.startTaskShortcut", { shortcut: submitShortcutLabel })}
              disabled={!canStart}
            >
              {#if busy || waitingForEffort || loadingBoot}
                <LoaderCircle size={15} class="spin" />
              {:else}
                <ArrowUp size={16} />
              {/if}
            </button>
          </div>
        </div>
      </form>
  </AutonomousLaunchpad>
{/if}

<style>
  /* Setup Callout */
  .setup-callout {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 13px 16px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-sm);
  }

  .setup-callout.accent {
    border-color: var(--accent-border);
    background: color-mix(in srgb, var(--accent) 6%, var(--bg-surface));
  }

  .setup-callout.warn {
    border-color: color-mix(in srgb, var(--status-warn) 38%, transparent);
    background: color-mix(in srgb, var(--status-warn) 6%, var(--bg-surface));
  }

  .setup-callout-icon {
    width: 36px;
    height: 36px;
    border-radius: 10px;
    display: grid;
    place-items: center;
    background: var(--bg-surface-2);
    color: var(--accent);
    flex-shrink: 0;
  }

  .setup-callout.warn .setup-callout-icon {
    color: var(--status-warn);
  }

  .setup-callout-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .setup-callout-body strong {
    font-size: 13.5px;
    font-weight: 600;
  }


  /* Composer Card */
  .composer-card {
    position: relative;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-xl);
    box-shadow: var(--shadow-md);
    display: flex;
    flex-direction: column;
    transition: border-color 0.2s ease, box-shadow 0.2s ease;
  }

  .composer-card.is-loading {
    opacity: 0.72;
  }

  .composer-card.is-drag-over {
    border-color: var(--accent);
    box-shadow:
      var(--shadow-md),
      0 0 0 3px var(--accent-soft);
  }

  .file-input-hidden {
    display: none;
  }

  .drop-overlay {
    position: absolute;
    inset: 6px;
    z-index: 5;
    border-radius: calc(var(--radius-xl) - 4px);
    border: 1.5px dashed var(--accent);
    background: color-mix(in srgb, var(--bg-surface) 84%, var(--accent) 16%);
    backdrop-filter: blur(3px);
    color: var(--accent);
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    font-size: 13.5px;
    font-weight: 550;
    pointer-events: none;
  }

  .composer-card:focus-within {
    border-color: var(--accent-border);
    box-shadow:
      var(--shadow-md),
      0 0 0 3px var(--accent-soft);
  }

  .composer-editor {
    padding: 18px 20px 10px;
  }

  .goal-textarea {
    border: 0 !important;
    background: transparent !important;
    box-shadow: none !important;
    padding: 0 !important;
    font-size: 15.5px;
    line-height: 1.65;
    min-height: 112px;
    resize: none;
  }

  .goal-textarea.is-expanded {
    height: min(44vh, 440px);
    min-height: min(44vh, 440px);
    max-height: 58vh;
    overflow-y: auto;
  }

  .draft-links {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-top: 8px;
  }

  .draft-link-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 100%;
    padding: 2px 8px;
    border-radius: 5px;
    font-size: 12px;
    font-weight: 500;
    background: var(--link-soft);
    color: var(--link-color);
    border: 1px solid color-mix(in srgb, var(--link-color) 28%, transparent);
    text-decoration: none;
  }

  .draft-link-chip:hover {
    text-decoration: underline;
    text-underline-offset: 2px;
  }

  .draft-link-chip span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .composer-footer {
    border-radius: 0 0 var(--radius-xl) var(--radius-xl);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 12px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-wrap: wrap;
  }

  .composer-meta {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    min-width: 0;
  }

  .attach-btn,
  .temporary-toggle {
    min-width: 30px;
    height: 30px;
    border-radius: var(--radius-pill);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    padding: 0 7px;
    font-size: 12px;
  }

  .attach-btn {
    width: 30px;
    padding: 0;
  }

  .attach-btn:hover:not(:disabled),
  .temporary-toggle:hover:not(:disabled) {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .temporary-toggle[aria-pressed="true"] {
    color: var(--text-primary);
    background: var(--accent-soft);
    border-color: var(--accent-border);
  }

  @media (max-width: 520px) {
    .composer-footer { gap: 6px; padding-inline: 10px; }
    .composer-meta { gap: 6px; }
  }

  .composer-submit {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-left: auto;
    flex-wrap: wrap;
  }

  .expand-goal-btn.active {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .goal-draft-stats {
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
    padding: 2px 7px;
    border-radius: 5px;
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    white-space: nowrap;
    user-select: none;
  }

  .goal-clear-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 28px;
    min-height: 0;
    padding: 0 8px;
    border-radius: var(--radius-pill);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
  }

  .goal-clear-btn:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .goal-undo-pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 2px 5px 2px 9px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    font-size: 11.5px;
    color: var(--text-secondary);
  }

  .goal-undo-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    min-height: 0;
    padding: 0 8px;
    border: 0;
    border-radius: var(--radius-pill);
    background: var(--accent-soft);
    color: var(--accent);
    font-size: 11px;
    font-weight: 600;
    cursor: pointer;
  }

  .goal-undo-btn:hover {
    background: color-mix(in srgb, var(--accent) 22%, transparent);
  }

  .composer-shortcut-hint {
    font-family: var(--font-sans);
    font-size: 11px;
    font-weight: 550;
    line-height: 1;
    color: var(--text-muted);
    padding: 4px 6px;
    border-radius: 6px;
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    user-select: none;
    white-space: nowrap;
  }

  .launch-btn {
    width: 34px;
    height: 34px;
    padding: 0;
    border-radius: 10px;
  }

  :global(.spin) {
    animation: spin 1s linear infinite;
  }

  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }

  @media (max-width: 600px) {
    .setup-callout {
      flex-wrap: wrap;
    }
  }
</style>
