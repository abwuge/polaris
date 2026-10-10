<script lang="ts">
  import {
    Plus,
    ArrowUpRight,
    Play,
    Folder,
  } from "@lucide/svelte";
  import { openExternal, type Session } from "../lib/session.svelte";

  import { taskStatusLabel } from "../lib/i18n";
  import TaskWorkspace from "./TaskWorkspace.svelte";
  let { session }: { session: Session } = $props();
  let goal = $state("");
  let workspace = $state("");
  let criteria = $state("");
  let checks = $state("");
  let useMemory = $state(true);
  let busy = $state(false);
  const assistantProvider = $derived(
    session.settings?.assistant.profile_id
      ? session.providers.find(
          (p) => p.profile.id === session.settings?.assistant.profile_id,
        )
      : session.primaryProvider,
  );
  function lines(value: string): string[] {
    return value
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
  }
  async function start(): Promise<void> {
    busy = true;
    await session.perform(() =>
      session.request({
        type: "start_task",
        goal: goal.trim(),
        workspace:
          workspace.trim() || session.settings?.default_workspace || "",
        use_memory: useMemory,
        dod: { criteria: lines(criteria), checks: lines(checks) },
      }),
    );
    busy = false;
  }
</script>

<div class="page tasks-page">
  <header class="page-header">
    <div>
      <span class="eyebrow">WORKSPACE</span>
      <h1>任务</h1>
    </div>
    <button onclick={() => session.clearTask()}><Plus size={16} />新任务</button
    >
  </header>
  {#if !session.connected}<section class="welcome card">
      <span class="large-mark">✦</span>
      <h2>
        {session.connection === "connecting"
          ? "正在连接 Polaris"
          : "连接工作环境"}
      </h2>
      <button class="primary" onclick={() => (session.view = "settings")}
        >连接设置<ArrowUpRight size={16} /></button
      >
    </section>
  {:else if session.settingsError}<section class="welcome card">
      <h2>设置无法载入</h2>
      <button class="primary" onclick={() => (session.view = "settings")}
        >打开设置<ArrowUpRight size={16} /></button
      >
    </section>
  {:else if !session.settings}<p class="empty">正在载入设置…</p>
  {:else if !session.ready}<section class="welcome card">
      <span class="large-mark">✦</span>
      <h2>从一个目标开始</h2>
      <p>连接 API 或 ChatGPT 账号，即可开始工作。</p>
      <button class="primary" onclick={() => (session.view = "settings")}
        >连接模型<ArrowUpRight size={16} /></button
      >
    </section>
  {/if}
  <div class="task-layout">
    <section class="task-main">
      {#if !session.selected}
        <form
          class="card composer"
          onsubmit={(e) => {
            e.preventDefault();
            void start();
          }}
        >
          <h2>你想完成什么？</h2>
          <textarea
            class="goal-input"
            aria-label="任务目标"
            rows="5"
            bind:value={goal}
            placeholder="描述想要的结果"></textarea>
          <label
            ><span><Folder size={14} />工作目录</span><input
              bind:value={workspace}
              placeholder={session.settings?.default_workspace ||
                "/Users/name/project/repo"}
            /></label
          >
          <details>
            <summary>验收与记忆</summary><label
              >验收标准<textarea
                rows="3"
                bind:value={criteria}
                placeholder="每行一项"></textarea></label
            ><label
              >检查命令<textarea
                rows="3"
                bind:value={checks}
                placeholder="每行一个命令"></textarea></label
            ><label class="toggle"
              ><input
                type="checkbox"
                bind:checked={useMemory}
              />使用长期记忆</label
            >
          </details>
          {#if assistantProvider?.account?.plan_enabled}<div
              class="plan-usage"
            >
              <span
                >使用 ChatGPT 订阅 · {assistantProvider.account
                  .email}</span
              ><button
                class="text-button"
                type="button"
                onclick={() =>
                  openExternal("https://chatgpt.com/settings/usage")}
                >查看用量</button
              >
            </div>{/if}
          <div class="form-footer">
            <span class="muted"
              >{session.settings?.assistant.model_override ||
                assistantProvider?.profile.default_model ||
                ""}</span
            ><button
              type="submit"
              class="primary"
              disabled={!session.ready ||
                !goal.trim() ||
                !(workspace.trim() || session.settings?.default_workspace) ||
                busy}><Play size={15} />{busy ? "正在启动" : "开始任务"}</button
            >
          </div>
        </form>
      {:else}
        {#key session.selected}<TaskWorkspace {session} />{/key}
      {/if}
    </section>
    <aside class="task-history">
      <div class="row-between">
        <h3>最近任务</h3>
        <span class="muted">{session.tasks.length}</span>
      </div>
      {#each session.tasks as task (task.id)}<button
          class:selected={session.selected === task.id}
          onclick={() => session.openTask(task.id)}
          ><span
            class="history-status"
            class:running={task.status === "running"}
          ></span><strong>{task.goal_text}</strong><small
            >{taskStatusLabel(task.status)}</small
          ></button
        >{:else}<p class="empty">暂无任务</p>{/each}
    </aside>
  </div>
</div>
