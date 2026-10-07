<script lang="ts">
  import { onMount } from "svelte";
  import {
    Sparkles,
    ListTodo,
    BrainCircuit,
    Settings,
    Sun,
    Moon,
    X,
  } from "@lucide/svelte";
  import { Session } from "./lib/session.svelte";
  import TaskView from "./components/TaskView.svelte";
  import SettingsView from "./components/SettingsView.svelte";
  import MemoryPanel from "./MemoryPanel.svelte";
  const session = new Session();
  let theme = $state(
    document.documentElement.dataset.theme === "light" ? "light" : "dark",
  );
  onMount(() => {
    void session.init();
    return () => session.close();
  });
  function toggleTheme(): void {
    theme = theme === "light" ? "dark" : "light";
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("polaris.theme", theme);
  }
  function openMemory(): void {
    session.view = "memory";
    void session.perform(() => session.refreshMemory());
  }
</script>

<svelte:head><title>Polaris</title></svelte:head>
<div class="app-shell">
  <aside class="sidebar">
    <div class="brand">
      <span class="brand-mark"><Sparkles size={22} /></span><strong
        >Polaris</strong
      >
    </div>
    <nav aria-label="主导航">
      <button
        class:active={session.view === "tasks"}
        onclick={() => (session.view = "tasks")}
        ><ListTodo size={18} />任务</button
      >
      <button class:active={session.view === "memory"} onclick={openMemory}
        ><BrainCircuit size={18} />记忆</button
      >
      <button
        class:active={session.view === "settings"}
        onclick={() => (session.view = "settings")}
        ><Settings size={18} />设置</button
      >
    </nav>
    <div class="sidebar-bottom">
      <span class="connection-label"
        ><i class:online={session.connected}></i>{session.connected
          ? session.connectionName
          : session.connection === "connecting"
            ? "连接中"
            : "未连接"}</span
      ><button class="icon-button" aria-label="切换主题" onclick={toggleTheme}
        >{#if theme === "dark"}<Sun size={17} />{:else}<Moon
            size={17}
          />{/if}</button
      >
    </div>
  </aside>
  <main>
    {#if session.error}<div role="alert" class="banner error">
        <span>{session.error}</span><button
          class="icon-button"
          aria-label="关闭错误"
          onclick={() => (session.error = "")}><X size={16} /></button
        >
      </div>{/if}
    {#if session.notice}<div role="status" class="banner">
        <span>{session.notice}</span><button
          class="icon-button"
          aria-label="关闭提示"
          onclick={() => (session.notice = "")}><X size={16} /></button
        >
      </div>{/if}
    {#if session.view === "settings"}<SettingsView {session} />
    {:else if session.view === "memory" && session.settings}<MemoryPanel
        snapshot={session.memory}
        settings={session.settings}
        connected={session.connected}
        request={(c) => session.request(c)}
        refresh={(id) => session.refreshMemory(id)}
      />
    {:else}<TaskView {session} />{/if}
  </main>
</div>
