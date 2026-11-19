<script lang="ts">
  import { onMount } from "svelte";
  import {
    ListTodo,
    BrainCircuit,
    Settings,
    Plus,
    X,
    Search,
    Sun,
    Moon,
    Monitor,
    Menu,
    AlertCircle,
    CheckCircle2,
    ChevronRight,
  } from "@lucide/svelte";
  import { Session } from "./lib/session.svelte";
  import { Theme, type ThemeMode } from "./lib/theme.svelte";
  import { taskStatusLabel } from "./lib/i18n";
  import TaskView from "./components/TaskView.svelte";
  import SettingsView from "./components/SettingsView.svelte";
  import MemoryPanel from "./MemoryPanel.svelte";

  const session = new Session();
  const theme = new Theme();

  let taskQuery = $state("");
  let mobileNavOpen = $state(false);

  const runningCount = $derived(
    session.tasks.filter((t) => t.status === "running").length,
  );

  const filteredTasks = $derived(
    taskQuery.trim()
      ? session.tasks.filter((t) =>
          `${t.goal_text} ${t.branch} ${t.workspace}`
            .toLowerCase()
            .includes(taskQuery.trim().toLowerCase()),
        )
      : session.tasks,
  );

  $effect(() => {
    const currentNotice = session.notice;
    if (!currentNotice) return;
    const timer = window.setTimeout(() => {
      if (session.notice === currentNotice) session.notice = "";
    }, 5000);
    return () => window.clearTimeout(timer);
  });

  onMount(() => {
    const stopTheme = theme.listen();
    void session.init();

    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "n" && !e.shiftKey) {
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
        e.preventDefault();
        session.newTask();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      stopTheme();
      window.removeEventListener("keydown", onKeyDown);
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
    session.newTask();
    mobileNavOpen = false;
  }

  function selectTask(id: string): void {
    session.openTask(id);
    mobileNavOpen = false;
  }

  function openSettings(
    tab?: "models" | "execution" | "context" | "memory" | "appearance" | "connection",
  ): void {
    session.openSettings(tab);
    mobileNavOpen = false;
  }

  function cycleTheme(): void {
    const order: ThemeMode[] = ["system", "dark", "light"];
    const next = order[(order.indexOf(theme.mode) + 1) % order.length];
    theme.setMode(next);
  }

  const themeTitle = $derived(
    theme.mode === "system"
      ? "外观：跟随系统（点击切换）"
      : theme.mode === "dark"
        ? "外观：深色模式（点击切换）"
        : "外观：浅色模式（点击切换）",
  );
</script>

<svelte:head><title>Polaris</title></svelte:head>

<div class="app-shell">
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
            <img class="brand-mark" src="./polaris-icon.png" alt="" />
          </span>
          <span class="brand-name">Polaris</span>
        </button>
        <div class="row-gap">
          <button
            class="icon-btn"
            onclick={cycleTheme}
            title={themeTitle}
            aria-label={themeTitle}
          >
            {#if theme.mode === "dark"}
              <Moon size={15} />
            {:else if theme.mode === "light"}
              <Sun size={15} />
            {:else}
              <Monitor size={15} />
            {/if}
          </button>
        </div>
      </div>

      <button class="new-task-cta" onclick={openNewTask}>
        <span class="new-task-cta-left">
          <Plus size={15} />
          <span>新建任务</span>
        </span>
        <span class="kbd">⌘N</span>
      </button>

      <nav class="nav-tabs" aria-label="主导航">
        <button
          class:active={session.view === "tasks"}
          onclick={() => {
            session.view = "tasks";
            mobileNavOpen = false;
          }}
        >
          <ListTodo size={14} />
          <span>任务</span>
          {#if runningCount > 0}
            <span class="nav-badge">{runningCount}</span>
          {/if}
        </button>
        <button class:active={session.view === "memory"} onclick={openMemory}>
          <BrainCircuit size={14} />
          <span>记忆</span>
        </button>
        <button
          class:active={session.view === "settings"}
          onclick={() => openSettings()}
        >
          <Settings size={14} />
          <span>设置</span>
        </button>
      </nav>
    </div>

    <div class="sidebar-section-header">
      <span>最近任务</span>
      <span class="tabular">{session.tasks.length}</span>
    </div>

    {#if session.tasks.length > 4}
      <div class="sidebar-search">
        <div class="search-box">
          <span class="search-icon"><Search size={13} /></span>
          <input
            aria-label="筛选任务"
            placeholder="筛选任务或分支…"
            bind:value={taskQuery}
          />
        </div>
      </div>
    {/if}

    <div class="sidebar-tasks" role="list" aria-label="任务列表">
      {#each filteredTasks as task (task.id)}
        <button
          class="task-item"
          class:selected={session.view === "tasks" && session.selected === task.id}
          onclick={() => selectTask(task.id)}
        >
          <div class="task-item-top">
            <span
              class="status-dot"
              class:running={task.status === "running"}
              class:succeeded={task.status === "succeeded"}
              class:failed={task.status === "failed"}
              class:halted={task.status === "halted"}
            ></span>
            <span class="task-item-title">{task.goal_text}</span>
          </div>
          <div class="task-item-meta">
            <span>{taskStatusLabel(task.status)}</span>
            {#if task.branch}
              <span class="task-item-branch">{task.branch}</span>
            {/if}
          </div>
        </button>
      {:else}
        <div class="sidebar-empty">
          {#if taskQuery.trim()}
            没有匹配 “{taskQuery.trim()}” 的任务
          {:else if session.connected}
            还没有任务记录<br />点击上方“新建任务”开始
          {:else}
            连接工作环境后显示任务
          {/if}
        </div>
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
      <SettingsView {session} {theme} />
    {:else if session.view === "memory"}
      <MemoryPanel
        snapshot={session.memory}
        settings={session.settings}
        connected={session.connected}
        request={(c) => session.request(c)}
        refresh={(id) => session.refreshMemory(id)}
        onOpenSettings={(tab) => openSettings(tab)}
      />
    {:else}
      <TaskView {session} />
    {/if}
  </main>
</div>
