<script lang="ts">
  import { onDestroy } from "svelte";
  import {
    Check,
    Play,
    Pencil,
    Search,
    Plus,
    ExternalLink,
    ChevronDown,
    ChevronRight,
    FileText,
    PanelLeftOpen,
  } from "@lucide/svelte";
  import { DEFAULT_SETTINGS, type ProjectTodo } from "../lib/protocol/generated";
  import type { Session, TodoDraft } from "../lib/session.svelte";
  import { t, tDynamic } from "../lib/i18n";
  import Markdown from "./Markdown.svelte";
  import WorkspacePicker from "./WorkspacePicker.svelte";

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
  onDestroy(() => { disposed = true; });
  let query = $state("");
  let closedPages = $state(1);
  const closedLimit = $derived(closedPages * (session.settings ?? DEFAULT_SETTINGS).tuning.closed_todos_page);
  let expandedClosedId = $state<string | null>(null);

  const busy = $derived(draft?.busy ?? false);
  const visibleError = $derived(draft?.error || list?.error || "");

  const openTodos = $derived(todos.filter((t) => !t.closed));
  const closedTodos = $derived(todos.filter((t) => t.closed));

  const filteredTodos = $derived.by(() => {
    const base = tab === "open" ? openTodos : closedTodos;
    const q = query.trim().toLowerCase();
    if (!q) return base;
    return base.filter((t) => `${t.title} ${t.description}`.toLowerCase().includes(q));
  });

  const visibleTodos = $derived(
    tab === "closed" ? filteredTodos.slice(0, closedLimit) : filteredTodos,
  );

  $effect(() => {
    draft;
    closedPages = 1;
    expandedClosedId = null;
  });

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
      }
    });
  }

  function toggleClosed(todo: ProjectTodo): Promise<void> {
    return change(async (target) => {
      const { id, title, description } = todo;
      const closed = !todo.closed;
      await session.request({ type: "update_project_todo", id, title, description, closed });
      if (target.editing?.id !== id) return;
      if (target.title === title && target.description === description) target.reset();
      else target.editing = { id, closed };
    });
  }
</script>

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
          query = "";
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

      {#if !workspace || !session.connected || !draft}
        <div class="todo-empty">
          {session.connected ? t("todos.selectDir") : t("todos.connectHint")}
        </div>
      {:else}
        <form
          class="quick-add"
          class:is-editing={draft.editing !== null}
          onsubmit={(event) => {
            event.preventDefault();
            void save();
          }}
        >
          <div class="quick-add-row">
            <input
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
              <button type="button" class="sm ghost" onclick={() => draft.reset()}>{t("todos.cancelEdit")}</button>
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
              <textarea
                aria-label={t("todos.descriptionLabel")}
                bind:value={draft.description}
                rows="3"
                placeholder={t("todos.descriptionPlaceholder")}
              ></textarea>
            </div>
          {/if}
        </form>

        {#if tab === "closed" || (tab === "open" && openTodos.length > 5)}
          <div class="todo-toolbar">
            <div class="search-box todo-search">
              <span class="search-icon"><Search size={13} /></span>
              <input
                aria-label={t("todos.filterLabel")}
                placeholder={tab === "open" ? t("todos.filterOpenPlaceholder") : t("todos.filterClosedPlaceholder")}
                bind:value={query}
              />
            </div>
            <span class="muted tabular">
              {t("todos.showingCount", { visible: visibleTodos.length, total: filteredTodos.length })}
            </span>
          </div>
        {/if}

        {#if list?.loading}
          <div class="todo-empty">{t("common.loading")}</div>
        {:else if !visibleTodos.length}
          <div class="todo-empty">
            {#if query.trim()}
              {t("todos.emptyMatched")}
            {:else if tab === "open"}
              {t("todos.emptyOpen")}
            {:else}
              {t("todos.emptyClosed")}
            {/if}
          </div>
        {:else if tab === "open"}
          <div class="todo-list">
            {#each visibleTodos as todo (todo.id)}
              <article class="todo-card hover-host">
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
                    <h2>{todo.title}</h2>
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
                          aria-label={t("common.edit")}
                          title={t("common.edit")}
                          disabled={busy}
                          onclick={() => draft.startEdit(todo)}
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

                  {#if todo.description}
                    <div class="todo-desc">
                      <Markdown text={todo.description} workspace={todo.workspace} />
                    </div>
                  {/if}
                </div>
              </article>
            {/each}
          </div>
        {:else}
          <div class="closed-list">
            {#each visibleTodos as todo (todo.id)}
              {@const expanded = expandedClosedId === todo.id}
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
                    onclick={() => (expandedClosedId = expanded ? null : todo.id)}
                  >
                    {#if todo.description}
                      <span class="closed-chevron">
                        {#if expanded}<ChevronDown size={13} />{:else}<ChevronRight size={13} />{/if}
                      </span>
                    {/if}
                    <h2 class="closed-title">{todo.title}</h2>
                  </button>

                  {#if todo.source}
                    {@const source = todo.source}
                    <div class="closed-actions hover-actions">
                      <button
                        type="button"
                        class="icon-btn todo-icon-btn"
                        aria-label={source.message_id ? t("todos.viewSourceMessage") : t("todos.viewSourceConversation")}
                        title={source.message_id ? t("todos.viewSourceMessage") : t("todos.viewSourceConversation")}
                        onclick={() => onOpen(source.task_id, source.message_id)}
                      >
                        <ExternalLink size={13} />
                      </button>
                    </div>
                  {/if}
                </div>

                {#if expanded && todo.description}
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
  }

  .todo-error {
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-danger-soft);
    color: var(--status-danger);
    font-size: 12.5px;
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
    flex: 1 1 220px;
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
  }

  .quick-add-desc textarea {
    font-size: 13px;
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
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }

  .todo-search {
    width: min(280px, 100%);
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
    transition: border-color 0.14s ease;
  }

  .todo-card:hover {
    border-color: var(--border);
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

  .todo-head h2 {
    font-size: 14px;
    font-weight: 600;
    line-height: 1.45;
    overflow-wrap: anywhere;
    flex: 1;
    min-width: 180px;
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

  .start-btn {
    flex-shrink: 0;
  }

  .todo-desc {
    font-size: 13px;
    color: var(--text-secondary);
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
  }

  @media (max-width: 640px) {
    .todo-header {
      padding: 10px 14px;
    }
    .todo-scroll {
      padding: 14px 12px 28px;
    }
  }
</style>
