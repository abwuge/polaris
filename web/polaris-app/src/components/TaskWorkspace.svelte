<script lang="ts">
  import {
    Square,
    Archive,
    Radar,
    Timer,
    Clock,
    Cpu,
    Footprints,
    Users,
    Activity,
    Hash,
    X,
  } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import { DEFAULT_SETTINGS, type AgentId } from "../lib/protocol/generated";
  import { observeRead } from "../lib/read-receipt";
  import { connectionDetailLabel, t, tDynamic, taskStatusLabel } from "../lib/i18n";
  import { formatDuration, formatTokens } from "../lib/format";
  import { sanitizeTaskGoal, taskDisplayTitle } from "../lib/sidebar-tasks";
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
  import ModelUsage from "./ModelUsage.svelte";
  import ChatThread from "./ChatThread.svelte";
  import TaskAssignments from "./TaskAssignments.svelte";
  import TaskMemoryToggle from "./TaskMemoryToggle.svelte";

  let { session, onOpen }: { session: Session; onOpen: (id: string) => void } = $props();
  const ownTask = $derived(session.tasks.find((task) => task.id === session.selected));
  const parentTask = $derived(session.tasks.find((task) => task.id === ownTask?.owner?.task_id));
  const ownedTasks = $derived(session.tasks.filter((task) => task.owner?.task_id === session.selected));
  let showTreeUsage = $state(true);
  let usagePinned = $state(false);
  let usageHovered = $state(false);
  const displayedUsage = $derived(showTreeUsage ? session.progress.subtree_usage : session.progress.recorded_usage);
  const uncachedInputTokens = $derived(
    Math.max(
      0,
      displayedUsage.input_tokens -
        displayedUsage.cached_input_tokens -
        displayedUsage.input_tokens_without_cache_breakdown,
    ),
  );
  const hasCacheBreakdown = $derived(
    displayedUsage.cached_input_tokens > 0 || uncachedInputTokens > 0,
  );
  const isTaskActive = $derived(
    session.status === "running" || session.status === "pending",
  );
  // An agent may finish many tools before its first turn reports usage.
  const missingUsage = $derived(isTaskActive ? t("ws.usagePending") : t("ws.usageUnrecorded"));
  const isAbnormalTaskStatus = $derived(
    session.status === "failed" ||
      session.status === "halted" ||
      session.status === "aborted",
  );
  const tokenSummaryLabel = $derived(
    displayedUsage.metered_events
      ? `${formatTokens(displayedUsage.input_tokens + displayedUsage.output_tokens)} tok`
      : session.progress.tokens_used
        ? `${formatTokens(session.progress.tokens_used)} tok`
        : missingUsage,
  );
  const hasUsageDetail = $derived(
    Boolean(displayedUsage.metered_events || session.progress.tokens_used || ownedTasks.length),
  );
  const showUsageDetail = $derived(hasUsageDetail && (usagePinned || usageHovered));

  function toggleUsageDetail(): void {
    if (!hasUsageDetail) return;
    if (usagePinned) {
      usagePinned = false;
      usageHovered = false;
    } else {
      usagePinned = true;
    }
  }

  let activeChannel = $state("assistant");
  let panel = $state<"team" | "activity" | null>(null);
  let retrying = $state(false);
  let retryError = $state("");
  let stopTaskRequestedFor = $state<string | null>(null);
  let stopRequestedFor = $state<AgentId | null>(null);

  const assistant = $derived(rootAssistant(session.agents));
  const pauseReason = $derived.by(() => {
    if (session.status !== "halted" || assistant?.status !== "failed") return null;
    const [reason, ...details] = assistant.result.trim().split(/\r?\n/);
    return reason ? { reason: tDynamic(reason), details: details.join("\n").trim() } : null;
  });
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
      stopTaskRequestedFor &&
      (session.selected !== stopTaskRequestedFor || !isTaskActive)
    ) {
      stopTaskRequestedFor = null;
    }
  });

  const stoppingTask = $derived(
    Boolean(
      session.selected &&
        stopTaskRequestedFor === session.selected &&
        isTaskActive,
    ),
  );

  async function stopCurrentTask(): Promise<void> {
    const taskId = session.selected;
    if (!taskId || !isTaskActive || !session.connected || stopTaskRequestedFor === taskId) {
      return;
    }
    stopTaskRequestedFor = taskId;
    const requested = await session.perform(
      () => session.request({ type: "stop_task", task_id: taskId }),
      t("app.notice.stopRequested"),
    );
    if (!requested && stopTaskRequestedFor === taskId) {
      stopTaskRequestedFor = null;
    }
  }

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
      t("ws.notice.stopMemberRequested"),
    );
    if (!requested && stopRequestedFor === agentId) stopRequestedFor = null;
  }

  $effect(() => {
    if (selectedDmAgent && !session.agents.some((n) => n.id === selectedDmAgent)) {
      activeChannel = "assistant";
    }
  });

  // A direct link can receive the snapshot before its task list row. Choose
  // the initial channel once both arrive, without following later replies.
  let initialChannel = true;
  $effect(() => {
    let sourceId = session.sourceMessage;
    if (initialChannel && ownTask && session.taskMemory !== null) {
      initialChannel = false;
      if (activeChannel === "assistant") sourceId ??= ownTask.unread?.message_id ?? null;
    }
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

  let workspace: HTMLDivElement;
  $effect(() => {
    const task = ownTask;
    const outcome = task?.unread;
    if (!task || !outcome || !session.connected || session.view !== "tasks" ||
        session.taskMemory === null || session.status !== task.status ||
        task.status === "pending" || task.status === "running") return;
    let target: Element | null;
    if (outcome.message_id) {
      // The list and the selected task stream can arrive in either order.
      const message = activeMessages.find((item) => item.id === outcome.message_id);
      if (!message) return;
      // A failed follow-up keeps its error on the original sent message.
      // The request itself may already be visible before the error arrives.
      const selector = message.kind === "message" ? ".delivery-chip.failed" : ".msg-content";
      target = document.getElementById(`chat-message-${message.id}`)?.querySelector(selector) ?? null;
    } else {
      if (activeChannel !== "assistant") return;
      target = workspace.querySelector(task.status === "failed" ? ".task-failure" : ".ws-header [data-status]");
    }
    if (target) return observeRead(target, () => session.markTaskRead(task.id, outcome.revision));
  });

  const activeTitle = $derived.by(() => {
    if (activeChannel === "assistant") return assistant ? roleName(assistant.id) : t("role.assistant");
    if (activeChannel === "all") return t("ws.allMembersChat");
    return selectedDmAgent ? roleName(selectedDmAgent) : channelLabel(activeChannel);
  });

  const activeSubtitle = $derived.by(() => {
    if (activeChannel === "all") {
      return t("ws.allMembersCount", { count: session.agents.length });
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
      if (latestModel) parts.push(latestModel);
      if (latestSummary && !session.generations.has(activeAgentNode.id)) parts.push(tDynamic(latestSummary));
      return parts.join(" · ");
    }
    return "";
  });

  const showInitialGoal = $derived(
    activeChannel === "assistant" || activeChannel === "all",
  );

  const visibleInitialGoal = $derived(
    showInitialGoal ? sanitizeTaskGoal(session.goal) : "",
  );

  const headerTitle = $derived(
    (session.taskTitle?.trim() ? tDynamic(session.taskTitle.trim()) : "") ||
      sanitizeTaskGoal(session.goal) ||
      (ownTask ? taskDisplayTitle(ownTask) : "") ||
      (session.initialArtifacts.length
        ? session.initialArtifacts[0].name || t("app.attachmentConversation")
        : session.initialImages.length
          ? t("app.imageConversation")
          : t("ws.loadingTask")),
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
      return t("ws.allCommunication");
    }
    if (roles.length === 2) {
      return `${roles.map(roleName).join(" ↔ ")}`;
    }
    return t("ws.workGroup", { roles: roles.map(roleName).join(t("common.listSeparator")) });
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
    const nav = session.navigationRevision;
    try {
      const result = await session.request({
        type: session.status === "failed" ? "retry_task" : "resume_task",
        request_id: crypto.randomUUID(),
        task_id: taskId,
      });
      if (
        result.type === "task_started" &&
        result.task_id !== taskId &&
        session.navigationRevision === nav &&
        session.selected === taskId
      ) {
        onOpen(result.task_id);
      }
    } catch (error) {
      retryError = connectionDetailLabel(
        error instanceof Error ? error.message : String(error),
      );
    } finally {
      retrying = false;
    }
  }
</script>

<div class="workspace" bind:this={workspace}>
  <header class="ws-header">
    <div class="ws-header-main">
      <div class="ws-title-row">
        {#if isAbnormalTaskStatus}
          <span
            class="pill ws-status-pill"
            class:failed={session.status === "failed"}
            class:halted={session.status === "halted"}
            class:aborted={session.status === "aborted"}
            data-status={session.status}
          >
            <span
              class="status-dot"
              class:failed={session.status === "failed"}
              class:halted={session.status === "halted"}
            ></span>
            {taskStatusLabel(session.status)}
          </span>
        {:else}
          <span
            class="status-dot ws-status-dot"
            class:running={isTaskActive}
            class:succeeded={session.status === "succeeded"}
            role="img"
            title={taskStatusLabel(session.status)}
            aria-label={taskStatusLabel(session.status)}
            data-status={session.status}
          ></span>
        {/if}
        {#if session.selectedRoot?.archived_at}
          <span class="lifetime-icon" role="img" aria-label={t("app.nav.archive")} title={t("app.archivedHint")}>
            <Archive size={14} />
          </span>
        {:else if session.selectedRoot?.temporary}
          <span class="lifetime-icon" role="img" aria-label={t("app.temporaryTask")} title={session.temporaryHint}>
            <Timer size={14} />
          </span>
        {/if}
        {#if !ownTask?.archived_at && ownTask?.long_term}
          {@const ltLabel = ownTask.long_term.focus.trim()
            ? t("sidebar.longTermTooltip", { focus: ownTask.long_term.focus.trim() })
            : t("sidebar.longTermBadge")}
          <span class="lifetime-icon long-term-icon" role="img" aria-label={ltLabel} title={ltLabel}>
            <Radar size={14} />
          </span>
        {/if}
        {#if parentTask}
          <button type="button" class="sm ghost" title={taskDisplayTitle(parentTask)}
            onclick={() => onOpen(parentTask.id)}>{t("ws.parentTask")}</button>
        {/if}
        <h2 class="ws-goal" title={headerTitle}>
          {headerTitle}
        </h2>
      </div>
      {#if activeSubtitle}
        <div class="ws-subline" title={activeSubtitle}>{activeSubtitle}</div>
      {/if}
    </div>

    <div class="ws-header-actions">
      {#if hasTeam || activeChannel !== "assistant"}
        <div class="segmented channel-switcher" role="tablist" aria-label={t("ws.channelSwitcher")}>
          <button
            type="button"
            role="tab"
            class:active={activeChannel === "assistant"}
            aria-selected={activeChannel === "assistant"}
            onclick={() => selectChannel("assistant")}
          >
            {t("ws.channel.assistant")}
          </button>
          <button
            type="button"
            role="tab"
            class:active={activeChannel === "all"}
            aria-selected={activeChannel === "all"}
            onclick={() => selectChannel("all")}
          >
            <Hash size={12} />
            {t("ws.channel.group")}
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
        class="icon-btn ws-tool-btn"
        class:toolbar-active={panel === "team"}
        aria-label={t("ws.members")}
        title={t("ws.teamMembers")}
        aria-pressed={panel === "team"}
        onclick={() => (panel = panel === "team" ? null : "team")}
      >
        <Users size={14} />
        {#if session.agents.length > 1}
          <span class="ws-tool-badge tabular" aria-hidden="true">{session.agents.length}</span>
        {/if}
      </button>

      <button
        type="button"
        class="icon-btn ws-tool-btn"
        class:toolbar-active={panel === "activity"}
        aria-label={t("ws.runDetails")}
        title={t("ws.runDetails")}
        aria-pressed={panel === "activity"}
        onclick={() => (panel = panel === "activity" ? null : "activity")}
      >
        <Activity size={14} />
      </button>

      {#if session.settings?.memory.enabled && session.taskMemory !== null}
        <TaskMemoryToggle
          compact
          enabled={session.taskMemory}
          disabled={!session.connected}
          ontoggle={(enabled) => session.setTaskMemory(session.selected!, enabled)}
        />
      {/if}

      {#if isTaskActive}
        <button
          type="button"
          class="danger sm"
          disabled={!session.connected || stoppingTask}
          onclick={stopCurrentTask}
        >
          <Square size={12} />
          <span>{stoppingTask ? t("chat.stopping") : t("ws.stopTask")}</span>
        </button>
      {:else if (session.status === "aborted" || session.status === "halted") && session.ready}
        <button type="button" class="sm primary" disabled={retrying} onclick={recoverTask}>
          {retrying ? t("ws.resuming") : t("ws.resumeTask")}
        </button>
      {/if}
    </div>

  </header>
  {#if (session.status === "aborted" || session.status === "halted") && retryError}
    <p class="ws-notice ws-retry-error" role="alert">{t("ws.resumeError", { error: retryError })}</p>
  {:else if pauseReason}
    {#key pauseReason.reason}
      <aside class="ws-notice ws-pause-reason" role="status">
        {#if pauseReason.details}
          <details>
            <summary>{pauseReason.reason}</summary>
            <pre>{pauseReason.details}</pre>
          </details>
        {:else}
          {pauseReason.reason}
        {/if}
      </aside>
    {/key}
  {/if}

  <div class="ws-split" class:with-panel={panel !== null}>
    <section class="ws-stage">
      <div class="ws-chat-host">
        {#key activeChannel}
          <ChatThread
            {session}
            taskId={session.selected!}
            channel={activeChannel}
            mode={chatMode}
            role={activeAgentId}
            title={activeTitle}
            initialMessage={visibleInitialGoal}
            initialImages={showInitialGoal ? session.initialImages : []}
            initialArtifacts={showInitialGoal ? session.initialArtifacts : []}
            result={fallbackResult}
            failedTask={session.status === "failed"}
            failure={assistant?.result || ""}
            {retrying}
            {retryError}
            onretry={recoverTask}
            onIgnore={session.canIgnore(session.status) && ownTask
              ? () => ownTask && session.ignoreTask(ownTask.id)
              : undefined}
            canStopTask={isTaskActive}
            {stoppingTask}
            onStopTask={stopCurrentTask}
            canStopMember={isTaskActive && Boolean(selectedChild)}
            stoppingMember={Boolean(selectedChild && stopRequestedFor === selectedChild.id)}
            onStopMember={stopSelectedChild}
            onselectAgent={selectAgent}
            messages={activeMessages}
          />
        {/key}
      </div>
    </section>

    {#if session.selected}
      <aside class="ws-inspector" hidden={!panel} aria-label={panel === "team" ? t("ws.teamMembers") : t("ws.runDetails")}>
        <div class="inspector-head">
          <div class="segmented" role="tablist" aria-label={t("ws.sidebarView")}>
            <button
              type="button"
              role="tab"
              aria-selected={panel === "team"}
              class:active={panel === "team"}
              onclick={() => (panel = "team")}
            >
              {t("ws.tab.team")}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={panel === "activity"}
              class:active={panel === "activity"}
              onclick={() => (panel = "activity")}
            >
              {t("ws.tab.activity")}
            </button>
          </div>
          <button
            type="button"
            class="icon-btn"
            aria-label={t("ws.collapseSidebar")}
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
                <span class="subchannels-title">{t("ws.subchannels")}</span>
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
          {:else if panel === "activity"}
            <div class="kpi-panel" role="group" aria-label={t("ws.kpi.label")} onpointerleave={() => (usageHovered = false)}>
              <div class="kpi-bar">
                <span class="kpi-item" title={t("ws.kpi.steps")}>
                  <Footprints size={12} />
                  <span class="kpi-value tabular">{t("ws.kpi.stepsValue", { count: session.progress.steps })}</span>
                </span>
                <span class="kpi-sep" aria-hidden="true"></span>
                <span class="kpi-item" title={t("ws.kpi.duration")}>
                  <Clock size={12} />
                  <span class="kpi-value tabular">{formatDuration(session.progress.wall_clock_secs)}</span>
                </span>
                <span class="kpi-sep" aria-hidden="true"></span>
                <button
                  type="button"
                  class="kpi-item kpi-token"
                  class:active={showUsageDetail}
                  aria-expanded={showUsageDetail}
                  title={hasUsageDetail ? t("ws.kpi.tokensDetail") : t("ws.kpi.tokens")}
                  onpointerenter={(e) => { if (e.pointerType === "mouse" && hasUsageDetail) usageHovered = true; }}
                  onclick={toggleUsageDetail}
                >
                  <Cpu size={12} />
                  <span class="kpi-value tabular">{tokenSummaryLabel}</span>
                </button>
              </div>
              {#if showUsageDetail}
                <div class="kpi-detail">
                  <div class="kpi-detail-row" title={t("ws.kpi.thisRunTitle")}>
                    <span class="muted">{t("ws.kpi.thisRun")}</span>
                    <span class="kpi-detail-val tabular">
                      {session.progress.tokens_used ? `${formatTokens(session.progress.tokens_used)} tok` : missingUsage}
                    </span>
                  </div>
                  {#if ownedTasks.length}
                    <div class="kpi-detail-row">
                      <span class="muted">{showTreeUsage ? t("ws.kpi.subtreeTotal") : t("ws.kpi.taskTotal")}</span>
                      <button type="button" class="sm ghost kpi-scope-btn" aria-pressed={showTreeUsage}
                        onclick={() => (showTreeUsage = !showTreeUsage)}>
                        {showTreeUsage ? t("ws.kpi.taskOnly") : t("ws.kpi.includeSubtasks")}
                      </button>
                    </div>
                  {/if}
                  {#if displayedUsage.metered_events}
                    <div class="ws-metrics" aria-label={t("ws.kpi.cumulativeLabel")} title={t("ws.kpi.cumulativeTitle")}>
                      <span class="metric-chip tabular">{t("ws.kpi.input", { count: formatTokens(displayedUsage.input_tokens) })}</span>
                      <span class="metric-chip tabular">{t("ws.kpi.output", { count: formatTokens(displayedUsage.output_tokens) })}</span>
                      {#if hasCacheBreakdown}
                        <span class="metric-chip tabular">{t("ws.kpi.cached", { count: formatTokens(displayedUsage.cached_input_tokens) })}</span>
                        <span class="metric-chip tabular" title={t("ws.kpi.uncachedTitle")}>
                          {t("ws.kpi.uncached", { count: formatTokens(uncachedInputTokens) })}
                        </span>
                      {/if}
                      {#if displayedUsage.input_tokens_without_cache_breakdown > 0}
                        <span class="metric-chip tabular" title={t("ws.kpi.cacheUnknownTitle")}>
                          {t("ws.kpi.cacheUnknown", { count: formatTokens(displayedUsage.input_tokens_without_cache_breakdown) })}
                        </span>
                      {/if}
                    </div>
                  {/if}
                </div>
              {/if}
            </div>

            {#if session.progress.pct_used > 0}
              <div class="budget-row" title={t("ws.kpi.budgetUsed", { pct: Math.round(session.progress.pct_used) })}>
                <span class="budget-bar">
                  <span
                    class="budget-fill"
                    style={`width: ${Math.min(100, Math.max(2, session.progress.pct_used))}%`}
                  ></span>
                </span>
                <span class="tabular muted">{Math.round(session.progress.pct_used)}%</span>
              </div>
            {/if}

            <TaskAssignments {session} />
          {/if}

          <ModelUsage {session} active={panel === "activity"} />

          {#if panel === "activity"}
            <ActivityFeed
              limit={(session.settings ?? DEFAULT_SETTINGS).tuning.activity_events_limit}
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
  .lifetime-icon { display: inline-flex; color: var(--text-muted); flex: none; }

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

  .ws-status-dot {
    width: 8px;
    height: 8px;
    margin: 0 2px;
  }

  .ws-tool-btn {
    position: relative;
  }

  .ws-tool-badge {
    position: absolute;
    top: 1px;
    right: 1px;
    min-width: 14px;
    height: 14px;
    padding: 0 3px;
    border-radius: var(--radius-pill);
    background: var(--bg-elevated);
    color: var(--text-primary);
    border: 1px solid var(--border);
    font-size: 9.5px;
    font-weight: 650;
    line-height: 1;
    display: inline-grid;
    place-items: center;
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

  .ws-notice {
    margin: 0;
    padding: 7px 14px;
    flex: none;
    max-height: min(25vh, 160px);
    overflow: auto;
    overflow-wrap: anywhere;
    border-bottom: 1px solid var(--border-subtle);
    font-size: 12px;
    line-height: 1.5;
  }

  .ws-pause-reason {
    background: var(--status-warn-soft);
    color: var(--text-primary);
  }

  .ws-pause-reason summary {
    cursor: pointer;
  }

  .ws-pause-reason pre {
    margin: 5px 0 0;
    white-space: pre-wrap;
  }

  .ws-retry-error {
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

  .ws-inspector[hidden] { display: none; }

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

  /* Compact KPI Strip in Activity Tab */
  .kpi-panel {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .kpi-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 4px;
    padding: 6px 8px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
  }

  .kpi-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    color: var(--text-muted);
    font-size: 11.5px;
    white-space: nowrap;
  }

  .kpi-value {
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .kpi-sep {
    width: 1px;
    height: 12px;
    background: var(--border-subtle);
    flex-shrink: 0;
  }

  .kpi-token {
    border: 0;
    background: transparent;
    padding: 2px 5px;
    border-radius: var(--radius-xs);
    cursor: pointer;
    color: var(--text-muted);
  }

  .kpi-token:hover,
  .kpi-token.active {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .kpi-detail {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    font-size: 11.5px;
  }

  .kpi-detail-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .kpi-detail-val {
    font-weight: 600;
    color: var(--text-primary);
  }

  .kpi-scope-btn {
    padding: 2px 6px;
    font-size: 11px;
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
