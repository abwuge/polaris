<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { conversationEvent, conversationFromHash, conversationId, conversationUrl, copyConversationUrl } from "./lib/conversation-link";
  import polarisIcon from "../../../assets/branding/polaris-icon.svg";
  import {
    MessageSquare,
    CheckSquare,
    BrainCircuit,
    Settings,
    Plus,
    X,
    Search,
    Menu,
    AlertCircle,
    CheckCircle2,
    ChevronRight,
    Ellipsis,
    Link,
    Square,
    Trash2,
  } from "@lucide/svelte";
  import { type SettingsTab, Session } from "./lib/session.svelte";
  import type { TaskRow } from "./lib/protocol/generated";
  import { Theme } from "./lib/theme.svelte";
  import { taskStatusLabel } from "./lib/i18n";
  import ProjectTodos from "./components/ProjectTodos.svelte";
  import TaskView from "./components/TaskView.svelte";
  import SettingsView from "./components/SettingsView.svelte";
  import MemoryPanel from "./MemoryPanel.svelte";

  const session = new Session();
  const theme = new Theme();

  let pendingConversation = $state<string | null>(null);
  let routedConversation = false;
  let taskQuery = $state("");
  let mobileNavOpen = $state(false);
  let taskMenu = $state<{ task: TaskRow; x: number; y: number } | null>(null);
  let menuAction = $state<HTMLButtonElement>();
  let menuAnchor: HTMLElement | undefined;
  let deleteDialog: HTMLDialogElement;
  let deleting = $state<TaskRow | null>(null);
  let deleteBusy = $state(false);
  let deleteError = $state("");

  function activeTask(task: TaskRow): boolean {
    return task.status === "running" || task.status === "pending";
  }

  async function openTaskMenu(task: TaskRow, event: MouseEvent): Promise<void> {
    event.preventDefault();
    event.stopPropagation();
    menuAnchor = event.currentTarget as HTMLElement;
    const bounds = menuAnchor.getBoundingClientRect();
    const x = event.type === "contextmenu" && event.clientX ? event.clientX : bounds.right;
    const y = event.type === "contextmenu" && event.clientY ? event.clientY : bounds.bottom;
    taskMenu = {
      task,
      x: Math.max(8, Math.min(x, window.innerWidth - 184)),
      y: Math.max(8, Math.min(y, window.innerHeight - 92)),
    };
    await tick();
    menuAction?.focus();
  }

  function closeTaskMenu(restoreFocus = false): void {
    taskMenu = null;
    if (restoreFocus) menuAnchor?.focus();
    menuAnchor = undefined;
  }

  async function copyTaskLink(task: TaskRow): Promise<void> {
    closeTaskMenu(true);
    await session.perform(async () => {
      const url = conversationUrl(task.id, window.location, Boolean(window.__POLARIS_BOOTSTRAP__));
      if (!url) throw new Error("无法复制对话链接");
      await copyConversationUrl(url);
    }, "已复制对话链接");
  }

  async function chooseTaskAction(task: TaskRow): Promise<void> {
    closeTaskMenu(true);
    if (activeTask(task)) {
      void session.perform(
        () => session.request({ type: "stop_task", task_id: task.id }),
        "已请求停止任务",
      );
    } else {
      deleteError = "";
      deleting = task;
      await tick();
      deleteDialog.showModal();
    }
  }

  async function removeConversation(): Promise<void> {
    if (!deleting || deleteBusy) return;
    const id = deleting.id;
    deleteBusy = true;
    deleteError = "";
    const ok = await session.perform(async () => {
      await session.request({ type: "delete_task", task_id: id });
      await session.request({ type: "list_tasks" });
    }, "对话已移除");
    deleteBusy = false;
    if (ok) deleteDialog.close();
    else deleteError = session.error;
  }

  const isFullStage = $derived(
    session.view === "memory" || session.view === "settings",
  );

  let returnView = $state<"tasks" | "todos">("tasks");

  $effect(() => {
    if (session.view === "tasks" || session.view === "todos") {
      returnView = session.view;
    }
  });

  function closeFullStage(): void {
    session.view = returnView;
  }

  const runningCount = $derived(
    session.tasks.filter((t) => t.status === "running").length,
  );

  const memoryNeedsAttention = $derived(
    Boolean(
      session.memory?.records.some((r) => r.status === "conflict") ||
        session.memory?.jobs.some((j) => j.status === "failed"),
    ),
  );

  const todosFocused = $derived(session.view === "todos");

  const activeTodoWorkspace = $derived(
    session.tasks.find((task) => task.id === session.selected)?.workspace ||
      session.tasks[0]?.workspace ||
      session.settings?.default_workspace ||
      "",
  );

  $effect(() => {
    const ws = activeTodoWorkspace;
    if (session.connected && ws) {
      untrack(() => void session.refreshOpenTodos(ws));
    }
  });

  const rootTasks = $derived(session.tasks.filter((task) => !task.owner));
  const selectedRoot = $derived.by(() => {
    let id = session.selected;
    let current = session.tasks.find((task) => task.id === id);
    const seen = new Set<string>();
    while (current?.owner && !seen.has(current.id)) {
      seen.add(current.id);
      id = current.owner.task_id;
      current = session.tasks.find((task) => task.id === id);
    }
    return id;
  });
  const filteredTasks = $derived(
    taskQuery.trim()
      ? rootTasks.filter((t) =>
          `${t.title ?? ""} ${t.goal_text} ${t.workspace}`
            .toLowerCase()
            .includes(taskQuery.trim().toLowerCase()),
        )
      : rootTasks,
  );

  $effect(() => {
    const currentNotice = session.notice;
    if (!currentNotice) return;
    const timer = window.setTimeout(() => {
      if (session.notice === currentNotice) session.notice = "";
    }, 5000);
    return () => window.clearTimeout(timer);
  });

  $effect(() => {
    const id = pendingConversation;
    if (id && session.connected) {
      pendingConversation = null;
      untrack(() => session.openTask(id));
    }
  });

  function readConversationRoute(): void {
    if (window.__POLARIS_BOOTSTRAP__) return;
    const id = conversationFromHash(window.location.hash);
    if (id) {
      routedConversation = true;
      pendingConversation = id;
      mobileNavOpen = false;
    } else if (routedConversation) {
      routedConversation = false;
      pendingConversation = null;
      session.newTask();
    }
  }

  function recordConversationRoute(id: string): void {
    if (window.__POLARIS_BOOTSTRAP__) return;
    const url = conversationUrl(id, window.location, false);
    if (!url) return;
    if (window.location.href !== url) window.history.pushState(null, "", url);
    routedConversation = true;
  }

  onMount(() => {
    const stopTheme = theme.listen();
    const openLinkedConversation = (event: Event) => {
      const id = conversationId((event as CustomEvent<unknown>).detail);
      if (!id) return;
      recordConversationRoute(id);
      pendingConversation = id;
      mobileNavOpen = false;
    };
    window.addEventListener(conversationEvent, openLinkedConversation);
    window.addEventListener("hashchange", readConversationRoute);
    window.addEventListener("popstate", readConversationRoute);
    readConversationRoute();
    window.__POLARIS_CONVERSATION_READY__?.();
    void session.init();

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && taskMenu) {
        e.preventDefault();
        closeTaskMenu(true);
        return;
      }
      if (e.key === "Escape" && isFullStage && !e.defaultPrevented) {
        if (document.querySelector("dialog[open]")) return;
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
        e.preventDefault();
        closeFullStage();
        return;
      }
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "n" && !e.shiftKey) {
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
        e.preventDefault();
        openNewTask();
      }
    };
    const onContextMenu = (event: MouseEvent) => {
      if (event.defaultPrevented) return;
      const target = event.target;
      if (target instanceof Element && target.closest("input, textarea, a[href], [contenteditable=true]")) return;
      if (window.getSelection()?.isCollapsed === false) return;
      event.preventDefault();
    };
    const closeOutsideMenu = (event: PointerEvent) => {
      if (taskMenu && event.target instanceof Element && !event.target.closest(".task-context-menu")) {
        closeTaskMenu();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    document.addEventListener("contextmenu", onContextMenu);
    document.addEventListener("pointerdown", closeOutsideMenu);
    return () => {
      stopTheme();
      window.removeEventListener(conversationEvent, openLinkedConversation);
      window.removeEventListener("hashchange", readConversationRoute);
      window.removeEventListener("popstate", readConversationRoute);
      window.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("contextmenu", onContextMenu);
      document.removeEventListener("pointerdown", closeOutsideMenu);
      session.close();
    };
  });

  function openMemory(): void {
    session.view = "memory";
    mobileNavOpen = false;
    if (session.connected) {
      void session.perform(() => session.refreshMemory());
    }
  }

  function openNewTask(): void {
    pendingConversation = null;
    if (routedConversation) {
      routedConversation = false;
      window.history.pushState(null, "", window.location.pathname + window.location.search);
    }
    session.newTask();
    mobileNavOpen = false;
  }

  function selectTask(id: string, message: string | null = null): void {
    recordConversationRoute(id);
    if (session.connected) {
      pendingConversation = null;
      session.openTask(id, message);
    } else {
      pendingConversation = conversationId(id);
    }
    mobileNavOpen = false;
  }

  function openSettings(tab?: SettingsTab): void {
    session.openSettings(tab);
    mobileNavOpen = false;
  }
</script>

<svelte:head><title>Polaris</title></svelte:head>

<div
  class="app-shell"
  class:full-stage={isFullStage}
  class:compact-sidebar={session.view === "todos"}
>
  {#if mobileNavOpen}
    <div
      class="sidebar-backdrop open"
      role="presentation"
      onclick={() => (mobileNavOpen = false)}
    ></div>
  {/if}

  <aside class="sidebar" class:open={mobileNavOpen}>
    <div class="sidebar-top">
      <div class="brand-row">
        <button class="brand-link" onclick={openNewTask} title="回到任务起始页">
          <span class="brand-mark-wrap">
            <img class="brand-mark" src={polarisIcon} alt="" />
          </span>
          <span class="brand-name">Polaris</span>
        </button>
        <button
          type="button"
          class="brand-memory-btn"
          class:active={session.view === "memory"}
          onclick={openMemory}
          title="记忆库"
          aria-label="记忆"
        >
          <BrainCircuit size={14} />
          <span>记忆</span>
          {#if memoryNeedsAttention}
            <span class="nav-alert-dot" aria-hidden="true"></span>
          {/if}
        </button>
      </div>

      <button class="new-task-cta" onclick={openNewTask}>
        <span class="new-task-cta-left">
          <Plus size={15} />
          <span>新建任务</span>
        </span>
        <span class="kbd">⌘N</span>
      </button>

      <nav class="nav-tabs adaptive-nav" aria-label="主导航">
        <button
          type="button"
          class:active={session.view === "tasks"}
          class:expanded={!todosFocused}
          class:compact={todosFocused}
          aria-label="任务"
          title="任务"
          onclick={() => {
            session.view = "tasks";
            mobileNavOpen = false;
          }}
        >
          <MessageSquare size={14} />
          {#if !todosFocused}
            <span class="nav-label">任务</span>
          {/if}
          {#if runningCount > 0}
            <span class={todosFocused ? "nav-corner-badge" : "nav-badge"}>
              {runningCount > 99 ? "99+" : runningCount}
            </span>
          {/if}
        </button>
        <button
          type="button"
          class:active={todosFocused}
          class:expanded={todosFocused}
          class:compact={!todosFocused}
          aria-label="待办"
          title={session.openTodoCount > 0 ? `待办（${session.openTodoCount}）` : "待办"}
          onclick={() => {
            session.view = "todos";
            mobileNavOpen = false;
          }}
        >
          <CheckSquare size={14} />
          {#if todosFocused}
            <span class="nav-label">待办</span>
          {/if}
          {#if session.openTodoCount > 0}
            <span
              class={todosFocused ? "nav-badge todo-badge" : "nav-corner-badge todo-badge"}
              aria-hidden="true"
            >
              {session.openTodoCount > 99 ? "99+" : session.openTodoCount}
            </span>
          {/if}
        </button>
      </nav>
    </div>

    {#if rootTasks.length}
      <div class="sidebar-section-header">最近任务</div>
    {/if}

    {#if rootTasks.length > 4}
      <div class="sidebar-search">
        <div class="search-box">
          <span class="search-icon"><Search size={13} /></span>
          <input
            aria-label="筛选任务"
            placeholder="筛选任务或工作区…"
            bind:value={taskQuery}
          />
        </div>
      </div>
    {/if}

    <div class="sidebar-tasks" role="list" aria-label="任务列表">
      {#each filteredTasks as task (task.id)}
        <div class="task-row" role="listitem">
          <button
            class="task-item"
            class:selected={session.view === "tasks" && selectedRoot === task.id}
            onclick={() => selectTask(task.id)}
            oncontextmenu={(event) => openTaskMenu(task, event)}
          >
            <div class="task-item-top">
              <span
                class="status-dot"
                class:running={task.status === "running"}
                class:succeeded={task.status === "succeeded"}
                class:failed={task.status === "failed"}
                class:halted={task.status === "halted"}
              ></span>
              <span class="task-item-title">{task.title || task.goal_text || "图片对话"}</span>
            </div>
            <div class="task-item-meta">
              <span>{taskStatusLabel(task.status)}</span>
            </div>
          </button>
          <button
            class="icon-btn task-actions"
            type="button"
            aria-label={`对话操作：${task.title || task.goal_text || "图片对话"}`}
            aria-haspopup="menu"
            aria-expanded={taskMenu?.task.id === task.id}
            onclick={(event) => openTaskMenu(task, event)}
            oncontextmenu={(event) => openTaskMenu(task, event)}
          >
            <Ellipsis size={15} />
          </button>
        </div>
      {:else}
        {#if taskQuery.trim()}<div class="sidebar-empty">没有匹配的任务</div>{/if}
      {/each}
    </div>

    <div class="sidebar-footer">
      <button
        class="connection-chip"
        onclick={() => openSettings("connection")}
        title="查看或切换工作环境连接"
      >
        <span class="connection-chip-left">
          <span
            class="status-dot"
            class:online={session.connected}
            class:waiting={session.connection === "connecting"}
            class:failed={session.connection === "failed"}
          ></span>
          <span class="connection-chip-name">
            {session.connected
              ? session.connectionName || "本机"
              : session.connection === "connecting"
                ? "正在连接…"
                : "未连接"}
          </span>
        </span>
        <span class="connection-chip-state">
          <ChevronRight size={14} />
        </span>
      </button>
      <button
        type="button"
        class="footer-settings-btn"
        class:active={session.view === "settings"}
        onclick={() => openSettings()}
        title="设置"
        aria-label="设置"
      >
        <Settings size={15} />
      </button>
    </div>
  </aside>

  <main class="main-stage">
    <header class="mobile-topbar">
      <div class="row-gap">
        <button
          class="icon-btn"
          aria-label="打开侧边栏"
          onclick={() => (mobileNavOpen = true)}
        >
          <Menu size={18} />
        </button>
        <span class="brand-name">Polaris</span>
      </div>
      <button class="sm primary" onclick={openNewTask}>
        <Plus size={14} />
        新任务
      </button>
    </header>

    {#if session.error || session.notice}
      <div class="toast-stack" aria-live="polite">
        {#if session.error}
          <div role="alert" class="toast error">
            <span class="toast-icon"><AlertCircle size={16} /></span>
            <span class="toast-body">{session.error}</span>
            <button
              class="icon-btn"
              aria-label="关闭错误"
              onclick={() => (session.error = "")}
            >
              <X size={14} />
            </button>
          </div>
        {/if}
        {#if session.notice}
          <div role="status" class="toast notice">
            <span class="toast-icon"><CheckCircle2 size={16} /></span>
            <span class="toast-body">{session.notice}</span>
            <button
              class="icon-btn"
              aria-label="关闭提示"
              onclick={() => (session.notice = "")}
            >
              <X size={14} />
            </button>
          </div>
        {/if}
      </div>
    {/if}

    {#if session.view === "settings"}
      <SettingsView {session} {theme} onBack={closeFullStage} />
    {:else if session.view === "todos"}
      <ProjectTodos {session} onOpen={selectTask} />
    {:else if session.view === "memory"}
      <MemoryPanel
        snapshot={session.memory}
        settings={session.settings}
        connected={session.connected}
        request={(c) => session.request(c)}
        refresh={(id,more) => session.refreshMemory(id,more)}
        historyRows={session.memoryHistoryRows}
        pageRows={session.memoryPageRows()}
        onOpenSettings={(tab) => openSettings(tab)}
        onBack={closeFullStage}
      />
    {:else}
      <TaskView {session} onOpen={selectTask} />
    {/if}
  </main>
</div>


{#if taskMenu}
  <div class="task-context-menu" role="menu" aria-label="对话操作"
    style:left={`${taskMenu.x}px`} style:top={`${taskMenu.y}px`}>
    <button type="button" class="danger" role="menuitem" bind:this={menuAction}
      onclick={() => taskMenu && chooseTaskAction(taskMenu.task)}>
      {#if activeTask(taskMenu.task)}
        <Square size={14} /> 停止任务
      {:else}
        <Trash2 size={14} /> 移除对话
      {/if}
    </button>
    <button type="button" role="menuitem"
      onclick={() => taskMenu && copyTaskLink(taskMenu.task)}>
      <Link size={14} /> 复制对话链接
    </button>
  </div>
{/if}

<dialog class="delete-dialog" bind:this={deleteDialog} onclose={() => (deleting = null)}
  oncancel={(event) => { if (deleteBusy) event.preventDefault(); }}>
  {#if deleting}
    <form onsubmit={(event) => { event.preventDefault(); void removeConversation(); }}>
      <h2>移除对话</h2>
      <p class="delete-title">{deleting.title || deleting.goal_text || "图片对话"}</p>
      <p class="field-hint">聊天和运行记录将被删除，已经提取的记忆仍可在记忆库中管理。</p>
      {#if deleteError}<p role="alert">{deleteError}</p>{/if}
      <div class="row-gap delete-actions">
        <button type="button" disabled={deleteBusy} onclick={() => deleteDialog.close()}>取消</button>
        <button type="submit" class="danger" disabled={deleteBusy}>移除对话</button>
      </div>
    </form>
  {/if}
</dialog>

<style>
  .task-row { position: relative; }
  .task-row .task-item { padding-right: 37px; }
  button.task-actions {
    position: absolute;
    inset-block-start: 5px;
    inset-inline-end: 4px;
    width: 28px;
    height: 28px;
    opacity: 0;
  }
  .task-row:hover .task-actions, .task-row:focus-within .task-actions,
  .task-actions[aria-expanded=true] { opacity: 1; }
  @media (hover: none) { button.task-actions { opacity: 1; } }
  .task-context-menu {
    position: fixed;
    z-index: 100;
    width: 176px;
    padding: 4px;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--bg-surface);
    box-shadow: var(--shadow-md);
  }
  .task-context-menu button { width: 100%; justify-content: flex-start; }
  .delete-dialog {
    width: min(420px, calc(100vw - 32px));
    padding: 20px;
    border: 1px solid var(--border);
    border-radius: 12px;
    color: var(--text-primary);
    background: var(--bg-surface);
  }
  .delete-dialog::backdrop { background: rgb(0 0 0 / 45%); }
  .delete-dialog form { display: grid; gap: 12px; }
  .delete-title { overflow-wrap: anywhere; }
  .delete-actions { justify-content: flex-end; }
</style>
