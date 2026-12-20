<script lang="ts">
  import { tick } from "svelte";
  import {
    Archive,
    BellOff,
    Check,
    Download,
    FileCode2,
    Folder,
    Link,
    Pencil,
    Pin,
    PinOff,
    Plus,
    Radar,
    RotateCcw,
    RotateCw,
    Square,
    TimerOff,
    Trash2,
  } from "@lucide/svelte";
  import type { TaskRow } from "../lib/protocol/generated";
  import type { ConversationExportFormat } from "../lib/conversation-tools";
  import { t, taskStatusLabel } from "../lib/i18n";
  import { taskDisplayTitle, workspaceShortName } from "../lib/sidebar-tasks";

  let {
    task,
    x,
    y,
    canIgnore = false,
    onClose,
    onStop,
    onRecover,
    onMarkRead,
    onIgnore,
    onRename,
    onTogglePin,
    onClearLongTerm,
    onKeepTemporary,
    onToggleArchive,
    onNewTaskInWorkspace,
    onCopyLink,
    onCopyWorkspacePath,
    onExport,
    onRemove,
  }: {
    task: TaskRow;
    x: number;
    y: number;
    canIgnore?: boolean;
    onClose: (restoreFocus?: boolean) => void;
    onStop: (task: TaskRow) => void;
    onRecover: (task: TaskRow) => void;
    onMarkRead: (task: TaskRow) => void;
    onIgnore: (task: TaskRow) => void;
    onRename: (task: TaskRow) => void;
    onTogglePin: (task: TaskRow, pinned: boolean) => void;
    onClearLongTerm?: (task: TaskRow) => void;
    onKeepTemporary: (task: TaskRow) => void;
    onToggleArchive: (task: TaskRow, archived: boolean) => void;
    onNewTaskInWorkspace: (task: TaskRow) => void;
    onCopyLink: (task: TaskRow) => void;
    onCopyWorkspacePath: (task: TaskRow) => void;
    onExport?: (task: TaskRow, format: ConversationExportFormat) => void;
    onRemove: (task: TaskRow) => void;
  } = $props();

  const ICON_SIZE = 14;
  const ICON_STROKE = 1.75;

  let menuElement = $state<HTMLDivElement>();
  let posX = $state(0);
  let posY = $state(0);

  const isActive = $derived(task.status === "running" || task.status === "pending");
  const isRoot = $derived(!task.owner);
  const isArchived = $derived(Boolean(task.archived_at));
  const isPinned = $derived(Boolean(task.pinned_at) && !isArchived);
  const canRecover = $derived(
    isRoot &&
      !isArchived &&
      (task.status === "failed" || task.status === "halted" || task.status === "aborted"),
  );
  const hasUnread = $derived(Boolean(task.unread));
  const hasWorkspace = $derived(Boolean(task.workspace?.trim()));
  const projectLabel = $derived(workspaceShortName(task.workspace));
  const displayTitle = $derived(taskDisplayTitle(task));
  const statusMeta = $derived(
    `${taskStatusLabel(task.status)}${hasWorkspace ? ` · ${projectLabel}` : ""}`,
  );

  const hasControlGroup = $derived(isActive || canRecover || hasUnread || canIgnore);
  const hasDangerGroup = $derived(!isActive);

  function menuItems(): HTMLButtonElement[] {
    if (!menuElement) return [];
    return Array.from(
      menuElement.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)'),
    );
  }

  $effect(() => {
    const targetX = x;
    const targetY = y;
    posX = targetX;
    posY = targetY;
    void tick().then(() => {
      if (!menuElement) return;
      posX = Math.max(8, Math.min(targetX, window.innerWidth - menuElement.offsetWidth - 8));
      posY = Math.max(8, Math.min(targetY, window.innerHeight - menuElement.offsetHeight - 8));
      menuItems()[0]?.focus();
    });
  });

  function onMenuKeyDown(event: KeyboardEvent): void {
    const items = menuItems();
    if (!items.length) return;
    const currentIndex = items.findIndex((item) => item === document.activeElement);
    if (event.key === "ArrowDown") {
      event.preventDefault();
      items[(currentIndex + 1 + items.length) % items.length]?.focus();
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      items[(currentIndex - 1 + items.length) % items.length]?.focus();
    } else if (event.key === "Home") {
      event.preventDefault();
      items[0]?.focus();
    } else if (event.key === "End") {
      event.preventDefault();
      items[items.length - 1]?.focus();
    } else if (event.key === "Escape") {
      event.preventDefault();
      onClose(true);
    }
  }
</script>

<div
  class="task-context-menu"
  role="menu"
  tabindex="-1"
  bind:this={menuElement}
  aria-label={t("app.taskActions")}
  style:left={`${posX}px`}
  style:top={`${posY}px`}
  onkeydown={onMenuKeyDown}
>
  <div class="task-menu-header" aria-hidden="true">
    <span
      class="status-dot"
      class:running={!isArchived && isActive}
      class:succeeded={!isArchived && task.status === "succeeded"}
      class:failed={!isArchived && task.status === "failed"}
      class:halted={!isArchived && task.status === "halted"}
    ></span>
    <div class="task-menu-header-text">
      <div class="task-menu-title">{displayTitle}</div>
      <div class="task-menu-meta">{statusMeta}</div>
    </div>
  </div>

  {#if hasControlGroup}
    <div class="task-menu-group" role="group">
      {#if isActive}
        <button
          type="button"
          class="task-menu-item danger"
          role="menuitem"
          onclick={() => onStop(task)}
        >
          <span class="task-menu-icon" aria-hidden="true">
            <Square size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          </span>
          <span class="task-menu-label">{t("app.stopTask")}</span>
        </button>
      {/if}
      {#if canRecover}
        <button
          type="button"
          class="task-menu-item"
          role="menuitem"
          onclick={() => onRecover(task)}
        >
          <span class="task-menu-icon" aria-hidden="true">
            <RotateCw size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          </span>
          <span class="task-menu-label">
            {task.status === "failed" ? t("app.retryTask") : t("app.resumeTask")}
          </span>
        </button>
      {/if}
      {#if hasUnread}
        <button
          type="button"
          class="task-menu-item"
          role="menuitem"
          onclick={() => onMarkRead(task)}
        >
          <span class="task-menu-icon" aria-hidden="true">
            <Check size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          </span>
          <span class="task-menu-label">{t("app.markAsRead")}</span>
        </button>
      {/if}
      {#if canIgnore}
        <button
          type="button"
          class="task-menu-item"
          role="menuitem"
          onclick={() => onIgnore(task)}
        >
          <span class="task-menu-icon" aria-hidden="true">
            <BellOff size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          </span>
          <span class="task-menu-label">{t("app.ignoreTask")}</span>
        </button>
      {/if}
    </div>
    <div class="task-menu-sep" role="separator"></div>
  {/if}

  <div class="task-menu-group" role="group">
    <button
      type="button"
      class="task-menu-item"
      role="menuitem"
      onclick={() => onRename(task)}
    >
      <span class="task-menu-icon" aria-hidden="true">
        <Pencil size={ICON_SIZE} strokeWidth={ICON_STROKE} />
      </span>
      <span class="task-menu-label">{t("app.renameConversation")}</span>
    </button>

    {#if isRoot && !isArchived}
      <button
        type="button"
        class="task-menu-item"
        role="menuitem"
        onclick={() => onTogglePin(task, !isPinned)}
      >
        <span class="task-menu-icon" aria-hidden="true">
          {#if isPinned}
            <PinOff size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          {:else}
            <Pin size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          {/if}
        </span>
        <span class="task-menu-label">
          {isPinned ? t("app.unpinConversation") : t("app.pinConversation")}
        </span>
      </button>
    {/if}

    {#if !isArchived && task.long_term && onClearLongTerm}
      <button
        type="button"
        class="task-menu-item"
        role="menuitem"
        title={task.long_term.focus || undefined}
        onclick={() => onClearLongTerm(task)}
      >
        <span class="task-menu-icon" aria-hidden="true">
          <Radar size={ICON_SIZE} strokeWidth={ICON_STROKE} />
        </span>
        <span class="task-menu-label">{t("app.clearLongTerm")}</span>
      </button>
    {/if}

    {#if task.temporary && !isArchived}
      <button
        type="button"
        class="task-menu-item"
        role="menuitem"
        title={t("app.keepHint")}
        onclick={() => onKeepTemporary(task)}
      >
        <span class="task-menu-icon" aria-hidden="true">
          <TimerOff size={ICON_SIZE} strokeWidth={ICON_STROKE} />
        </span>
        <span class="task-menu-label">{t("app.keepConversation")}</span>
      </button>
    {/if}

    {#if isRoot && !isActive}
      {#if isArchived}
        <button
          type="button"
          class="task-menu-item"
          role="menuitem"
          title={task.temporary ? t("app.keepHint") : undefined}
          onclick={() => onToggleArchive(task, false)}
        >
          <span class="task-menu-icon" aria-hidden="true">
            <RotateCcw size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          </span>
          <span class="task-menu-label">{t("app.restoreConversation")}</span>
        </button>
      {:else}
        <button
          type="button"
          class="task-menu-item"
          role="menuitem"
          onclick={() => onToggleArchive(task, true)}
        >
          <span class="task-menu-icon" aria-hidden="true">
            <Archive size={ICON_SIZE} strokeWidth={ICON_STROKE} />
          </span>
          <span class="task-menu-label">{t("app.archiveConversation")}</span>
        </button>
      {/if}
    {/if}

    {#if hasWorkspace}
      <button
        type="button"
        class="task-menu-item"
        role="menuitem"
        onclick={() => onNewTaskInWorkspace(task)}
      >
        <span class="task-menu-icon" aria-hidden="true">
          <Plus size={ICON_SIZE} strokeWidth={ICON_STROKE} />
        </span>
        <span class="task-menu-label">
          {t("app.newTaskInWorkspace", { project: projectLabel })}
        </span>
      </button>
    {/if}
  </div>

  <div class="task-menu-sep" role="separator"></div>

  <div class="task-menu-group" role="group">
    <button
      type="button"
      class="task-menu-item"
      role="menuitem"
      onclick={() => onCopyLink(task)}
    >
      <span class="task-menu-icon" aria-hidden="true">
        <Link size={ICON_SIZE} strokeWidth={ICON_STROKE} />
      </span>
      <span class="task-menu-label">{t("app.copyConversationLink")}</span>
    </button>

    {#if hasWorkspace}
      <button
        type="button"
        class="task-menu-item"
        role="menuitem"
        onclick={() => onCopyWorkspacePath(task)}
      >
        <span class="task-menu-icon" aria-hidden="true">
          <Folder size={ICON_SIZE} strokeWidth={ICON_STROKE} />
        </span>
        <span class="task-menu-label">{t("app.copyWorkspacePath")}</span>
      </button>
    {/if}

    {#if onExport}
      <button
        type="button"
        class="task-menu-item"
        role="menuitem"
        onclick={() => onExport(task, "markdown")}
      >
        <span class="task-menu-icon" aria-hidden="true">
          <Download size={ICON_SIZE} strokeWidth={ICON_STROKE} />
        </span>
        <span class="task-menu-label">{t("export.menuMarkdown")}</span>
      </button>
      <button
        type="button"
        class="task-menu-item"
        role="menuitem"
        onclick={() => onExport(task, "json")}
      >
        <span class="task-menu-icon" aria-hidden="true">
          <FileCode2 size={ICON_SIZE} strokeWidth={ICON_STROKE} />
        </span>
        <span class="task-menu-label">{t("export.menuJson")}</span>
      </button>
    {/if}
  </div>

  {#if hasDangerGroup}
    <div class="task-menu-sep" role="separator"></div>
    <div class="task-menu-group" role="group">
      <button
        type="button"
        class="task-menu-item danger"
        role="menuitem"
        onclick={() => onRemove(task)}
      >
        <span class="task-menu-icon" aria-hidden="true">
          <Trash2 size={ICON_SIZE} strokeWidth={ICON_STROKE} />
        </span>
        <span class="task-menu-label">{t("app.removeConversation")}</span>
      </button>
    </div>
  {/if}
</div>

<style>
  .task-context-menu {
    position: fixed;
    z-index: 120;
    width: 224px;
    max-width: calc(100vw - 16px);
    max-height: calc(100dvh - 16px);
    overflow-y: auto;
    padding: 5px;
    border: 1px solid var(--border-strong);
    border-radius: 10px;
    background: var(--bg-surface);
    box-shadow: var(--shadow-lg);
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .task-menu-header {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 8px 7px;
    margin-bottom: 3px;
    border-bottom: 1px solid var(--border-subtle);
    min-width: 0;
  }

  .task-menu-header-text {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .task-menu-title {
    font-size: 12px;
    font-weight: 600;
    line-height: 1.3;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .task-menu-meta {
    font-size: 11px;
    line-height: 1.25;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .task-menu-group {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .task-menu-sep {
    height: 1px;
    margin: 4px 6px;
    background: var(--border-subtle);
    flex-shrink: 0;
  }

  .task-menu-item {
    width: 100%;
    min-width: 0;
    display: flex;
    align-items: center;
    justify-content: flex-start;
    gap: 9px;
    padding: 7px 9px;
    border: 0;
    border-radius: 7px;
    background: transparent;
    color: var(--text-primary);
    font-size: 12.5px;
    font-weight: 500;
    line-height: 1.3;
    text-align: left;
    transition: background 0.1s ease, color 0.1s ease;
  }

  .task-menu-item:hover:not(:disabled),
  .task-menu-item:focus-visible {
    background: var(--bg-surface-2);
    border-color: transparent;
    color: var(--text-primary);
  }

  .task-menu-item.danger {
    color: var(--status-danger);
  }

  .task-menu-item.danger:hover:not(:disabled),
  .task-menu-item.danger:focus-visible {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .task-menu-icon {
    width: 16px;
    height: 16px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .task-menu-item:hover:not(:disabled) .task-menu-icon,
  .task-menu-item:focus-visible .task-menu-icon {
    color: var(--text-primary);
  }

  .task-menu-item.danger .task-menu-icon {
    color: currentColor;
  }

  .task-menu-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
