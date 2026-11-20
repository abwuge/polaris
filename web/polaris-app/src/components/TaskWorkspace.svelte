<script lang="ts">
  import {
    Square,
    GitBranch,
    Clock,
    Cpu,
    Footprints,
    BrainCircuit,
    Users,
    GitFork,
    Activity,
    MessageSquare,
  } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import type { AgentId } from "../lib/protocol/generated";
  import { roleLabel, taskStatusLabel } from "../lib/i18n";
  import { formatDuration, formatTokens } from "../lib/format";
  import { inRole, conversationKey, memberLabel } from "../lib/chat";
  import RoleTree from "./RoleTree.svelte";
  import ActivityFeed from "./ActivityFeed.svelte";
  import ChatThread from "./ChatThread.svelte";

  let { session }: { session: Session } = $props();

  // Channel can be: "all" | "role:<agentId>" | "<id1>,<id2>,..."
  let activeChannel = $state<string>("all");
  let leftTab = $state<"tree" | "activity">("tree");
  let mobilePane = $state<"team" | "chat">("team");

  const roleName = (id: AgentId) => memberLabel(session.agents, id);

  const selectedAgent = $derived<AgentId | null>(
    activeChannel.startsWith("role:")
      ? (activeChannel.slice(5) as AgentId)
      : null,
  );

  // If the selected agent disappears (e.g. snapshot reset), fall back to "all"
  $effect(() => {
    if (
      selectedAgent &&
      !session.agents.some((n) => n.id === selectedAgent)
    ) {
      activeChannel = "all";
    }
  });

  const groupChannels = $derived([
    ...new Set(
      session.messages
        .map(conversationKey)
        .filter((key) => key.includes(",")),
    ),
  ]);

  const activeMessages = $derived(
    activeChannel === "all"
      ? session.messages
      : activeChannel.startsWith("role:")
        ? session.messages.filter((m) =>
            inRole(m, activeChannel.slice(5) as AgentId),
          )
        : session.messages.filter(
            (m) =>
              conversationKey(m) === activeChannel ||
              (m.reply_to &&
                conversationKey(
                  session.messages.find((p) => p.id === m.reply_to) ?? m,
                ) === activeChannel),
          ),
  );

  const activeTitle = $derived(
    activeChannel === "all"
      ? "全体成员群聊"
      : activeChannel.startsWith("role:")
        ? roleName(activeChannel.slice(5))
        : channelLabel(activeChannel),
  );

  const activeSubtitle = $derived(
    activeChannel === "all"
      ? `汇总全部 ${session.agents.length} 名成员的指令、回复与工具记录`
      : activeChannel.startsWith("role:")
        ? ""
        : "多成员协作会话",
  );

  const notableCount = $derived(
    session.decisions.length +
      session.events.filter(
        (e) =>
          e.kind.type === "tool_call" ||
          e.kind.type === "anomaly_signal" ||
          e.kind.type === "self_report" ||
          e.kind.type === "checkpoint_created" ||
          e.kind.type === "executor_exited",
      ).length,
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

  function selectAgent(id: AgentId): void {
    activeChannel = `role:${id}`;
    mobilePane = "chat";
  }

  function selectChannel(ch: string): void {
    activeChannel = ch;
    mobilePane = "chat";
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
        <h2 class="ws-goal" title={session.goal}>
          {session.goal || "正在载入任务…"}
        </h2>
      </div>

      <div class="ws-metrics">
        {#if session.branch}
          <span class="metric-chip mono" title={`Git 分支：${session.branch}`}>
            <GitBranch size={12} />
            <span>{session.branch}</span>
          </span>
        {/if}
        <span class="metric-chip tabular">
          <Footprints size={12} />
          <span>{session.progress.steps} 步</span>
        </span>
        <span class="metric-chip tabular">
          <Cpu size={12} />
          <span>{formatTokens(session.progress.tokens_used)} tokens</span>
        </span>
        <span class="metric-chip tabular">
          <Clock size={12} />
          <span>{formatDuration(session.progress.wall_clock_secs)}</span>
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
    </div>

    <div class="ws-header-actions">
      <label class="memory-pill-toggle" title="是否允许此任务读取和沉淀长期记忆">
        <BrainCircuit size={13} />
        <span>记忆</span>
        <input
          type="checkbox"
          checked={session.taskMemory}
          onchange={(e) =>
            session.send({
              type: "set_task_memory",
              task_id: session.selected!,
              enabled: e.currentTarget.checked,
            })}
        />
      </label>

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
      {/if}
    </div>
  </header>

  <div class="mobile-pane-bar">
    <div class="segmented">
      <button
        type="button"
        class:active={mobilePane === "team"}
        onclick={() => (mobilePane = "team")}
      >
        <GitFork size={13} />
        团队与动态
      </button>
      <button
        type="button"
        class:active={mobilePane === "chat"}
        onclick={() => (mobilePane = "chat")}
      >
        <MessageSquare size={13} />
        对话 ({session.messages.length})
      </button>
    </div>
  </div>

  <div class="ws-split">
    <aside class="ws-left" class:mobile-hidden={mobilePane !== "team"}>
      <div class="ws-left-bar">
        <div class="segmented left-switcher">
          <button
            type="button"
            class:active={leftTab === "tree"}
            onclick={() => (leftTab = "tree")}
          >
            <GitFork size={13} />
            <span>团队 ({session.agents.length})</span>
          </button>
          <button
            type="button"
            class:active={leftTab === "activity"}
            onclick={() => (leftTab = "activity")}
          >
            <Activity size={13} />
            <span>动态 ({notableCount})</span>
            {#if session.decisions.length > 0}
              <span class="decision-dot"></span>
            {/if}
          </button>
        </div>

        <button
          type="button"
          class="sm"
          class:group-active={activeChannel === "all"}
          onclick={() => selectChannel("all")}
          title="查看全体成员消息流"
        >
          <Users size={13} />
          <span>群聊</span>
        </button>
      </div>

      <div class="ws-left-scroll">
        {#if leftTab === "tree"}
          <RoleTree
            nodes={session.agents}
            events={session.events}
            messages={session.messages}
            selected={selectedAgent}
            onselect={selectAgent}
          />
        {:else}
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

    <section class="ws-right" class:mobile-hidden={mobilePane !== "chat"}>
      <div class="channel-strip" role="tablist" aria-label="任务会话频道">
        <button
          type="button"
          role="tab"
          aria-selected={activeChannel === "all"}
          class="channel-tab"
          class:active={activeChannel === "all"}
          onclick={() => (activeChannel = "all")}
        >
          <Users size={12} />
          <span>全体群聊</span>
        </button>

        {#each session.agents as agent (agent.id)}
          <button
            type="button"
            role="tab"
            aria-selected={activeChannel === `role:${agent.id}`}
            class="channel-tab"
            class:active={activeChannel === `role:${agent.id}`}
            onclick={() => (activeChannel = `role:${agent.id}`)}
          >
            <span
              class="status-dot mini"
              class:running={agent.status === "running"}
              class:succeeded={agent.status === "succeeded"}
              class:failed={agent.status === "failed"}
            ></span>
            <span>{agent.title}</span>
          </button>
        {/each}

        {#each groupChannels as key}
          <button
            type="button"
            role="tab"
            aria-selected={activeChannel === key}
            class="channel-tab"
            class:active={activeChannel === key}
            onclick={() => (activeChannel = key)}
          >
            <span>{channelLabel(key)}</span>
          </button>
        {/each}
      </div>

      <div class="ws-chat-host">
        {#key activeChannel}
          <ChatThread
            {session}
            role={selectedAgent}
            title={activeTitle}
            subtitle={activeSubtitle}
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

  .metric-chip.mono {
    font-family: var(--font-mono);
    font-size: 11.5px;
    padding: 1px 7px;
    border-radius: 5px;
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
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

  .memory-pill-toggle {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 5px 10px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border);
    font-size: 12px;
    color: var(--text-secondary);
    cursor: pointer;
    user-select: none;
  }

  .memory-pill-toggle input[type="checkbox"] {
    appearance: none;
    -webkit-appearance: none;
    position: relative;
    width: 28px;
    height: 16px;
    border-radius: 99px;
    background: var(--bg-elevated);
    border: 1px solid var(--border-strong);
    cursor: pointer;
    margin: 0;
    transition: background 0.16s ease, border-color 0.16s ease;
  }

  .memory-pill-toggle input[type="checkbox"]::after {
    content: "";
    position: absolute;
    top: 1.5px;
    left: 1.5px;
    width: 11px;
    height: 11px;
    border-radius: 50%;
    background: var(--text-muted);
    transition: transform 0.16s ease, background 0.16s ease;
  }

  .memory-pill-toggle input[type="checkbox"]:checked {
    background: var(--accent);
    border-color: var(--accent);
  }

  .memory-pill-toggle input[type="checkbox"]:checked::after {
    transform: translateX(12px);
    background: var(--accent-ink);
  }

  /* Mobile Pane Bar */
  .mobile-pane-bar {
    display: none;
    padding: 8px 14px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    justify-content: center;
  }

  /* Split Body */
  .ws-split {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(300px, 370px) minmax(0, 1fr);
    overflow: hidden;
  }

  .ws-left {
    display: flex;
    flex-direction: column;
    min-height: 0;
    border-right: 1px solid var(--border-subtle);
    background: var(--bg-rail);
  }

  .ws-left-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 10px 12px;
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .left-switcher {
    flex: 1;
    display: grid;
    grid-template-columns: 1fr 1fr;
  }

  .decision-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--status-warn);
  }

  .group-active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--accent);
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

  .channel-strip {
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 8px 14px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    overflow-x: auto;
    flex-shrink: 0;
  }

  .channel-tab {
    padding: 5px 10px;
    font-size: 12px;
    border-radius: var(--radius-pill);
    background: transparent;
    border: 1px solid transparent;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .channel-tab:hover:not(:disabled) {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .channel-tab.active {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .status-dot.mini {
    width: 6px;
    height: 6px;
  }

  .ws-chat-host {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  @media (max-width: 1080px) {
    .ws-split {
      grid-template-columns: 1fr;
    }

    .mobile-pane-bar {
      display: flex;
    }

    .mobile-hidden {
      display: none !important;
    }

    .ws-left {
      border-right: 0;
    }
  }

  @media (max-width: 700px) {
    .ws-header {
      flex-direction: column;
      align-items: stretch;
      padding: 12px 14px;
    }
    .ws-header-actions {
      justify-content: space-between;
    }
  }
</style>
