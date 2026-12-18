<script lang="ts">
  import {
    Compass,
    Layers,
    Terminal,
    ShieldCheck,
    MessageSquare,
  } from "@lucide/svelte";
  import type { AgentNode, Event } from "../lib/protocol/generated";
  import { memberLabel } from "../lib/chat";
  import { agentStatusDetail, agentStatusLabel } from "../lib/i18n";
  import { formatTokens } from "../lib/format";

  let {
    node,
    generationStatus,
    nodes,
    events,
    messageCount = 0,
    selected,
    onclick,
  }: {
    node: AgentNode;
    generationStatus?: string;
    nodes: AgentNode[];
    events: Event[];
    messageCount?: number;
    selected: boolean;
    onclick: () => void;
  } = $props();

  const displayName = $derived(memberLabel(nodes, node.id));

  const roleEvents = $derived(
    events
      .filter((e) => e.agent_id === node.id)
      .map((e) => e.kind)
      .filter((k) => k.type === "role_activity"),
  );

  const signal = $derived(roleEvents.at(-1) ?? null);
  const totalTokens = $derived(
    roleEvents.reduce(
      (sum, ev) =>
        ev.type === "role_activity"
          ? sum + (ev.input_tokens || 0) + (ev.output_tokens || 0)
          : sum,
      0,
    ),
  );

  const isRunning = $derived(
    node.status === "running" ||
      (node.status === "waiting" && signal?.status === "running"),
  );
  const statusText = $derived(agentStatusLabel(node.status, node.wait_reason));
  const statusDetail = $derived(
    agentStatusDetail(node.status, node.wait_reason, node.wait_target),
  );
  const summaryText = $derived(
    generationStatus ||
      (node.status === "waiting" && node.wait_target?.trim() ? statusDetail : "") ||
      signal?.summary ||
      node.result,
  );
  const showStatusText = $derived(
    node.status === "failed" ||
      node.status === "waiting" ||
      node.status === "cancelled",
  );
</script>

<button
  type="button"
  class="member-row"
  class:selected
  class:running={isRunning}
  data-role={node.role}
  title={`${displayName} · ${statusDetail}`}
  {onclick}
>
  <span class="member-avatar" data-role={node.role}>
    {#if node.role === "assistant"}
      <Compass size={13} />
    {:else if node.role === "tech_director"}
      <Layers size={13} />
    {:else if node.role === "quality_gate"}
      <ShieldCheck size={13} />
    {:else}
      <Terminal size={13} />
    {/if}
    <span
      class="avatar-dot status-dot"
      class:running={isRunning}
      class:succeeded={node.status === "succeeded"}
      class:failed={node.status === "failed"}
      class:waiting={node.status === "waiting"}
    ></span>
  </span>

  <div class="member-main">
    <div class="member-top">
      <strong class="member-name">{displayName}</strong>
      {#if showStatusText}
        <span
          class="member-status"
          class:failed={node.status === "failed"}
          class:waiting={node.status === "waiting"}
          title={statusDetail}
        >
          {statusText}
        </span>
      {/if}
    </div>

    {#if summaryText}
      <p class="member-summary">{summaryText}</p>
    {/if}

    {#if signal?.model || totalTokens > 0 || messageCount > 0}
      <div class="member-meta">
        {#if signal?.model}
          <span class="member-model">{signal.model}</span>
        {/if}
        <span class="member-counters">
          {#if totalTokens > 0}
            <span class="tabular">{formatTokens(totalTokens)} tok</span>
          {/if}
          {#if messageCount > 0}
            <span class="member-count tabular">
              <MessageSquare size={10} />
              {messageCount}
            </span>
          {/if}
        </span>
      </div>
    {/if}
  </div>
</button>

<style>
  .member-row {
    width: 100%;
    display: flex;
    align-items: flex-start;
    gap: 9px;
    padding: 8px 9px;
    border-radius: var(--radius-sm);
    background: transparent;
    border: 1px solid transparent;
    text-align: left;
    white-space: normal;
    transition:
      background 0.14s ease,
      border-color 0.14s ease;
  }

  .member-row:hover {
    background: var(--bg-surface);
    border-color: var(--border-subtle);
  }

  .member-row.selected {
    background: var(--bg-surface-2);
    border-color: var(--border);
  }

  .member-avatar {
    position: relative;
    width: 26px;
    height: 26px;
    border-radius: 7px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    margin-top: 1px;
    background: var(--role-assistant-soft);
    color: var(--role-assistant);
    border: 1px solid color-mix(in srgb, var(--role-assistant) 24%, transparent);
  }

  .member-avatar[data-role="tech_director"] {
    background: var(--role-director-soft);
    color: var(--role-director);
    border-color: color-mix(in srgb, var(--role-director) 24%, transparent);
  }

  .member-avatar[data-role="quality_gate"] {
    background: var(--role-qa-soft);
    color: var(--role-qa);
    border-color: color-mix(in srgb, var(--role-qa) 24%, transparent);
  }

  .member-avatar[data-role="executor"] {
    background: var(--role-executor-soft);
    color: var(--role-executor);
    border-color: color-mix(in srgb, var(--role-executor) 24%, transparent);
  }

  .avatar-dot {
    position: absolute;
    right: -2px;
    bottom: -2px;
    width: 7px;
    height: 7px;
    box-shadow: 0 0 0 2px var(--bg-rail);
  }

  .member-row.selected .avatar-dot {
    box-shadow: 0 0 0 2px var(--bg-surface-2);
  }

  .member-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .member-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .member-name {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .member-status {
    font-size: 10.5px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .member-status.failed {
    color: var(--status-danger);
  }

  .member-status.waiting {
    color: var(--status-warn);
  }

  .member-summary {
    font-size: 11.5px;
    line-height: 1.45;
    color: var(--text-secondary);
    display: -webkit-box;
    -webkit-line-clamp: 1;
    line-clamp: 1;
    -webkit-box-orient: vertical;
    overflow: hidden;
    overflow-wrap: anywhere;
  }

  .member-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    font-size: 10.5px;
    color: var(--text-muted);
    margin-top: 1px;
  }

  .member-model {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .member-counters {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
    margin-left: auto;
  }

  .member-count {
    display: inline-flex;
    align-items: center;
    gap: 3px;
  }
</style>
