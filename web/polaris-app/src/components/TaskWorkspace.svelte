<script lang="ts">
  import {
    Square,
    Clock,
    Cpu,
    Footprints,
    Users,
    Activity,
    Hash,
    X,
  } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import type { AgentId } from "../lib/protocol/generated";
  import { connectionDetailLabel, roleLabel, taskStatusLabel } from "../lib/i18n";
  import { formatDuration, formatTokens } from "../lib/format";
  import {
    assistantMainMessages,
    conversationKey,
    findMessageChannel,
    memberLabel,
    memberMessages,
    publicGroupMessages,
    rootAssistant,
  } from "../lib/chat";
  import RoleTree from "./RoleTree.svelte";
  import ActivityFeed from "./ActivityFeed.svelte";
  import ChatThread from "./ChatThread.svelte";
  import TaskMemoryToggle from "./TaskMemoryToggle.svelte";

  let { session, onOpen }: { session: Session; onOpen: (id: string) => void } = $props();
  const ownTask = $derived(session.tasks.find((task) => task.id === session.selected));
  const parentTask = $derived(session.tasks.find((task) => task.id === ownTask?.owner?.task_id));
  const ownedTasks = $derived(session.tasks.filter((task) => task.owner?.task_id === session.selected));
  let showTreeUsage = $state(true);
  const displayedUsage = $derived(showTreeUsage ? session.progress.subtree_usage : session.progress.recorded_usage);

  let activeChannel = $state("assistant");
  let panel = $state<"team" | "activity" | null>(null);
  let retrying = $state(false);
  let retryError = $state("");
  let stopRequestedFor = $state<AgentId | null>(null);

  const assistant = $derived(rootAssistant(session.agents));
  const hasTeam = $derived(session.agents.length > 1 || ownedTasks.length > 0);
  const result = $derived(assistant?.status === "succeeded" ? assistant.result : "");
  const deliveredMessage = $derived(
    result && assistant && !session.messages.some((message) => message.kind === "delivery")
      ? session.messages
          .filter(
            (message) =>
              message.sender.type === "role" &&
              message.sender.role === assistant.id &&
              message.kind === "reply" &&
              message.reply_to === null &&
              message.content === result,
          )
          .at(-1)
      : undefined,
  );
  const roleName = (id: AgentId) => memberLabel(session.agents, id);

  const selectedDmAgent = $derived<AgentId | null>(
    activeChannel.startsWith("role:") ? (activeChannel.slice(5) as AgentId) : null,
  );

  const activeAgentId = $derived<AgentId | null>(
    activeChannel === "assistant"
      ? (assistant?.id ?? null)
      : selectedDmAgent,
  );

  const activeAgentNode = $derived(
    activeAgentId ? (session.agents.find((n) => n.id === activeAgentId) ?? null) : null,
  );

  const selectedChild = $derived(
    session.agents.find(
      (node) =>
        node.id === selectedDmAgent &&
        node.parent_id !== null &&
        (node.status === "running" || node.status === "waiting"),
    ),
  );

  $effect(() => {
    if (
      stopRequestedFor &&
      !session.agents.some(
        (node) =>
          node.id === stopRequestedFor &&
          (node.status === "running" || node.status === "waiting"),
      )
    ) {
      stopRequestedFor = null;
    }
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
    if (selectedDmAgent && !session.agents.some((n) => n.id === selectedDmAgent)) {
      activeChannel = "assistant";
    }
  });

  $effect(() => {
    const sourceId = session.sourceMessage;
    if (!sourceId) return;
    if (session.messages.some((m) => m.id === sourceId)) {
      activeChannel = findMessageChannel(
        session.messages,
        sourceId,
        assistant?.id,
        deliveredMessage?.id,
      );
    }
  });

  const chatMode = $derived<"assistant" | "group" | "dm">(
    activeChannel === "assistant"
      ? "assistant"
      : selectedDmAgent
        ? "dm"
        : "group",
  );

  const groupMessages = $derived(
    publicGroupMessages(session.messages, deliveredMessage?.id),
  );

  const groupMessagesById = $derived(
    new Map(groupMessages.map((message) => [message.id, message])),
  );

  const groupChannels = $derived([
    ...new Set(groupMessages.map(conversationKey).filter((key) => key.includes(","))),
  ]);

  const activeMessages = $derived.by(() => {
    if (activeChannel === "assistant") {
      return assistantMainMessages(
        session.messages,
        assistant?.id,
        deliveredMessage?.id,
      );
    }
    if (activeChannel === "all") return groupMessages;
    if (selectedDmAgent) {
      return memberMessages(session.messages, selectedDmAgent, deliveredMessage?.id);
    }
    return groupMessages.filter(
      (message) =>
        conversationKey(message) === activeChannel ||
        (message.reply_to &&
          conversationKey(
            groupMessagesById.get(message.reply_to) ?? message,
          ) === activeChannel),
    );
  });

  const activeTitle = $derived.by(() => {
    if (activeChannel === "assistant") return assistant ? roleName(assistant.id) : "助理";
    if (activeChannel === "all") return "全体成员群聊";
    return selectedDmAgent ? roleName(selectedDmAgent) : channelLabel(activeChannel);
  });

  const activeSubtitle = $derived.by(() => {
    if (activeChannel === "all") {
      return `全体群聊 · ${session.agents.length} 名成员`;
    }
    if (activeAgentNode) {
      let latestModel = "";
      let latestSummary = "";
      for (let i = session.events.length - 1; i >= 0; i--) {
        const event = session.events[i];
        if (event.agent_id === activeAgentNode.id && event.kind.type === "role_activity") {
          latestModel = event.kind.model;
          latestSummary = event.kind.summary;
          break;
        }
      }
      const parts: string[] = [];
      if (chatMode === "dm") parts.push("成员私聊");
      if (latestModel) parts.push(latestModel);
      if (latestSummary && !session.generations.has(activeAgentNode.id)) parts.push(latestSummary);
      return parts.join(" · ");
    }
    return "";
  });

  const showInitialGoal = $derived(
    activeChannel === "assistant" || activeChannel === "all",
  );

  const fallbackResult = $derived(
    showInitialGoal &&
      !session.messages.some((message) => message.kind === "delivery") &&
      !deliveredMessage
      ? result
      : "",
  );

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

  function closePanelOnCompact(): void {
    if (typeof window !== "undefined" && window.innerWidth < 1024) {
      panel = null;
    }
  }

  function selectAgent(id: AgentId): void {
    if (assistant && id === assistant.id) {
      activeChannel = "assistant";
    } else {
      activeChannel = `role:${id}`;
    }
    closePanelOnCompact();
  }

  function selectChannel(ch: string): void {
    activeChannel = ch;
    closePanelOnCompact();
  }

  async function recoverTask(): Promise<void> {
    const taskId = session.selected;
    if (!taskId || !session.ready || retrying) return;
    retrying = true;
    retryError = "";
    try {
      await session.request({
        type: session.status === "failed" ? "retry_task" : "resume_task",
        request_id: crypto.randomUUID(),
        task_id: taskId,
      });
    } catch (error) {
      retryError = connectionDetailLabel(
        error instanceof Error ? error.message : String(error),
      );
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
          class="pill ws-status-pill"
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
        {#if parentTask}
          <button type="button" class="sm ghost" title={parentTask.title || parentTask.goal_text}
            onclick={() => onOpen(parentTask.id)}>↖ 父任务</button>
        {/if}
        <h2 class="ws-goal" title={session.taskTitle || session.goal}>
          {session.taskTitle ||
            session.goal ||
            (session.initialImages.length ? "图片对话" : "正在载入任务…")}
        </h2>
      </div>
      {#if activeSubtitle}
        <div class="ws-subline" title={activeSubtitle}>{activeSubtitle}</div>
      {/if}
    </div>

    <div class="ws-header-actions">
      {#if hasTeam || activeChannel !== "assistant"}
        <div class="segmented channel-switcher" role="tablist" aria-label="会话切换">
          <button
            type="button"
            role="tab"
            class:active={activeChannel === "assistant"}
            aria-selected={activeChannel === "assistant"}
            onclick={() => selectChannel("assistant")}
          >
            助理
          </button>
          <button
            type="button"
            role="tab"
            class:active={activeChannel === "all"}
            aria-selected={activeChannel === "all"}
            onclick={() => selectChannel("all")}
          >
            <Hash size={12} />
            群聊
            {#if session.agents.length > 1}
              <span class="tab-count tabular">{session.agents.length}</span>
            {/if}
          </button>
          {#if selectedDmAgent}
            <button
              type="button"
              role="tab"
              class="active dm-tab"
              aria-selected="true"
              onclick={() => {}}
            >
              {roleName(selectedDmAgent)}
            </button>
          {/if}
        </div>
      {/if}

      <button
        type="button"
        class="sm ghost"
        class:toolbar-active={panel === "team"}
        aria-label="成员"
        aria-pressed={panel === "team"}
        onclick={() => (panel = panel === "team" ? null : "team")}
      >
        <Users size={14} />
        <span>成员</span>
        {#if session.agents.length > 1}
          <span class="tab-count tabular">{session.agents.length}</span>
        {/if}
      </button>

      <button
        type="button"
        class="sm ghost"
        class:toolbar-active={panel === "activity"}
        aria-label="运行详情"
        aria-pressed={panel === "activity"}
        onclick={() => (panel = panel === "activity" ? null : "activity")}
      >
        <Activity size={14} />
        <span>运行详情</span>
      </button>

      {#if session.settings?.memory.enabled && session.taskMemory !== null}
        <TaskMemoryToggle
          compact
          enabled={session.taskMemory}
          disabled={!session.connected}
          ontoggle={(enabled) => session.setTaskMemory(session.selected!, enabled)}
        />
      {/if}

      {#if session.canIgnore(session.status) && ownTask}
        <button type="button" class="sm ghost" disabled={retrying}
          title="仅在本机按已完成显示，不改变实际执行结果"
          onclick={() => ownTask && session.ignoreTask(ownTask.id)}>忽略任务</button>
      {/if}

      {#if session.status === "running" && selectedChild}
        <button
          type="button"
          class="danger sm"
          disabled={!session.connected || stopRequestedFor === selectedChild.id}
          onclick={stopSelectedChild}
        >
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
        <button type="button" class="sm primary" disabled={retrying} onclick={recoverTask}>
          {retrying ? "正在继续…" : "继续任务"}
        </button>
      {/if}
    </div>

    {#if (session.status === "aborted" || session.status === "halted") && retryError}
      <p class="ws-retry-error" role="alert">无法继续任务：{retryError}</p>
    {/if}
  </header>

  <div class="ws-split" class:with-panel={panel !== null}>
    <section class="ws-stage">
      <div class="ws-chat-host">
        {#key activeChannel}
          <ChatThread
            {session}
            mode={chatMode}
            role={activeAgentId}
            title={activeTitle}
            initialMessage={showInitialGoal ? session.goal : ""}
            initialImages={showInitialGoal ? session.initialImages : []}
            result={fallbackResult}
            failedTask={session.status === "failed"}
            failure={assistant?.result || ""}
            {retrying}
            {retryError}
            onretry={recoverTask}
            onselectAgent={selectAgent}
            messages={activeMessages}
          />
        {/key}
      </div>
    </section>

    {#if panel}
      <aside class="ws-inspector" aria-label={panel === "team" ? "团队成员" : "运行详情"}>
        <div class="inspector-head">
          <div class="segmented" role="tablist" aria-label="侧栏视图">
            <button
              type="button"
              role="tab"
              aria-selected={panel === "team"}
              class:active={panel === "team"}
              onclick={() => (panel = "team")}
            >
              团队
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={panel === "activity"}
              class:active={panel === "activity"}
              onclick={() => (panel = "activity")}
            >
              运行详情
            </button>
          </div>
          <button
            type="button"
            class="icon-btn"
            aria-label="收起侧栏"
            onclick={() => (panel = null)}
          >
            <X size={15} />
          </button>
        </div>

        <div class="inspector-scroll">
          {#if panel === "team"}
            <RoleTree
              nodes={session.agents}
              generations={session.generations}
              tasks={ownedTasks}
              onOpenTask={onOpen}
              events={session.events}
              messages={session.messages}
              selected={activeAgentId}
              {activeChannel}
              groupMessageCount={groupMessages.length}
              onselect={selectAgent}
              onselectGroup={() => selectChannel("all")}
            />
            {#if groupChannels.length > 0}
              <div class="subchannels">
                <span class="subchannels-title">子协作通道</span>
                <div class="subchannels-list">
                  {#each groupChannels as key}
                    <button
                      type="button"
                      class="sm ghost subchannel-btn"
                      class:active={activeChannel === key}
                      onclick={() => selectChannel(key)}
                    >
                      {channelLabel(key)}
                    </button>
                  {/each}
                </div>
              </div>
            {/if}
          {:else}
            <div class="metrics-grid">
              <div class="metric-card">
                <span class="metric-label"><Footprints size={11} /> 步骤</span>
                <strong class="metric-value tabular">{session.progress.steps} 步</strong>
              </div>
              <div class="metric-card">
                <span class="metric-label"><Clock size={11} /> 耗时</span>
                <strong class="metric-value tabular">{formatDuration(session.progress.wall_clock_secs)}</strong>
              </div>
              <div class="metric-card" title="本次运行用量，包含可取得的检索开销；继续执行时重新计量">
                <span class="metric-label"><Cpu size={11} /> 本次运行</span>
                <strong class="metric-value tabular">{formatTokens(session.progress.tokens_used)} tokens</strong>
              </div>
              <div class="metric-card" title="累计已记录业务模型用量，不等于供应商账单">
                <span class="metric-label">{showTreeUsage ? "子树累计" : "本任务累计"}</span>
                <strong class="metric-value tabular">
                  {formatTokens(
                    displayedUsage.input_tokens +
                      displayedUsage.output_tokens,
                  )} 累计 tokens
                </strong>
              </div>
            </div>

            {#if session.progress.pct_used > 0}
              <div class="budget-row" title={`预算已使用 ${Math.round(session.progress.pct_used)}%`}>
                <span class="muted">预算已用</span>
                <span class="budget-bar">
                  <span
                    class="budget-fill"
                    style={`width: ${Math.min(100, Math.max(2, session.progress.pct_used))}%`}
                  ></span>
                </span>
                <span class="tabular muted">{Math.round(session.progress.pct_used)}%</span>
              </div>
            {/if}

            {#if ownedTasks.length}
              <button type="button" class="sm ghost" aria-pressed={showTreeUsage}
                onclick={() => showTreeUsage = !showTreeUsage}>{showTreeUsage ? "仅本任务" : "包含下级任务"}</button>
            {/if}
            <div class="ws-metrics" aria-label="累计模型用量">
              <span class="metric-chip tabular">输入 {formatTokens(displayedUsage.input_tokens)}</span>
              <span class="metric-chip tabular">输出 {formatTokens(displayedUsage.output_tokens)}</span>
              <span class="metric-chip tabular">缓存 {formatTokens(displayedUsage.cached_input_tokens)}</span>
              {#if displayedUsage.input_tokens_without_cache_breakdown > 0}
                <span
                  class="metric-chip tabular"
                  title="这些输入没有提供缓存命中量，不能视为未缓存"
                >
                  缓存未知 {formatTokens(displayedUsage.input_tokens_without_cache_breakdown)}
                </span>
              {/if}
            </div>

            {#if session.taskModels.length}
              <details class="disclosure">
                <summary>任务模型分配</summary>
                <dl class="disclosure-body model-dl">
                  {#each session.taskModels as assignment (assignment.role)}
                    <dt>{assignment.role === "reflection" ? "记忆反思" : roleLabel(assignment.role)}</dt>
                    <dd>
                      {assignment.model} · {session.providers.find(
                        (p) => p.profile.id === assignment.connection_id,
                      )?.profile.name ?? assignment.connection_id}
                    </dd>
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

  /* Unified Single-Row Top Header */
  .ws-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    min-height: 54px;
    padding: 9px 18px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .ws-header-main {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .ws-title-row {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .ws-status-pill {
    padding: 2px 8px;
    font-size: 11px;
    flex-shrink: 0;
  }

  .ws-goal {
    font-size: 14.5px;
    font-weight: 620;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-primary);
  }

  .ws-subline {
    font-size: 11.5px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ws-header-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .channel-switcher {
    padding: 2px;
  }

  .channel-switcher button {
    padding: 4px 9px;
    font-size: 12px;
    gap: 4px;
  }

  .dm-tab {
    max-width: 112px;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .tab-count {
    font-size: 10.5px;
    color: var(--text-muted);
  }

  .toolbar-active {
    background: var(--bg-surface-2) !important;
    border-color: var(--border) !important;
    color: var(--text-primary) !important;
  }

  .ws-retry-error {
    width: 100%;
    font-size: 12px;
    color: var(--status-danger);
  }

  /* Split: Main Stage + Optional Right Inspector */
  .ws-split {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    overflow: hidden;
  }

  .ws-split.with-panel {
    grid-template-columns: minmax(0, 1fr) minmax(276px, 312px);
  }

  .ws-stage {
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

  .ws-inspector {
    display: flex;
    flex-direction: column;
    min-height: 0;
    border-left: 1px solid var(--border-subtle);
    background: var(--bg-rail);
  }

  .inspector-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 9px 12px;
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .inspector-head .segmented {
    padding: 2px;
  }

  .inspector-head .segmented button {
    padding: 4px 10px;
    font-size: 12px;
  }

  .inspector-scroll {
    flex: 1;
    overflow-y: auto;
    padding: 12px 12px 24px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .subchannels {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-top: 10px;
    border-top: 1px solid var(--border-subtle);
  }

  .subchannels-title {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    padding: 0 4px;
  }

  .subchannels-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .subchannel-btn {
    justify-content: flex-start;
    width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .subchannel-btn.active {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  /* Metrics Grid in Activity Tab */
  .metrics-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 7px;
  }

  .metric-card {
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }

  .metric-label {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    color: var(--text-muted);
  }

  .metric-value {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .budget-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 11.5px;
  }

  .budget-bar {
    flex: 1;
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

  .ws-metrics {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px 10px;
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .metric-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  .model-dl {
    margin: 0;
    gap: 6px !important;
  }

  .model-dl dt {
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .model-dl dd {
    margin: 0 0 6px;
    font-size: 12px;
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  @media (max-width: 900px) {
    .ws-split.with-panel {
      grid-template-columns: minmax(0, 1fr);
    }
    .with-panel .ws-stage {
      display: none;
    }
    .ws-inspector {
      border-left: 0;
    }
  }

  @media (max-width: 700px) {
    .ws-header {
      flex-direction: column;
      align-items: stretch;
      gap: 8px;
      padding: 10px 12px;
    }
    .ws-header-actions {
      flex-wrap: wrap;
      justify-content: flex-start;
    }
  }
</style>
