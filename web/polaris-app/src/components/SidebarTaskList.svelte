<script lang="ts">
  import {
    ChevronDown,
    ChevronRight,
    ChevronUp,
    Ellipsis,
    Folder,
    GitFork,
    Pin,
    Radar,
    Sparkles,
    Timer,
    Plus,
  } from "@lucide/svelte";
  import { DEFAULT_SETTINGS, type TaskRow } from "../lib/protocol/generated";
  import { t, taskStatusLabel } from "../lib/i18n";
  import {
    buildSidebarTaskSections,
    formatRelativeTime,
    taskDisplayTitle,
    workspaceShortName,
    type SidebarStatusFilter,
    type SidebarTaskEntry,
    type WorkspaceTaskGroup,
  } from "../lib/sidebar-tasks";

  let {
    tasks,
    archived = false,
    recentRows,
    groupRows = DEFAULT_SETTINGS.tuning.task_group_rows,
    query = "",
    statusFilter = null,
    selectedTaskId = null,
    selectedRootId = null,
    tasksViewActive = true,
    activeMenuTaskId = null,
    highlightedTaskId = null,
    onSelectTask,
    onOpenTaskMenu,
    onNewTaskInWorkspace,
    onClearFilter,
  }: {
    tasks: TaskRow[];
    archived?: boolean;
    recentRows?: number;
    groupRows?: number;
    query?: string;
    statusFilter?: SidebarStatusFilter | null;
    selectedTaskId?: string | null;
    selectedRootId?: string | null;
    tasksViewActive?: boolean;
    activeMenuTaskId?: string | null;
    highlightedTaskId?: string | null;
    onSelectTask: (id: string) => void;
    onOpenTaskMenu: (task: TaskRow, event: MouseEvent) => void;
    onNewTaskInWorkspace: (workspace: string) => void;
    onClearFilter?: () => void;
  } = $props();

  const unreadLabel = $props.id();
  let collapsedSections = $state<Record<string, boolean>>({});
  let expandedGroups = $state<Record<string, boolean>>({});
  let expandedSubtasks = $state<Record<string, boolean>>({});
  let nowMs = $state(Date.now());

  $effect(() => {
    const timer = window.setInterval(() => {
      nowMs = Date.now();
    }, 60_000);
    return () => window.clearInterval(timer);
  });

  const isSearching = $derived(query.trim().length > 0);
  const hasStatusFilter = $derived(!archived && statusFilter !== null);
  const isFiltering = $derived(isSearching || hasStatusFilter);
  const sections = $derived(
    buildSidebarTaskSections(tasks, query, archived, recentRows, statusFilter),
  );

  function toggleSection(key: string): void {
    collapsedSections = { ...collapsedSections, [key]: !collapsedSections[key] };
  }

  function toggleGroupMore(key: string): void {
    expandedGroups = { ...expandedGroups, [key]: !expandedGroups[key] };
  }

  function toggleSubtasks(key: string, event: MouseEvent): void {
    event.stopPropagation();
    expandedSubtasks = { ...expandedSubtasks, [key]: !expandedSubtasks[key] };
  }

  function isSubtasksOpen(key: string, entry: SidebarTaskEntry): boolean {
    if (isFiltering) return true;
    const explicit = expandedSubtasks[key];
    if (explicit !== undefined) return explicit;
    return (
      tasksViewActive &&
      Boolean(selectedTaskId) &&
      entry.children.some((child) => child.id === selectedTaskId)
    );
  }
</script>

{#snippet taskRow(entry: SidebarTaskEntry, groupKey: string)}
  {@const task = entry.task}
  {@const title = taskDisplayTitle(task)}
  {@const subKey = `${groupKey}:${task.id}`}
  {@const hasChildren = entry.children.length > 0}
  {@const subOpen = hasChildren && isSubtasksOpen(subKey, entry)}
  {@const isExactSelected = tasksViewActive && selectedTaskId === task.id}
  {@const isChildSelected =
    tasksViewActive &&
    !isExactSelected &&
    selectedRootId === task.id &&
    hasChildren}
  {@const timeText = formatRelativeTime(task.archived_at ?? task.updated_at, nowMs)}
  {@const longTermLabel = !archived && task.long_term
    ? (task.long_term.focus.trim()
      ? t("sidebar.longTermTooltip", { focus: task.long_term.focus.trim() })
      : t("sidebar.longTermBadge"))
    : ""}
  {@const tooltip = `${title}\n${taskStatusLabel(task.status)} · ${workspaceShortName(task.workspace)}${task.autonomous ? ` · ${t("autonomous.sidebar.badge")}` : ""}${longTermLabel ? `\n${longTermLabel}` : ""}`}

  <div class="task-tree-entry" role="listitem">
    <div
      class="task-row"
      class:menu-open={activeMenuTaskId === task.id}
      class:has-selected-child={isChildSelected}
    >
      <button
        type="button"
        class="task-item"
        class:selected={isExactSelected}
        class:keyboard-active={highlightedTaskId === task.id}
        data-sidebar-task-id={task.id}
        class:unread={entry.unread}
        aria-describedby={entry.unread ? unreadLabel : undefined}
        class:child-selected={isChildSelected}
        title={tooltip}
        onclick={() => onSelectTask(task.id)}
        oncontextmenu={(event) => onOpenTaskMenu(task, event)}
      >
        <span
          class="status-dot"
          class:running={!archived && (task.status === "running" || task.status === "pending")}
          class:succeeded={!archived && task.status === "succeeded"}
          class:failed={!archived && task.status === "failed"}
          class:halted={!archived && task.status === "halted"}
        ></span>
        <span class="task-item-title"><span>{title}</span></span>
        {#if !archived && task.pinned_at}<span class="pinned-mark" title={t("sidebar.pinnedBadge")} aria-label={t("sidebar.pinnedBadge")}><Pin size={11} strokeWidth={1.8} /></span>{/if}
        {#if !archived && task.long_term}<span class="long-term-mark" title={longTermLabel} aria-label={longTermLabel}><Radar size={11} strokeWidth={1.8} /></span>{/if}
        {#if task.autonomous}<span class="autonomous-mark" title={t("autonomous.sidebar.badge")} aria-label={t("autonomous.sidebar.badge")}><Sparkles size={11} /></span>{/if}
        {#if task.temporary && !archived}<Timer size={12} aria-label={t("app.temporaryTask")} />{/if}
      </button>

      <div class="task-row-trailing">
        {#if hasChildren}
          <button
            type="button"
            class="subtask-toggle"
            aria-label={subOpen ? t("sidebar.toggleSubtasksCollapse", { count: entry.children.length }) : t("sidebar.toggleSubtasksExpand", { count: entry.children.length })}
            aria-expanded={subOpen}
            title={subOpen ? t("sidebar.toggleSubtasksCollapse", { count: entry.children.length }) : t("sidebar.toggleSubtasksExpand", { count: entry.children.length })}
            onclick={(event) => toggleSubtasks(subKey, event)}
          >
            <GitFork size={11} />
            <span class="tabular">{entry.children.length}</span>
          </button>
        {/if}
        {#if timeText}
          <span class="task-row-time tabular" aria-hidden="true">{timeText}</span>
        {/if}
        <button
          class="icon-btn task-actions"
          type="button"
          aria-label={t("sidebar.taskActionsFor", { title })}
          aria-haspopup="menu"
          aria-expanded={activeMenuTaskId === task.id}
          onclick={(event) => onOpenTaskMenu(task, event)}
          oncontextmenu={(event) => onOpenTaskMenu(task, event)}
        >
          <Ellipsis size={15} />
        </button>
      </div>
    </div>

    {#if subOpen}
      <div class="subtask-rail" role="list" aria-label={t("sidebar.subtasksOf", { title })}>
        {#each entry.children as child (child.id)}
          {@const childTitle = taskDisplayTitle(child)}
          {@const childSelected = tasksViewActive && selectedTaskId === child.id}
          <div class="subtask-row" role="listitem">
            <button
              type="button"
              class="subtask-item"
              class:selected={childSelected}
              class:unread={!!child.unread}
              aria-describedby={child.unread ? unreadLabel : undefined}
              title={`${childTitle}\n${taskStatusLabel(child.status)}`}
              onclick={() => onSelectTask(child.id)}
              oncontextmenu={(event) => onOpenTaskMenu(child, event)}
            >
              <span
                class="status-dot"
                class:running={child.status === "running" || child.status === "pending"}
                class:succeeded={child.status === "succeeded"}
                class:failed={child.status === "failed"}
                class:halted={child.status === "halted"}
              ></span>
              <span class="subtask-title">{childTitle}</span>
            </button>
          </div>
        {/each}
      </div>
    {/if}
  </div>
{/snippet}

{#snippet moreButton(groupKey: string, expanded: boolean, hiddenCount: number)}
  <button
    type="button"
    class="group-more-btn"
    aria-expanded={expanded}
    aria-label={expanded ? t("sidebar.collapse") : t("sidebar.expandMore", { count: hiddenCount })}
    title={expanded ? t("sidebar.collapse") : t("sidebar.expandMore", { count: hiddenCount })}
    onclick={() => toggleGroupMore(groupKey)}
  >
    {#if expanded}
      <ChevronUp size={13} />
    {:else}
      <ChevronDown size={12} />
      <span class="tabular">+{hiddenCount}</span>
    {/if}
  </button>
{/snippet}

{#snippet workspaceGroup(group: WorkspaceTaskGroup)}
  {@const key = `ws:${group.workspace}`}
  {@const collapsed = !isFiltering && Boolean(collapsedSections[key])}
  {@const expanded = isFiltering || Boolean(expandedGroups[key])}
  {@const visible = expanded ? group.items : group.items.slice(0, groupRows)}
  {@const hiddenCount = group.items.length - visible.length}

  <div class="project-group" data-workspace={group.workspace}>
    <div class="project-head">
      <button
        type="button"
        class="project-toggle"
        aria-expanded={!collapsed}
        title={group.workspace}
        onclick={() => toggleSection(key)}
      >
        <span class="project-chevron" aria-hidden="true">
          {#if collapsed}
            <ChevronRight size={12} />
          {:else}
            <ChevronDown size={12} />
          {/if}
        </span>
        <span class="project-folder" aria-hidden="true"><Folder size={13} /></span>
        <span class="project-name">{group.label}</span>
        {#if group.runningCount > 0}
          <span class="project-count is-running tabular">{group.runningCount}</span>
        {:else}
          <span class="project-count tabular">{group.items.length}</span>
        {/if}
      </button>
      <button
        type="button"
        class="icon-btn project-new-btn"
        aria-label={t("sidebar.newTaskIn", { project: group.label })}
        title={t("sidebar.newTaskIn", { project: group.label })}
        onclick={() => onNewTaskInWorkspace(group.workspace)}
      >
        <Plus size={13} />
      </button>
    </div>

    {#if !collapsed}
      <div class="project-items" role="list" aria-label={t("sidebar.projectTasksOf", { project: group.label })}>
        {#each visible as entry (entry.task.id)}
          {@render taskRow(entry, key)}
        {/each}
        {#if !isFiltering && group.items.length > groupRows}
          {@render moreButton(key, expanded, hiddenCount)}
        {/if}
      </div>
    {/if}
  </div>
{/snippet}

<span hidden id={unreadLabel}>{t("sidebar.unread")}</span>
<div class="sidebar-tasks" aria-label={t("sidebar.tasksLabel")}>
  {#if sections.matchedRootCount === 0}
    {#if isFiltering || archived}
      <div class="sidebar-empty" data-sidebar-empty>
        <p class="sidebar-empty-text">
          {t(
            archived
              ? (isSearching ? "sidebar.empty" : "sidebar.archiveEmpty")
              : hasStatusFilter
                ? "sidebar.filter.empty"
                : "sidebar.empty",
          )}
        </p>
        {#if hasStatusFilter && onClearFilter}
          <button
            type="button"
            class="sm ghost sidebar-clear-filter-btn"
            onclick={() => onClearFilter()}
          >
            {t("sidebar.clearFilter")}
          </button>
        {/if}
      </div>
    {/if}
  {:else if archived}
    <div class="major-list" data-section="archive" role="list" aria-label={t("app.nav.archive")}>
      {#each sections.all as entry (entry.task.id)}
        {@render taskRow(entry, "archive")}
      {/each}
    </div>
  {:else}
    {#if sections.pinned.length > 0}
      {@const pinnedCollapsed = !isFiltering && Boolean(collapsedSections["sec:pinned"])}
      <section class="major-section" data-section="pinned" aria-label={t("sidebar.pinnedLabel")}>
        <button
          type="button"
          class="major-header"
          aria-expanded={!pinnedCollapsed}
          onclick={() => toggleSection("sec:pinned")}
        >
          <span class="major-chevron" aria-hidden="true">
            {#if pinnedCollapsed}
              <ChevronRight size={11} />
            {:else}
              <ChevronDown size={11} />
            {/if}
          </span>
          <span class="major-title">{t("sidebar.pinned")}</span>
          <span class="major-line" aria-hidden="true"></span>
          <span class="major-count tabular">{sections.pinned.length}</span>
        </button>

        {#if !pinnedCollapsed}
          <div class="major-list" role="list" aria-label={t("sidebar.pinned")}>
            {#each sections.pinned as entry (entry.task.id)}
              {@render taskRow(entry, "pinned")}
            {/each}
          </div>
        {/if}
      </section>
    {/if}

    {@const recentCollapsed = !isFiltering && Boolean(collapsedSections["sec:recent"])}
    <section class="major-section" data-section="recent" aria-label={t("sidebar.recentLabel")}>
      <button
        type="button"
        class="major-header"
        aria-expanded={!recentCollapsed}
        onclick={() => toggleSection("sec:recent")}
      >
        <span class="major-chevron" aria-hidden="true">
          {#if recentCollapsed}
            <ChevronRight size={11} />
          {:else}
            <ChevronDown size={11} />
          {/if}
        </span>
        <span class="major-title">{t("sidebar.recent")}</span>
        <span class="major-line" aria-hidden="true"></span>
      </button>

      {#if !recentCollapsed}
        <div class="major-list" role="list" aria-label={t("sidebar.recent")}>
          {#each sections.recent as entry, idx (entry.task.id)}
            {#if idx === sections.recentFocusBoundary}
              <div class="focus-recent-split" aria-hidden="true"></div>
            {/if}
            {@render taskRow(entry, "recent")}
          {/each}
        </div>
      {/if}
    </section>

    {@const projectsCollapsed = !isFiltering && Boolean(collapsedSections["sec:projects"])}
    <section class="major-section" data-section="projects" aria-label={t("sidebar.projectsLabel")}>
      <button
        type="button"
        class="major-header"
        aria-expanded={!projectsCollapsed}
        onclick={() => toggleSection("sec:projects")}
      >
        <span class="major-chevron" aria-hidden="true">
          {#if projectsCollapsed}
            <ChevronRight size={11} />
          {:else}
            <ChevronDown size={11} />
          {/if}
        </span>
        <span class="major-title">{t("sidebar.projects")}</span>
        <span class="major-line" aria-hidden="true"></span>
        <span class="major-count tabular">{sections.projects.length}</span>
      </button>

      {#if !projectsCollapsed}
        <div class="projects-stack">
          {#each sections.projects as group (group.workspace)}
            {@render workspaceGroup(group)}
          {/each}
        </div>
      {/if}
    </section>

    {@const allCollapsed = !isFiltering && Boolean(collapsedSections["sec:all"])}
    {@const allExpanded = isFiltering || Boolean(expandedGroups["sec:all"])}
    {@const allVisible = allExpanded
      ? sections.all
      : sections.all.slice(0, groupRows)}
    {@const allHidden = sections.all.length - allVisible.length}
    <section class="major-section" data-section="all" aria-label={t("sidebar.allLabel")}>
      <button
        type="button"
        class="major-header"
        aria-expanded={!allCollapsed}
        onclick={() => toggleSection("sec:all")}
      >
        <span class="major-chevron" aria-hidden="true">
          {#if allCollapsed}
            <ChevronRight size={11} />
          {:else}
            <ChevronDown size={11} />
          {/if}
        </span>
        <span class="major-title">{t("sidebar.all")}</span>
        <span class="major-line" aria-hidden="true"></span>
        <span class="major-count tabular">{sections.all.length}</span>
      </button>

      {#if !allCollapsed}
        <div class="major-list" role="list" aria-label={t("sidebar.all")}>
          {#each allVisible as entry (entry.task.id)}
            {@render taskRow(entry, "all")}
          {/each}
          {#if !isFiltering && sections.all.length > groupRows}
            {@render moreButton("sec:all", allExpanded, allHidden)}
          {/if}
        </div>
      {/if}
    </section>
  {/if}
</div>

<style>
  .major-section + .major-section {
    margin-top: 14px;
    padding-top: 11px;
    border-top: 1px solid color-mix(in srgb, var(--border) 72%, transparent);
  }

  .major-header {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 2px 6px 5px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: color-mix(in srgb, var(--text-muted) 78%, transparent);
    font-size: 11.5px;
    font-weight: 520;
    letter-spacing: 0.08em;
    justify-content: flex-start;
  }

  .major-header:hover:not(:disabled) {
    background: transparent;
    border-color: transparent;
    color: var(--text-muted);
  }

  .major-chevron {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    opacity: 0.78;
  }

  .major-title {
    flex-shrink: 0;
  }

  .major-line {
    flex: 1;
    height: 1px;
    background: color-mix(in srgb, var(--border) 50%, transparent);
  }

  .major-count {
    font-size: 11px;
    letter-spacing: 0;
    opacity: 0.72;
    flex-shrink: 0;
  }

  .major-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .focus-recent-split {
    margin: 4px 10px;
    height: 1px;
    background: linear-gradient(
      to right,
      color-mix(in srgb, var(--border) 75%, transparent),
      transparent 88%
    );
  }

  .projects-stack {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin-top: 3px;
  }

  .project-group {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .project-head {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 2px 4px 2px 6px;
    border-radius: 8px;
    background: color-mix(in srgb, var(--bg-surface) 60%, transparent);
    border: 1px solid color-mix(in srgb, var(--border-subtle) 85%, transparent);
    transition: background 0.14s ease, border-color 0.14s ease;
  }

  .project-head:hover {
    background: var(--bg-surface);
    border-color: var(--border);
  }

  .project-toggle {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    justify-content: flex-start;
    gap: 6px;
    padding: 4px 2px;
    border: 0;
    background: transparent;
    color: var(--text-primary);
    font-size: 12.5px;
    font-weight: 560;
    text-align: left;
  }

  .project-toggle:hover:not(:disabled) {
    background: transparent;
    border-color: transparent;
  }

  .project-chevron,
  .project-folder {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .project-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .project-count {
    font-size: 11px;
    font-weight: 500;
    color: var(--text-muted);
    flex-shrink: 0;
    margin-left: 2px;
  }

  .project-count.is-running {
    padding: 0 5px;
    border-radius: var(--radius-pill);
    background: var(--status-running-soft);
    color: var(--status-running);
    font-weight: 600;
  }

  .project-new-btn {
    width: 24px;
    height: 24px;
    flex-shrink: 0;
    opacity: 0;
    transition: opacity 0.14s ease;
  }

  .project-head:hover .project-new-btn,
  .project-head:focus-within .project-new-btn {
    opacity: 1;
  }

  @media (hover: none) {
    .project-new-btn {
      opacity: 1;
    }
  }

  .project-items {
    padding-left: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  /* Task row layout with hover time <-> menu swap */
  .task-tree-entry {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .task-row {
    position: relative;
    display: flex;
    align-items: center;
    border-radius: 9px;
    min-width: 0;
  }

  .task-row :global(.task-item) {
    flex: 1;
    min-width: 0;
    padding-right: 48px;
  }

  .task-row:has(.subtask-toggle) :global(.task-item) {
    padding-right: 84px;
  }

  .task-row :global(.task-item.child-selected) {
    background: color-mix(in srgb, var(--bg-surface) 75%, transparent);
    border-color: var(--border-subtle);
  }

  .pinned-mark {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    color: var(--text-muted);
    opacity: 0.85;
  }

  .long-term-mark {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    color: var(--accent, var(--status-director));
    opacity: 0.85;
  }

  .autonomous-mark {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    color: var(--status-director);
    opacity: 0.78;
  }

  .task-row-trailing {
    position: absolute;
    inset-inline-end: 5px;
    top: 50%;
    transform: translateY(-50%);
    display: inline-flex;
    align-items: center;
    gap: 4px;
    pointer-events: none;
  }

  .task-row-trailing > button {
    pointer-events: auto;
  }

  .subtask-toggle {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    padding: 1px 5px;
    border-radius: 5px;
    border: 1px solid var(--border);
    background: var(--bg-input);
    color: var(--text-muted);
    font-size: 11px;
    line-height: 1.35;
  }

  .subtask-toggle:hover:not(:disabled) {
    color: var(--text-primary);
    background: var(--bg-surface-2);
    border-color: var(--border-strong);
  }

  .task-row-time {
    font-size: 11px;
    color: var(--text-muted);
    padding-right: 4px;
    user-select: none;
  }

  button.task-actions {
    width: 26px;
    height: 26px;
    display: none;
  }

  .task-row:hover .task-row-time,
  .task-row:focus-within .task-row-time,
  .task-row.menu-open .task-row-time {
    display: none;
  }

  .task-row:hover .task-actions,
  .task-row:focus-within .task-actions,
  .task-row.menu-open .task-actions {
    display: inline-flex;
  }

  @media (hover: none) {
    .task-row-time {
      display: none;
    }
    button.task-actions {
      display: inline-flex;
    }
  }

  /* Subtask tree rail */
  .subtask-rail {
    position: relative;
    margin: 2px 0 4px 15px;
    padding-left: 10px;
    border-left: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .subtask-row {
    position: relative;
    min-width: 0;
  }

  .subtask-row::before {
    content: "";
    position: absolute;
    left: -10px;
    top: 50%;
    width: 8px;
    height: 1px;
    background: var(--border);
  }

  .subtask-item {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: flex-start;
    gap: 7px;
    padding: 5px 8px;
    border-radius: 7px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-secondary);
    font-size: 12px;
    text-align: left;
    min-width: 0;
  }

  .subtask-item:hover:not(:disabled) {
    background: var(--bg-surface);
    border-color: var(--border-subtle);
    color: var(--text-primary);
  }

  .subtask-item.selected {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
    font-weight: 540;
  }

  .subtask-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .unread .task-item-title,
  .unread .subtask-title {
    color: var(--link-color);
    font-weight: 650;
  }

  /* Inline expand/collapse button for capped groups */
  .group-more-btn {
    width: 100%;
    justify-content: center;
    gap: 4px;
    padding: 5px 8px;
    margin-top: 1px;
    border: 0;
    border-radius: 7px;
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
    font-weight: 500;
  }

  .group-more-btn:hover:not(:disabled) {
    background: var(--bg-surface);
    border-color: transparent;
    color: var(--text-primary);
  }

  .sidebar-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    padding: 18px 10px;
    text-align: center;
  }

  .sidebar-empty-text {
    margin: 0;
    font-size: 12px;
    color: var(--text-muted);
    line-height: 1.45;
  }

  .sidebar-clear-filter-btn {
    font-size: 11.5px;
    padding: 4px 10px;
    border-radius: var(--radius-pill);
  }
</style>
