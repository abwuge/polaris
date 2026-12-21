<script lang="ts">
  import { onDestroy, tick } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import {
    Check,
    Play,
    Pencil,
    Search,
    Plus,
    ExternalLink,
    ChevronDown,
    ChevronRight,
    ChevronsUpDown,
    ChevronsDownUp,
    FileText,
    PanelLeftOpen,
    X,
    Copy,
    ClipboardList,
    Undo2,
  } from "@lucide/svelte";
  import { DEFAULT_SETTINGS, type ProjectTodo } from "../lib/protocol/generated";
  import type { Session, TodoDraft } from "../lib/session.svelte";
  import { copyPlainText } from "../lib/conversation-link";
  import {
    COLLAPSE_HEIGHT_TOLERANCE_PX,
    COLLAPSE_MAX_HEIGHT_PX,
    countTodoAttributes,
    filterAndSortTodos,
    filterTodosByQuery,
    formatTodoChecklistMarkdown,
    formatTodoMarkdown,
    hasTodoDescription,
    shouldCollapseTodoDescription,
    type TodoAttrFilter,
    type TodoSortOrder,
  } from "../lib/project-todos";
  import { t, tDynamic } from "../lib/i18n";
  import Markdown from "./Markdown.svelte";
  import WorkspacePicker from "./WorkspacePicker.svelte";

  interface UndoState {
    todo: ProjectTodo;
    previousClosed: boolean;
    workspace: string;
  }

  let {
    session,
    onOpen,
    onRun,
    sidebarCollapsed = false,
    shortcutMod = "⌘",
    onExpandSidebar,
  }: {
    session: Session;
    onOpen: (task: string, message: string | null) => void;
    onRun: (todo: ProjectTodo) => void;
    sidebarCollapsed?: boolean;
    shortcutMod?: string;
    onExpandSidebar?: () => void;
  } = $props();

  const workspace = $derived(session.projectWorkspace);
  const draft = $derived(workspace ? session.todoDraft(workspace) : null);

  const list = $derived(session.todoList?.workspace === workspace ? session.todoList : null);
  const todos = $derived(list?.todos ?? []);
  let tab = $state<"open" | "closed">("open");
  let disposed = false;
  let query = $state("");
  let attrFilter = $state<TodoAttrFilter>("all");
  let sort = $state<TodoSortOrder>("default");
  let closedPages = $state(1);
  let descTab = $state<"edit" | "preview">("edit");
  const closedLimit = $derived(closedPages * (session.settings ?? DEFAULT_SETTINGS).tuning.closed_todos_page);

  const expandedOpenIds = new SvelteSet<string>();
  const expandedClosedIds = new SvelteSet<string>();
  const overflowOpenIds = new SvelteSet<string>();

  let formEl = $state<HTMLFormElement | null>(null);
  let titleInputEl = $state<HTMLInputElement | null>(null);
  let searchInputEl = $state<HTMLInputElement | null>(null);

  let copiedTodoId = $state<string | null>(null);
  let copiedList = $state(false);
  let undoState = $state<UndoState | null>(null);
  let copyTodoTimer: ReturnType<typeof setTimeout> | null = null;
  let copyListTimer: ReturnType<typeof setTimeout> | null = null;
  let undoTimer: ReturnType<typeof setTimeout> | null = null;

  const busy = $derived(draft?.busy ?? false);
  const visibleError = $derived(draft?.error || list?.error || "");

  const openTodos = $derived(todos.filter((item) => !item.closed));
  const closedTodos = $derived(todos.filter((item) => item.closed));
  const baseTodos = $derived(tab === "open" ? openTodos : closedTodos);

  const queryMatchedTodos = $derived(filterTodosByQuery(baseTodos, query));
  const attrCounts = $derived(countTodoAttributes(queryMatchedTodos));
  const filteredTodos = $derived(
    filterAndSortTodos(baseTodos, { query, attrFilter, sort }),
  );
  const visibleTodos = $derived(
    tab === "closed" ? filteredTodos.slice(0, closedLimit) : filteredTodos,
  );
  const hasActiveFilters = $derived(query.trim().length > 0 || attrFilter !== "all");

  function isOpenTodoCollapsible(todo: ProjectTodo): boolean {
    return shouldCollapseTodoDescription(todo.description) || overflowOpenIds.has(todo.id);
  }

  const batchToggleIds = $derived(
    tab === "open"
      ? visibleTodos.filter((todo) => isOpenTodoCollapsible(todo)).map((todo) => todo.id)
      : visibleTodos.filter((todo) => hasTodoDescription(todo)).map((todo) => todo.id),
  );

  const allBatchExpanded = $derived(
    batchToggleIds.length > 0 &&
      batchToggleIds.every((id) =>
        tab === "open" ? expandedOpenIds.has(id) : expandedClosedIds.has(id),
      ),
  );

  function clearUndo(): void {
    if (undoTimer !== null) {
      clearTimeout(undoTimer);
      undoTimer = null;
    }
    undoState = null;
  }

  function showUndo(todo: ProjectTodo, previousClosed: boolean, targetWorkspace: string): void {
    clearUndo();
    undoState = { todo, previousClosed, workspace: targetWorkspace };
    undoTimer = setTimeout(() => {
      undoTimer = null;
      undoState = null;
    }, 6000);
  }

  function clearCopyFeedback(): void {
    if (copyTodoTimer !== null) {
      clearTimeout(copyTodoTimer);
      copyTodoTimer = null;
    }
    if (copyListTimer !== null) {
      clearTimeout(copyListTimer);
      copyListTimer = null;
    }
    copiedTodoId = null;
    copiedList = false;
  }

  onDestroy(() => {
    disposed = true;
    clearUndo();
    clearCopyFeedback();
  });

  $effect(() => {
    draft;
    session.connectionProfileId;
    closedPages = 1;
    descTab = "edit";
    expandedOpenIds.clear();
    expandedClosedIds.clear();
    overflowOpenIds.clear();
    clearUndo();
    clearCopyFeedback();
  });

  $effect(() => {
    if (!session.connected) {
      clearUndo();
      clearCopyFeedback();
    }
  });

  $effect(() => {
    query;
    attrFilter;
    sort;
    closedPages = 1;
  });

  $effect(() => {
    if (!draft?.showDescription) descTab = "edit";
  });

  function trackDescriptionOverflow(
    node: HTMLElement,
    params: { id: string; text: string },
  ) {
    let currentId = params.id;

    const measure = () => {
      const overflows = node.scrollHeight > COLLAPSE_MAX_HEIGHT_PX + COLLAPSE_HEIGHT_TOLERANCE_PX;
      if (overflows) {
        if (!overflowOpenIds.has(currentId)) overflowOpenIds.add(currentId);
      } else if (overflowOpenIds.has(currentId)) {
        overflowOpenIds.delete(currentId);
      }
    };

    measure();
    let frame = requestAnimationFrame(measure);
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(measure) : null;
    observer?.observe(node);

    return {
      update(next: { id: string; text: string }) {
        if (next.id !== currentId) {
          overflowOpenIds.delete(currentId);
          currentId = next.id;
        }
        cancelAnimationFrame(frame);
        frame = requestAnimationFrame(measure);
      },
      destroy() {
        cancelAnimationFrame(frame);
        observer?.disconnect();
        overflowOpenIds.delete(currentId);
      },
    };
  }

  function toggleOpenExpanded(id: string): void {
    if (expandedOpenIds.has(id)) expandedOpenIds.delete(id);
    else expandedOpenIds.add(id);
  }

  function toggleClosedExpanded(id: string): void {
    if (expandedClosedIds.has(id)) expandedClosedIds.delete(id);
    else expandedClosedIds.add(id);
  }

  function toggleExpandAll(): void {
    const targetSet = tab === "open" ? expandedOpenIds : expandedClosedIds;
    if (allBatchExpanded) {
      for (const id of batchToggleIds) targetSet.delete(id);
    } else {
      for (const id of batchToggleIds) targetSet.add(id);
    }
  }

  function clearFilters(): void {
    query = "";
    attrFilter = "all";
  }

  async function beginEdit(todo: ProjectTodo): Promise<void> {
    if (!draft) return;
    draft.startEdit(todo);
    descTab = "edit";
    await tick();
    formEl?.scrollIntoView({ behavior: "smooth", block: "nearest" });
    titleInputEl?.focus({ preventScroll: true });
  }

  function cancelEdit(): void {
    if (!draft) return;
    draft.reset();
    descTab = "edit";
  }

  async function copyTodo(todo: ProjectTodo): Promise<void> {
    try {
      await copyPlainText(formatTodoMarkdown(todo));
      if (disposed) return;
      if (copyTodoTimer !== null) clearTimeout(copyTodoTimer);
      copiedTodoId = todo.id;
      copyTodoTimer = setTimeout(() => {
        copyTodoTimer = null;
        copiedTodoId = null;
      }, 1800);
    } catch (cause) {
      if (draft) draft.error = String(cause);
    }
  }

  async function copyChecklist(): Promise<void> {
    if (!visibleTodos.length) return;
    try {
      await copyPlainText(formatTodoChecklistMarkdown(visibleTodos));
      if (disposed) return;
      if (copyListTimer !== null) clearTimeout(copyListTimer);
      copiedList = true;
      copyListTimer = setTimeout(() => {
        copyListTimer = null;
        copiedList = false;
      }, 1800);
    } catch (cause) {
      if (draft) draft.error = String(cause);
    }
  }

  // The draft belongs to the workspace, so an in-flight save can outlive
  // this panel. Refresh the shared list only for the still-active workspace.
  async function change(write: (target: TodoDraft) => Promise<void>): Promise<void> {
    const target = draft;
    if (!target || target.busy) return;
    const path = workspace;
    const profile = session.connectionProfileId;
    target.busy = true;
    target.error = "";
    try {
      await write(target);
      if (session.connectionProfileId === profile) await session.refreshTodos(path);
    } catch (cause) {
      target.error = String(cause);
    } finally {
      target.busy = false;
    }
  }

  function save(): Promise<void> {
    return change(async (target) => {
      const { title, description, editing } = target;
      if (!title.trim()) return;
      if (editing) {
        await session.request({ type: "update_project_todo", ...editing, title, description });
        if (undoState?.todo.id === editing.id) clearUndo();
      } else {
        // Identical retries have to keep their original id after a remount.
        if (target.submission?.title !== title || target.submission.description !== description) {
          target.submission = { id: crypto.randomUUID(), workspace, title, description, source: null, closed: false };
        }
        await session.request({ type: "create_project_todo", todo: target.submission });
        target.submission = null;
        if (!disposed && draft === target) tab = "open";
      }
      if (target.editing === editing && target.title === title && target.description === description) {
        target.reset();
        if (!disposed && draft === target) descTab = "edit";
      }
    });
  }

  function toggleClosed(todo: ProjectTodo): Promise<void> {
    const previousClosed = todo.closed;
    const snapshot: ProjectTodo = { ...todo, closed: previousClosed };
    const targetWorkspace = workspace;
    const targetProfile = session.connectionProfileId;
    return change(async (target) => {
      const { id, title, description } = snapshot;
      const closed = !previousClosed;
      await session.request({ type: "update_project_todo", id, title, description, closed });
      if (!disposed && workspace === targetWorkspace && session.connectionProfileId === targetProfile) {
        showUndo(snapshot, previousClosed, targetWorkspace);
      }
      if (target.editing?.id !== id) return;
      if (target.title === title && target.description === description) {
        target.reset();
        if (!disposed && draft === target) descTab = "edit";
      } else {
        target.editing = { id, closed };
      }
    });
  }

  function performUndo(): Promise<void> {
    const pending = undoState;
    if (!pending || !draft || draft.busy) return Promise.resolve();
    clearUndo();
    return change(async (target) => {
      const { id, title, description } = pending.todo;
      const closed = pending.previousClosed;
      await session.request({ type: "update_project_todo", id, title, description, closed });
      if (target.editing?.id !== id) return;
      if (target.title === title && target.description === description) {
        target.reset();
        if (!disposed && draft === target) descTab = "edit";
      } else {
        target.editing = { id, closed };
      }
    });
  }

  function isImeComposing(event: KeyboardEvent): boolean {
    return event.isComposing || event.keyCode === 229;
  }

  function isEditableTarget(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    const tag = target.tagName;
    return (
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      target.isContentEditable ||
      target.closest("[contenteditable='true']") !== null
    );
  }

  function hasOpenModal(): boolean {
    return Boolean(document.querySelector("dialog[open], [role='dialog'][aria-modal='true']"));
  }

  function handleDescriptionKeydown(event: KeyboardEvent): void {
    if (isImeComposing(event)) return;
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
      event.preventDefault();
      if (!busy && draft?.title.trim()) void save();
    }
  }

  function handleSearchKeydown(event: KeyboardEvent): void {
    if (isImeComposing(event)) return;
    if (event.key === "Escape" && query) {
      event.preventDefault();
      event.stopPropagation();
      query = "";
    }
  }

  function handleWindowKeydown(event: KeyboardEvent): void {
    if (event.defaultPrevented || isImeComposing(event)) return;
    if (!workspace || !session.connected || !draft || hasOpenModal()) return;

    if (event.key === "Escape" && !event.metaKey && !event.ctrlKey && !event.altKey) {
      if (draft.editing !== null) {
        event.preventDefault();
        cancelEdit();
      }
      return;
    }

    if (event.metaKey || event.ctrlKey || event.altKey) return;
    if (isEditableTarget(event.target)) return;

    if (event.key === "/") {
      if (searchInputEl) {
        event.preventDefault();
        searchInputEl.focus();
        searchInputEl.select();
      }
      return;
    }

    if (!event.shiftKey && event.key.toLowerCase() === "n") {
      if (titleInputEl) {
        event.preventDefault();
        formEl?.scrollIntoView({ behavior: "smooth", block: "nearest" });
        titleInputEl.focus({ preventScroll: true });
      }
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<section class="todo-studio" aria-label={t("todos.title")}>
  <header class="todo-header">
    <div class="todo-header-left">
      {#if sidebarCollapsed && onExpandSidebar}
        <button
          type="button"
          class="icon-btn desktop-sidebar-expand-btn"
          aria-label={t("sidebar.expandRail", { shortcut: `${shortcutMod}B` })}
          title={t("sidebar.expandRail", { shortcut: `${shortcutMod}B` })}
          onclick={onExpandSidebar}
        >
          <PanelLeftOpen size={15} />
        </button>
      {/if}
      <h1>{t("todos.title")}</h1>
      <WorkspacePicker
        {session}
        current={workspace}
        onChoose={(path) => {
          session.chooseProjectWorkspace(path);
        }}
      />
    </div>

    <div class="segmented" role="tablist" aria-label={t("todos.statusFilter")}>
      <button
        type="button"
        role="tab"
        class:active={tab === "open"}
        aria-selected={tab === "open"}
        onclick={() => {
          tab = "open";
        }}
      >
        {t("todos.open")}
        <span class="tab-num tabular">{openTodos.length}</span>
      </button>
      <button
        type="button"
        role="tab"
        class:active={tab === "closed"}
        aria-selected={tab === "closed"}
        onclick={() => {
          tab = "closed";
          closedPages = 1;
        }}
      >
        {t("todos.closed")}
        <span class="tab-num tabular">{closedTodos.length}</span>
      </button>
    </div>
  </header>

  <div class="todo-scroll">
    <div class="todo-container">
      {#if visibleError}
        <div class="todo-error" role="alert">{tDynamic(visibleError)}</div>
      {/if}

      {#if undoState && undoState.workspace === workspace}
        <div class="todo-undo-bar" aria-live="polite" data-todo-undo>
          <span class="todo-undo-text">
            {undoState.previousClosed
              ? t("todos.undoReopenedMessage", { title: undoState.todo.title })
              : t("todos.undoClosedMessage", { title: undoState.todo.title })}
          </span>
          <div class="todo-undo-actions">
            <button
              type="button"
              class="sm undo-action-btn"
              disabled={busy}
              onclick={() => void performUndo()}
            >
              <Undo2 size={13} />
              <span>{t("todos.undo")}</span>
            </button>
            <button
              type="button"
              class="icon-btn todo-icon-btn"
              aria-label={t("todos.dismissUndo")}
              title={t("todos.dismissUndo")}
              onclick={clearUndo}
            >
              <X size={13} />
            </button>
          </div>
        </div>
      {/if}

      {#if !workspace || !session.connected || !draft}
        <div class="todo-empty">
          {session.connected ? t("todos.selectDir") : t("todos.connectHint")}
        </div>
      {:else}
        <form
          bind:this={formEl}
          class="quick-add"
          class:is-editing={draft.editing !== null}
          onsubmit={(event) => {
            event.preventDefault();
            void save();
          }}
        >
          <div class="quick-add-row">
            <input
              bind:this={titleInputEl}
              aria-label={t("todos.titleLabel")}
              placeholder={draft.editing ? t("todos.editPlaceholder") : t("todos.addPlaceholder")}
              bind:value={draft.title}
              maxlength="120"
              required
            />
            <button
              type="button"
              class="icon-btn desc-toggle-btn"
              class:active={draft.showDescription}
              aria-label={draft.showDescription ? t("todos.hideDescription") : t("todos.addDescription")}
              aria-pressed={draft.showDescription}
              title={draft.showDescription ? t("todos.hideDescription") : t("todos.addDescription")}
              onclick={() => (draft.showDescription = !draft.showDescription)}
            >
              <FileText size={14} />
            </button>
            {#if draft.editing}
              <button type="button" class="sm ghost" onclick={cancelEdit}>{t("todos.cancelEdit")}</button>
            {/if}
            <button
              class="primary sm"
              type="submit"
              aria-label={draft.editing ? t("todos.saveChanges") : t("todos.recordTodo")}
              disabled={busy || !draft.title.trim()}
            >
              <Plus size={13} />
              <span>{draft.editing ? t("common.save") : t("common.add")}</span>
            </button>
          </div>
          {#if draft.showDescription}
            <div class="quick-add-desc">
              <div class="desc-editor-bar">
                <div class="desc-mode-tabs" role="tablist" aria-label={t("todos.descriptionMode")}>
                  <button
                    type="button"
                    role="tab"
                    class="desc-mode-tab"
                    class:active={descTab === "edit"}
                    aria-selected={descTab === "edit"}
                    onclick={() => (descTab = "edit")}
                  >
                    {t("todos.descriptionEditTab")}
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class="desc-mode-tab"
                    class:active={descTab === "preview"}
                    aria-selected={descTab === "preview"}
                    onclick={() => (descTab = "preview")}
                  >
                    {t("todos.descriptionPreviewTab")}
                  </button>
                </div>
                <span class="desc-shortcut-hint">
                  {t("todos.submitShortcutHint", { shortcut: `${shortcutMod}↵` })}
                </span>
              </div>

              {#if descTab === "edit"}
                <textarea
                  aria-label={t("todos.descriptionLabel")}
                  bind:value={draft.description}
                  rows="3"
                  placeholder={t("todos.descriptionPlaceholder")}
                  onkeydown={handleDescriptionKeydown}
                ></textarea>
              {:else}
                <div class="desc-preview">
                  {#if draft.description.trim()}
                    <Markdown text={draft.description} workspace={workspace} />
                  {:else}
                    <p class="desc-preview-empty">{t("todos.previewEmpty")}</p>
                  {/if}
                </div>
              {/if}
            </div>
          {/if}
        </form>

        {#if baseTodos.length > 0}
          <div class="todo-toolbar">
            <div class="todo-toolbar-row">
              <div class="search-box todo-search">
                <span class="search-icon"><Search size={13} /></span>
                <input
                  bind:this={searchInputEl}
                  aria-label={t("todos.filterLabel")}
                  placeholder={tab === "open" ? t("todos.filterOpenPlaceholder") : t("todos.filterClosedPlaceholder")}
                  bind:value={query}
                  onkeydown={handleSearchKeydown}
                />
                {#if query}
                  <button
                    type="button"
                    class="icon-btn search-clear-btn"
                    aria-label={t("todos.clearSearch")}
                    title={t("todos.clearSearch")}
                    onclick={() => {
                      query = "";
                      searchInputEl?.focus();
                    }}
                  >
                    <X size={12} />
                  </button>
                {/if}
              </div>

              <div class="todo-toolbar-controls">
                <select
                  class="todo-sort-select"
                  aria-label={t("todos.sortLabel")}
                  bind:value={sort}
                >
                  <option value="default">{t("todos.sortDefault")}</option>
                  <option value="title_asc">{t("todos.sortTitleAsc")}</option>
                  <option value="described_first">{t("todos.sortDescribedFirst")}</option>
                </select>

                {#if batchToggleIds.length > 0}
                  <button
                    type="button"
                    class="sm ghost toolbar-btn"
                    onclick={toggleExpandAll}
                  >
                    {#if allBatchExpanded}
                      <ChevronsDownUp size={13} />
                      <span>{t("todos.collapseAll")}</span>
                    {:else}
                      <ChevronsUpDown size={13} />
                      <span>{t("todos.expandAll")}</span>
                    {/if}
                  </button>
                {/if}

                <button
                  type="button"
                  class="sm ghost toolbar-btn"
                  class:copied={copiedList}
                  disabled={!visibleTodos.length}
                  aria-label={copiedList ? t("todos.listCopied") : t("todos.copyList")}
                  title={copiedList ? t("todos.listCopied") : t("todos.copyList")}
                  onclick={() => void copyChecklist()}
                >
                  {#if copiedList}
                    <Check size={13} />
                    <span>{t("common.copied")}</span>
                  {:else}
                    <ClipboardList size={13} />
                    <span>{t("todos.copyList")}</span>
                  {/if}
                </button>
              </div>
            </div>

            <div class="todo-toolbar-meta">
              <div class="filter-chips" role="group" aria-label={t("todos.attributeFilter")}>
                <button
                  type="button"
                  class="filter-chip"
                  class:active={attrFilter === "all"}
                  aria-pressed={attrFilter === "all"}
                  onclick={() => (attrFilter = "all")}
                >
                  <span>{t("todos.filterAll")}</span>
                  <span class="chip-count tabular">{attrCounts.all}</span>
                </button>
                <button
                  type="button"
                  class="filter-chip"
                  class:active={attrFilter === "with_source"}
                  aria-pressed={attrFilter === "with_source"}
                  onclick={() => (attrFilter = "with_source")}
                >
                  <span>{t("todos.filterWithSource")}</span>
                  <span class="chip-count tabular">{attrCounts.with_source}</span>
                </button>
                <button
                  type="button"
                  class="filter-chip"
                  class:active={attrFilter === "with_description"}
                  aria-pressed={attrFilter === "with_description"}
                  onclick={() => (attrFilter = "with_description")}
                >
                  <span>{t("todos.filterWithDescription")}</span>
                  <span class="chip-count tabular">{attrCounts.with_description}</span>
                </button>
              </div>

              <span class="muted tabular todo-count">
                {t("todos.showingCount", { visible: visibleTodos.length, total: filteredTodos.length })}
              </span>
            </div>
          </div>
        {/if}

        {#if list?.loading}
          <div class="todo-empty">{t("common.loading")}</div>
        {:else if !visibleTodos.length}
          <div class="todo-empty">
            {#if hasActiveFilters}
              <p>{t("todos.emptyMatched")}</p>
              <button type="button" class="sm clear-filters-btn" onclick={clearFilters}>
                {t("todos.clearFilters")}
              </button>
            {:else if tab === "open"}
              {t("todos.emptyOpen")}
            {:else}
              {t("todos.emptyClosed")}
            {/if}
          </div>
        {:else if tab === "open"}
          <div class="todo-list">
            {#each visibleTodos as todo (todo.id)}
              {@const isEditingCard = draft.editing?.id === todo.id}
              {@const collapsible = isOpenTodoCollapsible(todo)}
              {@const expanded = expandedOpenIds.has(todo.id)}
              {@const collapsed = collapsible && !expanded}
              {@const isCopied = copiedTodoId === todo.id}
              <article
                class="todo-card hover-host"
                class:is-editing={isEditingCard}
                data-editing={isEditingCard ? "true" : undefined}
              >
                <button
                  type="button"
                  class="check-box"
                  aria-label={t("todos.closeTodo")}
                  title={t("todos.markDone")}
                  disabled={busy}
                  onclick={() => void toggleClosed(todo)}
                ></button>

                <div class="todo-body">
                  <div class="todo-head">
                    <div class="todo-title-row">
                      <h2>{todo.title}</h2>
                      {#if isEditingCard}
                        <span class="editing-badge">{t("todos.editingBadge")}</span>
                      {/if}
                    </div>
                    <div class="todo-head-actions">
                      <div class="todo-secondary-actions hover-actions">
                        {#if todo.source}
                          {@const source = todo.source}
                          <button
                            type="button"
                            class="icon-btn todo-icon-btn"
                            aria-label={source.message_id ? t("todos.viewSourceMessage") : t("todos.viewSourceConversation")}
                            title={source.message_id ? t("todos.viewSourceMessage") : t("todos.viewSourceConversation")}
                            onclick={() => onOpen(source.task_id, source.message_id)}
                          >
                            <ExternalLink size={13} />
                          </button>
                        {/if}
                        <button
                          type="button"
                          class="icon-btn todo-icon-btn"
                          class:copied={isCopied}
                          aria-label={isCopied ? t("common.copied") : t("todos.copyTodo")}
                          title={isCopied ? t("common.copied") : t("todos.copyTodo")}
                          onclick={() => void copyTodo(todo)}
                        >
                          {#if isCopied}
                            <Check size={13} />
                          {:else}
                            <Copy size={13} />
                          {/if}
                        </button>
                        <button
                          type="button"
                          class="icon-btn todo-icon-btn"
                          aria-label={t("common.edit")}
                          title={t("common.edit")}
                          disabled={busy}
                          onclick={() => void beginEdit(todo)}
                        >
                          <Pencil size={13} />
                        </button>
                      </div>
                      <button
                        type="button"
                        class="sm primary start-btn"
                        title={t("todos.runAsTask")}
                        disabled={busy || session.taskDraft.busy}
                        onclick={() => onRun(todo)}
                      >
                        <Play size={12} />
                        <span>{t("todos.run")}</span>
                      </button>
                    </div>
                  </div>

                  {#if hasTodoDescription(todo)}
                    <div class="todo-desc-wrap">
                      <div
                        class="todo-desc"
                        class:collapsed
                        use:trackDescriptionOverflow={{ id: todo.id, text: todo.description }}
                      >
                        <Markdown text={todo.description} workspace={todo.workspace} />
                      </div>
                      {#if collapsible}
                        <button
                          type="button"
                          class="desc-collapse-btn"
                          aria-expanded={expanded}
                          onclick={() => toggleOpenExpanded(todo.id)}
                        >
                          {#if expanded}
                            <ChevronDown size={12} />
                            <span>{t("todos.collapseDescription")}</span>
                          {:else}
                            <ChevronRight size={12} />
                            <span>{t("todos.expandDescription")}</span>
                          {/if}
                        </button>
                      {/if}
                    </div>
                  {/if}
                </div>
              </article>
            {/each}
          </div>
        {:else}
          <div class="closed-list">
            {#each visibleTodos as todo (todo.id)}
              {@const expanded = expandedClosedIds.has(todo.id)}
              {@const isCopied = copiedTodoId === todo.id}
              <article class="closed-row hover-host">
                <div class="closed-main">
                  <button
                    type="button"
                    class="check-box checked"
                    aria-label={t("todos.reopen")}
                    title={t("todos.reopen")}
                    disabled={busy}
                    onclick={() => void toggleClosed(todo)}
                  >
                    <Check size={11} />
                  </button>

                  <button
                    type="button"
                    class="closed-toggle"
                    aria-expanded={expanded}
                    onclick={() => toggleClosedExpanded(todo.id)}
                  >
                    {#if hasTodoDescription(todo)}
                      <span class="closed-chevron">
                        {#if expanded}<ChevronDown size={13} />{:else}<ChevronRight size={13} />{/if}
                      </span>
                    {/if}
                    <h2 class="closed-title">{todo.title}</h2>
                  </button>

                  <div class="closed-actions hover-actions">
                    {#if todo.source}
                      {@const source = todo.source}
                      <button
                        type="button"
                        class="icon-btn todo-icon-btn"
                        aria-label={source.message_id ? t("todos.viewSourceMessage") : t("todos.viewSourceConversation")}
                        title={source.message_id ? t("todos.viewSourceMessage") : t("todos.viewSourceConversation")}
                        onclick={() => onOpen(source.task_id, source.message_id)}
                      >
                        <ExternalLink size={13} />
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="icon-btn todo-icon-btn"
                      class:copied={isCopied}
                      aria-label={isCopied ? t("common.copied") : t("todos.copyTodo")}
                      title={isCopied ? t("common.copied") : t("todos.copyTodo")}
                      onclick={() => void copyTodo(todo)}
                    >
                      {#if isCopied}
                        <Check size={13} />
                      {:else}
                        <Copy size={13} />
                      {/if}
                    </button>
                  </div>
                </div>

                {#if expanded && hasTodoDescription(todo)}
                  <div class="closed-detail">
                    <Markdown text={todo.description} workspace={todo.workspace} />
                  </div>
                {/if}
              </article>
            {/each}
          </div>

          {#if visibleTodos.length < filteredTodos.length}
            <div class="load-more">
              <button
                type="button"
                class="sm"
                onclick={() => (closedPages++)}
              >
                {t("todos.loadMore", { remaining: filteredTodos.length - visibleTodos.length })}
              </button>
            </div>
          {/if}
        {/if}
      {/if}
    </div>
  </div>
</section>

<style>
  .todo-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }

  .todo-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    min-height: 54px;
    padding: 10px 22px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
    flex-wrap: wrap;
  }

  .todo-header-left {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
    flex-wrap: wrap;
  }

  .todo-header h1 {
    font-size: 16px;
    font-weight: 640;
  }

  .tab-num {
    font-size: 11px;
    color: var(--text-muted);
    margin-left: 2px;
  }

  .todo-scroll {
    flex: 1;
    overflow-y: auto;
    padding: 14px 20px 28px;
  }

  .todo-container {
    width: min(100%, 840px);
    margin: 0 auto;
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }

  .todo-error {
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-danger-soft);
    color: var(--status-danger);
    font-size: 12.5px;
  }

  .todo-undo-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 7px 8px 7px 12px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border);
    font-size: 12.5px;
    color: var(--text-primary);
    flex-wrap: wrap;
  }

  .todo-undo-text {
    flex: 1 1 180px;
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .todo-undo-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .undo-action-btn {
    gap: 5px;
  }

  .quick-add {
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    padding: 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    transition: border-color 0.14s ease, box-shadow 0.14s ease;
  }

  .quick-add:focus-within {
    border-color: var(--border-strong);
    box-shadow: 0 0 0 3px var(--accent-soft);
  }

  .quick-add.is-editing {
    border-color: var(--link-color);
  }

  .quick-add-row {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .quick-add-row input {
    flex: 1 1 200px;
    min-width: 0;
    border: 0 !important;
    background: transparent !important;
    box-shadow: none !important;
    padding: 5px 6px !important;
    font-size: 13.5px;
  }

  .quick-add-desc {
    border-top: 1px solid var(--border-subtle);
    padding-top: 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .desc-editor-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }

  .desc-mode-tabs {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 2px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .desc-mode-tab {
    border: 0;
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
    font-weight: 500;
    padding: 3px 9px;
    border-radius: calc(var(--radius-sm) - 2px);
    line-height: 1.3;
  }

  .desc-mode-tab:hover:not(:disabled) {
    color: var(--text-primary);
    background: transparent;
  }

  .desc-mode-tab.active {
    background: var(--bg-surface);
    color: var(--text-primary);
    box-shadow: 0 1px 2px rgba(0, 0, 0, 0.08);
  }

  .desc-shortcut-hint {
    font-size: 11px;
    color: var(--text-muted);
  }

  .quick-add-desc textarea {
    font-size: 13px;
  }

  .desc-preview {
    min-height: 76px;
    padding: 8px 11px;
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    font-size: 13px;
    color: var(--text-secondary);
  }

  .desc-preview-empty {
    color: var(--text-muted);
    font-size: 12.5px;
    margin: 0;
  }

  .desc-toggle-btn {
    width: 28px;
    height: 28px;
  }

  .desc-toggle-btn.active {
    color: var(--accent);
    background: var(--accent-soft);
  }

  .todo-toolbar {
    display: flex;
    flex-direction: column;
    gap: 7px;
    min-width: 0;
  }

  .todo-toolbar-row {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
  }

  .todo-search {
    flex: 1 1 200px;
    min-width: 0;
    max-width: 100%;
  }

  .todo-search > input {
    height: 30px;
    padding-top: 4px;
    padding-bottom: 4px;
    font-size: 12.5px;
  }

  .todo-toolbar-controls {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    min-width: 0;
    max-width: 100%;
  }

  .todo-sort-select {
    width: auto;
    min-width: 0;
    max-width: 100%;
    height: 30px;
    padding: 4px 24px 4px 9px;
    font-size: 12px;
    line-height: 1.3;
    flex-shrink: 0;
  }

  .toolbar-btn {
    height: 30px;
    padding: 0 9px;
    gap: 5px;
    font-size: 12px;
    border: 1px solid var(--border-subtle);
  }

  .toolbar-btn.copied {
    color: var(--status-success);
    border-color: var(--status-success-soft);
  }

  .todo-toolbar-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
  }

  .filter-chips {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    min-width: 0;
  }

  .filter-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 25px;
    padding: 0 9px;
    border-radius: 999px;
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: 11.5px;
    font-weight: 500;
    line-height: 1;
    transition: border-color 0.14s ease, background 0.14s ease, color 0.14s ease;
  }

  .filter-chip:hover:not(:disabled) {
    border-color: var(--border);
    color: var(--text-primary);
    background: var(--bg-surface-2);
  }

  .filter-chip.active {
    border-color: var(--border-strong);
    background: var(--accent-soft);
    color: var(--text-primary);
  }

  .chip-count {
    font-size: 11px;
    color: var(--text-muted);
  }

  .filter-chip.active .chip-count {
    color: var(--text-secondary);
  }

  .todo-count {
    font-size: 11.5px;
  }

  .todo-list,
  .closed-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .todo-card {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 10px 13px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    transition: border-color 0.14s ease, box-shadow 0.14s ease, background 0.14s ease;
  }

  .todo-card:hover {
    border-color: var(--border);
  }

  .todo-card.is-editing {
    border-color: var(--link-color);
    box-shadow: 0 0 0 1px var(--link-soft);
    background: color-mix(in srgb, var(--link-soft) 35%, var(--bg-surface));
  }

  .check-box {
    width: 18px;
    height: 18px;
    padding: 0;
    margin-top: 2px;
    border-radius: 5px;
    border: 1.5px solid var(--border-strong);
    background: transparent;
    flex-shrink: 0;
    display: grid;
    place-items: center;
  }

  .check-box:hover:not(:disabled) {
    border-color: var(--status-success);
    background: var(--status-success-soft);
  }

  .check-box.checked {
    border-color: transparent;
    background: var(--status-success-soft);
    color: var(--status-success);
    margin-top: 0;
  }

  .todo-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .todo-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }

  .todo-title-row {
    display: flex;
    align-items: center;
    gap: 7px;
    flex: 1 1 160px;
    min-width: 0;
    flex-wrap: wrap;
  }

  .todo-head h2 {
    font-size: 14px;
    font-weight: 600;
    line-height: 1.45;
    overflow-wrap: anywhere;
    min-width: 0;
  }

  .editing-badge {
    display: inline-flex;
    align-items: center;
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--link-soft);
    color: var(--link-color);
    font-size: 11px;
    font-weight: 550;
    line-height: 1.5;
    flex-shrink: 0;
  }

  .todo-head-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .todo-secondary-actions {
    display: inline-flex;
    align-items: center;
    gap: 2px;
  }

  .todo-icon-btn {
    width: 26px;
    height: 26px;
  }

  .todo-icon-btn.copied {
    color: var(--status-success);
  }

  .start-btn {
    flex-shrink: 0;
  }

  .todo-desc-wrap {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
    min-width: 0;
  }

  .todo-desc {
    width: 100%;
    font-size: 13px;
    color: var(--text-secondary);
    min-width: 0;
  }

  .todo-desc.collapsed {
    max-height: 96px;
    overflow: hidden;
    mask-image: linear-gradient(to bottom, #000 58%, transparent 100%);
    -webkit-mask-image: linear-gradient(to bottom, #000 58%, transparent 100%);
  }

  .desc-collapse-btn {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    border: 0;
    background: transparent;
    padding: 2px 4px;
    margin-left: -4px;
    border-radius: var(--radius-sm);
    color: var(--text-muted);
    font-size: 11.5px;
    font-weight: 500;
    line-height: 1.3;
  }

  .desc-collapse-btn:hover:not(:disabled) {
    color: var(--text-primary);
    background: var(--bg-surface-2);
  }

  .closed-row {
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    padding: 8px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .closed-main {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }

  .closed-toggle {
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
    padding: 2px 0;
    justify-content: flex-start;
    text-align: left;
    gap: 5px;
  }

  .closed-toggle:hover:not(:disabled) {
    background: transparent;
  }

  .closed-chevron {
    color: var(--text-muted);
    display: inline-flex;
    flex-shrink: 0;
  }

  .closed-title {
    font-size: 13px;
    font-weight: 500;
    color: var(--text-muted);
    text-decoration: line-through;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .closed-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .closed-detail {
    padding: 8px 0 2px 28px;
    border-top: 1px solid var(--border-subtle);
    font-size: 12.5px;
    color: var(--text-secondary);
  }

  .load-more {
    display: flex;
    justify-content: center;
    padding-top: 4px;
  }

  .todo-empty {
    padding: 44px 20px;
    text-align: center;
    color: var(--text-muted);
    font-size: 13px;
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
  }

  .todo-empty p {
    margin: 0;
  }

  .clear-filters-btn {
    margin-top: 2px;
  }

  @media (max-width: 640px) {
    .todo-header {
      padding: 10px 14px;
    }
    .todo-scroll {
      padding: 14px 12px 28px;
    }
    .todo-search {
      flex-basis: 100%;
    }
  }
</style>
