<script lang="ts">
  import {
    Plus,
    ArrowUpRight,
    Play,
    Square,
    Folder,
    Send,
  } from "@lucide/svelte";
  import { openExternal, type Session } from "../lib/session.svelte";
  import type { EventKind, AgentRole } from "../lib/protocol/generated";
  import { taskStatusLabel, roleLabel, interventionLabel } from "../lib/i18n";
  import RoleCard from "./RoleCard.svelte";
  let { session }: { session: Session } = $props();
  let goal = $state("");
  let workspace = $state("");
  let criteria = $state("");
  let checks = $state("");
  let useMemory = $state(true);
  let busy = $state(false);
  let feedback = $state("");
  let role = $state<AgentRole>("goal_keeper");
  const roles: AgentRole[] = [
    "executor",
    "quality_gate",
    "goal_keeper",
    "tech_director",
  ];
  const active = $derived(session.status === "running");
  const history = $derived([...session.events].reverse());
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
  async function guide(): Promise<void> {
    busy = true;
    const ok = await session.perform(
      () =>
        session.request({
          type: "give_feedback",
          task_id: session.selected!,
          kind: `role:${role}`,
          note: feedback.trim(),
        }),
      "补充已发送",
    );
    if (ok) feedback = "";
    busy = false;
  }
  function summary(kind: EventKind): string {
    switch (kind.type) {
      case "role_activity":
        return kind.summary;
      case "tool_call":
        return `${kind.tool}: ${kind.error ?? kind.command ?? kind.file ?? "完成"}`;
      case "self_report":
        return kind.current_action;
      case "anomaly_signal":
        return kind.details;
      case "intervention_applied":
        return "目标守护已作出决策";
      case "checkpoint_created":
        return `已保存检查点 ${kind.checkpoint_id.slice(0, 8)}`;
      case "executor_exited":
        return `${kind.reason} · 退出码 ${kind.exit_code}`;
    }
  }
  function eventTitle(kind: EventKind): string {
    return kind.type === "role_activity"
      ? roleLabel(kind.role)
      : (
          {
            tool_call: "工具",
            self_report: "进展",
            anomaly_signal: "异常",
            intervention_applied: "决策",
            checkpoint_created: "检查点",
            executor_exited: "执行结束",
          } as Record<string, string>
        )[kind.type];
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
          {#if session.primaryProvider?.account?.plan_enabled}<div
              class="plan-usage"
            >
              <span
                >使用 ChatGPT 订阅 · {session.primaryProvider.account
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
              >{session.settings?.executor.model_override ||
                session.primaryProvider?.profile.default_model ||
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
        <section class="card task-overview">
          <div class="row-between">
            <span class:running={active} class="status-badge"
              >{taskStatusLabel(session.status)}</span
            >{#if active}<button
                disabled={busy}
                onclick={() =>
                  session.send({
                    type: "stop_task",
                    task_id: session.selected!,
                  })}><Square size={13} />停止</button
              >{/if}
          </div>
          <h2>{session.goal}</h2>
          <div class="task-meta">
            <code>{session.branch}</code><span>{session.progress.steps} 步</span
            ><span>{session.progress.tokens_used.toLocaleString()} tokens</span
            ><span>{session.progress.wall_clock_secs} 秒</span>
          </div>
          <div
            class="budget-track"
            aria-label={`已用预算 ${session.progress.pct_used}%`}
          >
            <span style={`width:${session.progress.pct_used}%`}></span>
          </div>
        </section>
        <div class="role-grid">
          {#each roles as id}<RoleCard
              {id}
              events={session.events}
              selected={role === id}
              onclick={() => (role = id)}
            />{/each}
        </div>
        {#if active}<form
            class="card feedback"
            onsubmit={(e) => {
              e.preventDefault();
              void guide();
            }}
          >
            <div class="row-between">
              <h3>补充方向</h3>
              <select aria-label="接收角色" bind:value={role}
                >{#each roles as id}<option value={id}>{roleLabel(id)}</option
                  >{/each}</select
              >
            </div>
            <textarea
              aria-label="补充内容"
              rows="3"
              bind:value={feedback}
              placeholder="补充约束、发现或调整目标"></textarea>
            <div class="form-footer">
              <label class="toggle"
                ><input
                  type="checkbox"
                  checked={session.taskMemory}
                  onchange={(e) =>
                    session.send({
                      type: "set_task_memory",
                      task_id: session.selected!,
                      enabled: e.currentTarget.checked,
                    })}
                />使用长期记忆</label
              ><button
                class="primary"
                type="submit"
                disabled={!feedback.trim() || busy}
                ><Send size={15} />发送</button
              >
            </div>
          </form>{/if}
        {#if session.decisions.length}<section class="card">
            <h3>目标决策</h3>
            {#each session.decisions as d}<article class="decision">
                <span class="status-badge">{interventionLabel(d.level)}</span>
                <p>{d.rationale}</p>
                {#if d.instruction}<p>{d.instruction}</p>{/if}
              </article>{/each}
          </section>{/if}
        <section class="card">
          <h3>活动</h3>
          <div class="timeline">
            {#each history as event (event.seq)}<details class="timeline-item">
                <summary
                  ><span>{eventTitle(event.kind)}</span>
                  <p>{summary(event.kind)}</p></summary
                >
                <pre>{JSON.stringify(event.kind, null, 2)}</pre>
              </details>{:else}<p class="empty">等待运行结果</p>{/each}
          </div>
        </section>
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
