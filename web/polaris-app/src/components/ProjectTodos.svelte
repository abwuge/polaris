<script lang="ts">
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
  } from "@lucide/svelte";
  import type { ProjectTodo } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { t, tDynamic } from "../lib/i18n";
  import Markdown from "./Markdown.svelte";
  import WorkspacePicker from "./WorkspacePicker.svelte";

  const CLOSED_PAGE_SIZE = 20;

  let {
    session,
    onOpen,
  }: {
    session: Session;
    onOpen: (task: string, message: string | null) => void;
  } = $props();

  const workspace = $derived(session.projectWorkspace);

  let todos = $state<ProjectTodo[]>([]);
  let tab = $state<"open" | "closed">("open");
  let query = $state("");
  let closedLimit = $state(CLOSED_PAGE_SIZE);
  let expandedClosedId = $state<string | null>(null);

  let title = $state("");
  let description = $state("");
  let showDescription = $state(false);
  let editing = $state<ProjectTodo | null>(null);
  let submission: { id: string; key: string } | null = null;
  let busy = $state(false);
  let loading = $state(false);
  let error = $state("");
  let loadVersion = 0;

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

  async function load(path: string): Promise<void> {
    const version = ++loadVersion;
    loading = true;
    try {
      const response = await session.request({ type: "list_project_todos", workspace: path });
      if (version === loadVersion && response.type === "project_todos") {
        todos = response.todos;
        session.openTodoCount = response.todos.filter((t) => !t.closed).length;
      }
    } catch (cause) {
      if (version === loadVersion) error = String(cause);
    } finally {
      if (version === loadVersion) loading = false;
    }
  }

  $effect(() => {
    const path = workspace;
    const connected = session.connected;
    todos = [];
    error = "";
    closedLimit = CLOSED_PAGE_SIZE;
    expandedClosedId = null;
    if (path && connected) void load(path);
    else loading = false;
    return () => {
      ++loadVersion;
    };
  });

  function reset(): void {
    title = "";
    description = "";
    editing = null;
    showDescription = false;
    submission = null;
  }

  function startEdit(todo: ProjectTodo): void {
    editing = todo;
    title = todo.title;
    description = todo.description;
    showDescription = true;
  }

  async function save(): Promise<void> {
    if (!title.trim() || !workspace || busy) return;
    const path = workspace;
    const profile = session.connectionProfileId;
    busy = true;
    error = "";
    try {
      if (editing) {
        await session.request({
          type: "update_project_todo",
          id: editing.id,
          title,
          description,
          closed: editing.closed,
        });
      } else {
        const key = JSON.stringify([profile, path, title, description]);
        if (submission?.key !== key) submission = { id: crypto.randomUUID(), key };
        await session.request({
          type: "create_project_todo",
          todo: {
            id: submission.id,
            workspace: path,
            title,
            description,
            source: null,
            closed: false,
          },
        });
        tab = "open";
      }
      if (workspace === path && session.connectionProfileId === profile) {
        reset();
        await load(path);
      }
    } catch (cause) {
      error = String(cause);
    } finally {
      busy = false;
    }
  }

  async function toggleClosed(todo: ProjectTodo): Promise<void> {
    const path = workspace;
    const profile = session.connectionProfileId;
    busy = true;
    error = "";
    try {
      await session.request({
        type: "update_project_todo",
        id: todo.id,
        title: todo.title,
        description: todo.description,
        closed: !todo.closed,
      });
      if (workspace === path && session.connectionProfileId === profile) {
        if (editing?.id === todo.id) reset();
        await load(path);
      }
    } catch (cause) {
      error = String(cause);
    } finally {
      busy = false;
    }
  }

  async function start(todo: ProjectTodo): Promise<void> {
    busy = true;
    error = "";
    try {
      const response = await session.request({
        type: "start_project_todo",
        id: todo.id,
        request_id: crypto.randomUUID(),
      });
      if (response.type === "task_started") onOpen(response.task_id, null);
    } catch (cause) {
      error = String(cause);
    } finally {
      busy = false;
    }
  }
</script>

<section class="todo-studio" aria-label={t("todos.title")}>
  <header class="todo-header">
    <div class="todo-header-left">
      <h1>{t("todos.title")}</h1>
      <WorkspacePicker
        {session}
        current={workspace}
        onChoose={(path) => {
          reset();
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
          closedLimit = CLOSED_PAGE_SIZE;
        }}
      >
        {t("todos.closed")}
        <span class="tab-num tabular">{closedTodos.length}</span>
      </button>
    </div>
  </header>

  <div class="todo-scroll">
    <div class="todo-container">
      {#if error}
        <div class="todo-error" role="alert">{tDynamic(error)}</div>
      {/if}

      {#if !workspace || !session.connected}
        <div class="todo-empty">
          {session.connected ? t("todos.selectDir") : t("todos.connectHint")}
        </div>
      {:else}
        <form
          class="quick-add"
          class:is-editing={editing !== null}
          onsubmit={(event) => {
            event.preventDefault();
            void save();
          }}
        >
          <div class="quick-add-row">
            <input
              aria-label={t("todos.titleLabel")}
              placeholder={editing ? t("todos.editPlaceholder") : t("todos.addPlaceholder")}
              bind:value={title}
              maxlength="120"
              required
            />
            <button
              type="button"
              class="icon-btn desc-toggle-btn"
              class:active={showDescription}
              aria-label={showDescription ? t("todos.hideDescription") : t("todos.addDescription")}
              aria-pressed={showDescription}
              title={showDescription ? t("todos.hideDescription") : t("todos.addDescription")}
              onclick={() => (showDescription = !showDescription)}
            >
              <FileText size={14} />
            </button>
            {#if editing}
              <button type="button" class="sm ghost" onclick={reset}>{t("todos.cancelEdit")}</button>
            {/if}
            <button
              class="primary sm"
              type="submit"
              aria-label={editing ? t("todos.saveChanges") : t("todos.recordTodo")}
              disabled={busy || !title.trim()}
            >
              <Plus size={13} />
              <span>{editing ? t("common.save") : t("common.add")}</span>
            </button>
          </div>
          {#if showDescription}
            <div class="quick-add-desc">
              <textarea
                aria-label={t("todos.descriptionLabel")}
                bind:value={description}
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

        {#if loading}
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
                          onclick={() => startEdit(todo)}
                        >
                          <Pencil size={13} />
                        </button>
                      </div>
                      <button
                        type="button"
                        class="sm primary start-btn"
                        title={t("todos.runAsTask")}
                        disabled={busy || session.updating}
                        onclick={() => void start(todo)}
                      >
                        <Play size={12} />
                        <span>{t("todos.run")}</span>
                      </button>
                    </div>
                  </div>

                  {#if todo.description}
                    <div class="todo-desc">
                      <Markdown text={todo.description} />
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
                    <Markdown text={todo.description} />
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
                onclick={() => (closedLimit += CLOSED_PAGE_SIZE)}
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
