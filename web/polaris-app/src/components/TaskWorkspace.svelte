<script lang="ts">
  import {
    Square,
    Clock,
    Cpu,
    Footprints,
    Users,
    Activity,
  } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import type { AgentId, ChatMessage } from "../lib/protocol/generated";
  import { connectionDetailLabel, roleLabel, taskStatusLabel } from "../lib/i18n";
  import { formatDuration, formatTokens } from "../lib/format";
  import { inRole, conversationKey, memberLabel } from "../lib/chat";
  import RoleTree from "./RoleTree.svelte";
  import ActivityFeed from "./ActivityFeed.svelte";
  import ChatThread from "./ChatThread.svelte";
  import TaskMemoryToggle from "./TaskMemoryToggle.svelte";

  let { session }: { session: Session } = $props();

  let activeChannel = $state("all");
  let panel = $state<"team" | "activity" | null>(null);
  let retrying = $state(false);
  let retryError = $state("");
  let stopRequestedFor = $state<AgentId | null>(null);

  const assistant = $derived(
    session.agents.find((agent) => agent.role === "assistant" && agent.parent_id === null),
  );
  const result = $derived(assistant?.status === "succeeded" ? assistant.result : "");
  const deliveredMessage = $derived(
    result && assistant && !session.messages.some(message => message.kind === "delivery")
      ? session.messages.filter((message) =>
          message.sender.type === "role" &&
          message.sender.role === assistant.id &&
          message.kind === "reply" &&
          message.reply_to === null &&
          message.content === result,
        ).at(-1)
      : undefined,
  );
  const roleName = (id: AgentId) => memberLabel(session.agents, id);

  const selectedAgent = $derived<AgentId | null>(
    activeChannel.startsWith("role:")
      ? (activeChannel.slice(5) as AgentId)
      : null,
  );

  const selectedChild = $derived(session.agents.find((node) =>
    node.id === selectedAgent && node.parent_id !== null &&
    (node.status === "running" || node.status === "waiting")
  ));

  $effect(() => {
    if (stopRequestedFor && !session.agents.some((node) =>
      node.id === stopRequestedFor && (node.status === "running" || node.status === "waiting")
    )) stopRequestedFor = null;
  });

  async function stopSelectedChild(): Promise<void> {
    const taskId = session.selected;
    const agentId = selectedChild?.id;
    if (!taskId || !agentId || stopRequestedFor === agentId) return;
    stopRequestedFor = agentId;
    const requested = await session.perform(
      () => session.request({ type: "stop_agent", task_id: taskId, agent_id: agentId }),
      "已请求停止子角色",
    );
    if (!requested && stopRequestedFor === agentId) stopRequestedFor = null;
  }

  $effect(() => {
    if (
      selectedAgent &&
      !session.agents.some((n) => n.id === selectedAgent)
    ) {
      activeChannel = "all";
    }
  });

  function isInteraction(message: ChatMessage): boolean {
    return message.kind === "delivery" ||
      message.kind === "message" ||
      message.kind === "handoff" ||
      (message.kind === "reply" &&
        (message.reply_to !== null || message.id === deliveredMessage?.id));
  }

  $effect(() => {
    if (session.sourceMessage) activeChannel = "all";
  });

  const chatSession = $derived(selectedAgent ? session.forMemberChat() : session);

  const groupMessages = $derived.by(() => {
    const groupPosts = new Set(session.messages.filter((message) =>
      message.kind === "message" && !message.private,
    ).map((message) => message.id));
    return session.messages.filter((message) => {
      if (!isInteraction(message)) return false;
      if (message.kind === "message") return groupPosts.has(message.id);
      return message.reply_to === null || groupPosts.has(message.reply_to);
    });
  });

  const groupChannels = $derived([
    ...new Set(groupMessages.map(conversationKey).filter((key) => key.includes(","))),
  ]);

  const activeMessages = $derived.by(() => {
    if (activeChannel === "all") return groupMessages;
    if (selectedAgent) {
      return session.messages.filter((message) =>
        isInteraction(message)
          ? inRole(message, selectedAgent)
          : message.sender.type === "role" && message.sender.role === selectedAgent,
      );
    }
    return groupMessages.filter((message) =>
      conversationKey(message) === activeChannel ||
      (message.reply_to &&
        conversationKey(
          groupMessages.find((parent) => parent.id === message.reply_to) ?? message,
        ) === activeChannel),
    );
  });

  const activeTitle = $derived.by(() => {
    if (activeChannel === "all") return "全体成员群聊";
    return selectedAgent ? roleName(selectedAgent) : channelLabel(activeChannel);
  });

  function channelLabel(key: string): string {
    const roles = key.split(",") as AgentId[];
    if (roles.length === session.agents.length && roles.length > 0) {
      return "全体交流";
    }
    if (roles.length === 2) {
      return `${roles.map(roleName).join(" ↔ ")}`;
    }
    return `工作群 · ${roles.map(roleName).join("、")}`;
  }

  function selectAgent(id: AgentId): void {
    activeChannel = `role:${id}`;
    panel = null;
  }

  function selectChannel(ch: string): void {
    activeChannel = ch;
    panel = null;
  }

  async function recoverTask(): Promise<void> {
    const taskId = session.selected;
    if (!taskId || !session.ready || retrying) return;
    retrying = true;
    retryError = "";
    try {
      await session.request({ type: session.status === "failed" ? "retry_task" : "resume_task", request_id: crypto.randomUUID(), task_id: taskId });
    } catch (error) {
      retryError = connectionDetailLabel(error instanceof Error ? error.message : String(error));
    } finally {
      retrying = false;
    }
  }
</script>

<div class="workspace">
  <header class="ws-header">
    <div class="ws-header-main">
      <div class="ws-title-row">
        <span
          class="pill"
          class:running={session.status === "running"}
          class:succeeded={session.status === "succeeded"}
          class:failed={session.status === "failed"}
          class:halted={session.status === "halted"}
        >
          <span
            class="status-dot"
            class:running={session.status === "running"}
            class:succeeded={session.status === "succeeded"}
            class:failed={session.status === "failed"}
            class:halted={session.status === "halted"}
          ></span>
          {taskStatusLabel(session.status)}
        </span>
        <h2 class="ws-goal" title={session.taskTitle || session.goal}>
          {session.taskTitle || session.goal || (session.initialImages.length ? "图片对话" : "正在载入任务…")}
        </h2>
      </div>
    </div>

    <div class="ws-header-actions">
      {#if activeChannel !== "all" || panel}
        <button type="button" class="sm" onclick={() => selectChannel("all")}>返回群聊</button>
      {/if}
      <button type="button" class="sm" aria-pressed={panel === "team"}
        onclick={() => panel = panel === "team" ? null : "team"}>
        <Users size={14} /> 成员
      </button>
      <button type="button" class="sm" aria-pressed={panel === "activity"}
        onclick={() => panel = panel === "activity" ? null : "activity"}>
        <Activity size={14} /> 运行详情
      </button>

      {#if session.settings?.memory.enabled && session.taskMemory !== null}
        <TaskMemoryToggle enabled={session.taskMemory} disabled={!session.connected}
          ontoggle={(enabled) => session.setTaskMemory(session.selected!, enabled)} />
      {/if}

      {#if session.status === "running" && selectedChild}
        <button type="button" class="danger sm" disabled={!session.connected || stopRequestedFor === selectedChild.id}
          onclick={stopSelectedChild}>
          <Square size={12} />
          <span>{stopRequestedFor === selectedChild.id ? "正在停止…" : "停止子角色"}</span>
        </button>
      {/if}
      {#if session.status === "running"}
        <button
          type="button"
          class="danger sm"
          onclick={() =>
            session.send({ type: "stop_task", task_id: session.selected! })}
        >
          <Square size={12} />
          <span>停止任务</span>
        </button>
      {:else if (session.status === "aborted" || session.status === "halted") && session.ready}
        <button type="button" class="sm" disabled={retrying} onclick={recoverTask}>
          {retrying ? "正在继续…" : "继续任务"}
        </button>
      {/if}
    </div>
    {#if (session.status === "aborted" || session.status === "halted") && retryError}
      <p role="alert">无法继续任务：{retryError}</p>
    {/if}
  </header>

  <div class="ws-split" class:with-panel={panel !== null}>
    {#if panel}
      <aside class="ws-left">
        <div class="ws-left-scroll">
          {#if panel === "team"}
            <RoleTree
              nodes={session.agents}
              events={session.events}
              messages={session.messages}
              selected={selectedAgent}
              onselect={selectAgent}
            />
            {#each groupChannels as key}
              <button type="button" class="sm" onclick={() => selectChannel(key)}>{channelLabel(key)}</button>
            {/each}
          {:else}
            <div class="ws-metrics">
              <span class="metric-chip tabular">
                <Footprints size={12} />
                <span>{session.progress.steps} 步</span>
              </span>
              <span class="metric-chip tabular">
                <Cpu size={12} />
                <span title="本轮预算用量，包含可取得的检索开销">{formatTokens(session.progress.tokens_used)} 本轮 tokens</span>
              </span>
              <span class="metric-chip tabular">
                <Clock size={12} />
                <span>{formatDuration(session.progress.wall_clock_secs)}</span>
              </span>
              <span class="metric-chip tabular" title="累计已记录业务模型用量，不等于供应商账单">
                <span>{formatTokens(session.progress.recorded_usage.input_tokens + session.progress.recorded_usage.output_tokens)} 累计 tokens</span>
              </span>
              {#if session.progress.pct_used > 0}
                <span class="budget-meter" title={`预算已使用 ${Math.round(session.progress.pct_used)}%`}>
                  <span class="budget-bar">
                    <span
                      class="budget-fill"
                      style={`width: ${Math.min(100, Math.max(2, session.progress.pct_used))}%`}
                    ></span>
                  </span>
                  <span class="tabular">{Math.round(session.progress.pct_used)}%</span>
                </span>
              {/if}
            </div>
            <div class="ws-metrics" aria-label="累计模型用量">
              <span class="metric-chip tabular">输入 {formatTokens(session.progress.recorded_usage.input_tokens)}</span>
              <span class="metric-chip tabular">输出 {formatTokens(session.progress.recorded_usage.output_tokens)}</span>
              <span class="metric-chip tabular">缓存 {formatTokens(session.progress.recorded_usage.cached_input_tokens)}</span>
              {#if session.progress.recorded_usage.input_tokens_without_cache_breakdown > 0}
                <span class="metric-chip tabular" title="这些输入没有提供缓存命中量，不能视为未缓存">缓存未知 {formatTokens(session.progress.recorded_usage.input_tokens_without_cache_breakdown)}</span>
              {/if}
            </div>
            {#if session.taskModels.length}
              <details class="disclosure">
                <summary>任务模型分配</summary>
                <dl class="disclosure-body">
                  {#each session.taskModels as assignment (assignment.role)}
                    <dt>{assignment.role === "reflection" ? "记忆反思" : roleLabel(assignment.role)}</dt>
                    <dd>{assignment.model} · {session.providers.find((p) => p.profile.id === assignment.connection_id)?.profile.name ?? assignment.connection_id}</dd>
                  {/each}
                </dl>
              </details>
            {/if}
            <ActivityFeed
              nodes={session.agents}
              events={session.events}
              decisions={session.decisions}
            />
          {/if}
        </div>
      </aside>
    {/if}

    <section class="ws-right">
      <div class="ws-chat-host">
        {#key activeChannel}
          <ChatThread
            session={chatSession}
            role={selectedAgent}
            title={activeTitle}
            initialMessage={activeChannel === "all" ? session.goal : ""}
            initialImages={activeChannel === "all" ? session.initialImages : []}
            result={activeChannel === "all" && !session.messages.some(message => message.kind === "delivery") && !deliveredMessage ? result : ""}
            failedTask={session.status === "failed"}
            failure={assistant?.result || ""}
            {retrying}
            {retryError}
            onretry={recoverTask}
            messages={activeMessages}
          />
        {/key}
      </div>
    </section>
  </div>
</div>

<style>
  .workspace {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }

  /* Top Command Header */
  .ws-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 13px 20px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .ws-header-main {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 7px;
  }

  .ws-title-row {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }

  .ws-goal {
    font-size: 15.5px;
    font-weight: 620;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-primary);
  }

  .ws-metrics {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 12px;
    font-size: 12px;
    color: var(--text-muted);
  }

  .metric-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }

  .budget-meter {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11.5px;
  }

  .budget-bar {
    width: 54px;
    height: 5px;
    border-radius: 99px;
    background: var(--bg-elevated);
    overflow: hidden;
  }

  .budget-fill {
    display: block;
    height: 100%;
    background: var(--accent);
    border-radius: 99px;
  }

  .ws-header-actions {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-shrink: 0;
  }

  .ws-split {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    overflow: hidden;
  }

  .ws-split.with-panel {
    grid-template-columns: minmax(270px, 340px) minmax(0, 1fr);
  }

  .ws-left {
    display: flex;
    flex-direction: column;
    min-height: 0;
    border-right: 1px solid var(--border-subtle);
    background: var(--bg-rail);
  }

  .ws-left-scroll {
    flex: 1;
    overflow-y: auto;
    padding: 14px 12px 24px;
  }

  /* Right Chat Pane */
  .ws-right {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .ws-chat-host {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  @media (max-width: 900px) {
    .ws-split.with-panel { grid-template-columns: minmax(0, 1fr); }
    .with-panel .ws-right { display: none; }
  }

  @media (max-width: 700px) {
    .ws-header {
      flex-direction: column;
      align-items: stretch;
      padding: 12px 14px;
    }
    .ws-header-actions {
      flex-wrap: wrap;
      justify-content: space-between;
    }
  }
</style>
