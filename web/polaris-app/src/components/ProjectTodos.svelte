<script lang="ts">
  import type { ProjectTodo } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import Markdown from "./Markdown.svelte";
  import WorkspacePicker from "./WorkspacePicker.svelte";

  let { session, onOpen }: { session: Session; onOpen: (task: string, message: string | null) => void } = $props();
  let choice = $state<{ profile: string; path: string } | null>(null);
  const workspace = $derived(choice?.profile === session.connectionProfileId ? choice.path :
    session.tasks.find((task) => task.id === session.selected)?.workspace || session.tasks[0]?.workspace || session.settings?.default_workspace || "");
  let todos = $state<ProjectTodo[]>([]);
  let title = $state("");
  let description = $state("");
  let editing = $state<ProjectTodo | null>(null);
  let submission: { id: string; key: string } | null = null;
  let busy = $state(false);
  let loading = $state(false);
  let error = $state("");
  let loadVersion = 0;

  async function load(path: string): Promise<void> {
    const version = ++loadVersion;
    loading = true;
    try {
      const response = await session.request({ type: "list_project_todos", workspace: path });
      if (version === loadVersion && response.type === "project_todos") todos = response.todos;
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
    if (path && connected) void load(path);
    else loading = false;
    return () => { ++loadVersion; };
  });

  function reset(): void {
    title = "";
    description = "";
    editing = null;
    submission = null;
  }

  async function save(): Promise<void> {
    if (!title.trim() || !workspace || busy) return;
    const path = workspace;
    const profile = session.connectionProfileId;
    busy = true;
    error = "";
    try {
      if (editing) {
        await session.request({ type: "update_project_todo", id: editing.id, title, description, closed: editing.closed });
      } else {
        const key = JSON.stringify([profile, path, title, description]);
        if (submission?.key !== key) submission = { id: crypto.randomUUID(), key };
        await session.request({ type: "create_project_todo", todo: { id: submission.id, workspace: path, title, description, source: null, closed: false } });
      }
      if (workspace === path && session.connectionProfileId === profile) { reset(); await load(path); }
    } catch (cause) { error = String(cause); }
    finally { busy = false; }
  }

  async function update(todo: ProjectTodo): Promise<void> {
    const path = workspace;
    const profile = session.connectionProfileId;
    busy = true;
    error = "";
    try {
      await session.request({ type: "update_project_todo", id: todo.id, title: todo.title, description: todo.description, closed: !todo.closed });
      if (workspace === path && session.connectionProfileId === profile) { reset(); await load(path); }
    } catch (cause) { error = String(cause); }
    finally { busy = false; }
  }

  async function start(todo: ProjectTodo): Promise<void> {
    busy = true;
    error = "";
    try {
      const response = await session.request({ type: "start_project_todo", id: todo.id, request_id: crypto.randomUUID() });
      if (response.type === "task_started") onOpen(response.task_id, null);
    } catch (cause) { error = String(cause); }
    finally { busy = false; }
  }
</script>

<section class="todo-page" aria-label="项目待办">
  <header>
    <h1>项目待办</h1>
    <WorkspacePicker {session} current={workspace} onChoose={(path) => { reset(); choice = { profile: session.connectionProfileId, path }; }} />
    {#if workspace}<small>{workspace}</small>{/if}
  </header>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if !workspace || !session.connected}
    <p>{session.connected ? "请选择项目目录。" : "连接 Polaris 后可以查看项目待办。"}</p>
  {:else}
    <form onsubmit={(event) => { event.preventDefault(); void save(); }}>
      <label>标题 <input bind:value={title} maxlength="120" required /></label>
      <label>说明 <textarea bind:value={description} rows="3"></textarea></label>
      <div class="actions">
        <button class="primary" type="submit" disabled={busy}>{editing ? "保存修改" : "登记待办"}</button>
        {#if editing}<button type="button" onclick={reset}>取消编辑</button>{/if}
      </div>
    </form>
    {#if loading}<p>正在加载…</p>
    {:else if !todos.length}<p>这个项目还没有待办。</p>{/if}
    {#each todos as todo (todo.id)}
      <article>
        <h2>{todo.title}{#if todo.closed} <small>已关闭</small>{/if}</h2>
        {#if todo.description}<Markdown text={todo.description} />{/if}
        <div class="actions">
          {#if todo.source}
            {@const source = todo.source}
            <button onclick={() => onOpen(source.task_id, source.message_id)}>{source.message_id ? "查看来源消息" : "查看来源会话"}</button>
          {/if}
          <button disabled={busy} onclick={() => { editing = todo; title = todo.title; description = todo.description; }}>编辑</button>
          <button disabled={busy} onclick={() => update(todo)}>{todo.closed ? "重新打开" : "关闭待办"}</button>
          {#if !todo.closed}<button disabled={busy || session.updating} onclick={() => start(todo)}>转为执行任务</button>{/if}
        </div>
      </article>
    {/each}
  {/if}
</section>

<style>
  .todo-page { width: min(100%, 760px); margin: 0 auto; padding: 24px; overflow: auto; min-height: 0; }
  header, form, label { display: grid; gap: 8px; }
  header { justify-items: start; }
  form, article { padding-block: 16px; border-bottom: 1px solid var(--border); }
  h2 { font-size: 1rem; }
  .actions { display: flex; flex-wrap: wrap; gap: 8px; }
  small, p, h2 { overflow-wrap: anywhere; }
</style>
