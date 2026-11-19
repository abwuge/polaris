<script lang="ts">
  import {
    Compass,
    Layers,
    Terminal,
    ShieldCheck,
    MessageSquare,
    GitBranch,
  } from "@lucide/svelte";
  import type { AgentNode, Event } from "../lib/protocol/generated";
  import { roleLabel, agentStatusLabel } from "../lib/i18n";
  import { formatTokens } from "../lib/format";

  let {
    node,
    events,
    messageCount = 0,
    selected,
    onclick,
  }: {
    node: AgentNode;
    events: Event[];
    messageCount?: number;
    selected: boolean;
    onclick: () => void;
  } = $props();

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
    node.status === "running" || signal?.status === "running",
  );
</script>

<button
  type="button"
  class="role-card"
  class:selected
  class:running={isRunning}
  data-role={node.role}
  {onclick}
>
  <div class="role-card-head">
    <div class="role-card-id">
      <span class="role-icon" data-role={node.role}>
        {#if node.role === "assistant"}
          <Compass size={14} />
        {:else if node.role === "tech_director"}
          <Layers size={14} />
        {:else if node.role === "quality_gate"}
          <ShieldCheck size={14} />
        {:else}
          <Terminal size={14} />
        {/if}
      </span>
      <div class="role-titles">
        <strong class="role-title">{node.title}</strong>
        <span class="role-sub">
          <span>{roleLabel(node.role)}</span>
          {#if signal?.model}
            <span class="sep">·</span>
            <span class="role-model">{signal.model}</span>
          {/if}
        </span>
      </div>
    </div>

    <span
      class="pill role-status"
      class:running={isRunning}
      class:succeeded={node.status === "succeeded"}
      class:failed={node.status === "failed"}
      class:waiting={node.status === "waiting"}
    >
      <span
        class="status-dot"
        class:running={isRunning}
        class:succeeded={node.status === "succeeded"}
        class:failed={node.status === "failed"}
        class:waiting={node.status === "waiting"}
      ></span>
      {agentStatusLabel(node.status)}
    </span>
  </div>

  {#if signal?.summary}
    <p class="role-summary">{signal.summary}</p>
  {:else if node.result}
    <p class="role-summary">{node.result}</p>
  {/if}

  <div class="role-card-foot">
    {#if node.branch}
      <span class="role-chip mono" title={node.branch}>
        <GitBranch size={11} />
        <span class="truncate">{node.branch}</span>
      </span>
    {/if}
    <div class="role-foot-right">
      {#if totalTokens > 0}
        <span class="role-chip tabular">{formatTokens(totalTokens)} tok</span>
      {/if}
      {#if messageCount > 0}
        <span class="role-chip tabular">
          <MessageSquare size={11} />
          {messageCount}
        </span>
      {/if}
    </div>
  </div>
</button>

<style>
  .role-card {
    width: 100%;
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
    padding: 12px 13px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
    position: relative;
    transition:
      border-color 0.16s ease,
      background 0.16s ease,
      box-shadow 0.16s ease;
  }

  .role-card:hover {
    background: var(--bg-surface-2);
    border-color: var(--border);
  }

  .role-card.selected {
    background: color-mix(in srgb, var(--accent) 8%, var(--bg-surface));
    border-color: var(--accent-border);
    box-shadow: 0 0 0 1px var(--accent-soft), var(--shadow-sm);
  }

  .role-card.running {
    border-color: color-mix(in srgb, var(--status-running) 28%, var(--border));
  }

  .role-card-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 8px;
  }

  .role-card-id {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
  }

  .role-icon {
    width: 28px;
    height: 28px;
    border-radius: 8px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--accent-soft);
    color: var(--accent);
  }

  .role-icon[data-role="tech_director"] {
    background: var(--status-director-soft);
    color: var(--status-director);
  }

  .role-icon[data-role="quality_gate"] {
    background: var(--status-info-soft);
    color: var(--status-info);
  }

  .role-icon[data-role="executor"] {
    background: var(--status-running-soft);
    color: var(--status-running);
  }

  .role-titles {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .role-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .role-sub {
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    color: var(--text-muted);
    min-width: 0;
  }

  .role-model {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sep {
    opacity: 0.5;
  }

  .role-status {
    font-size: 10.5px;
    padding: 2px 7px;
    flex-shrink: 0;
  }

  .role-status .status-dot {
    width: 6px;
    height: 6px;
  }

  .role-summary {
    font-size: 12px;
    line-height: 1.5;
    color: var(--text-secondary);
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    overflow-wrap: anywhere;
  }

  .role-card-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 18px;
  }

  .role-foot-right {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    margin-left: auto;
  }

  .role-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    color: var(--text-muted);
    max-width: 150px;
  }

  .role-chip.mono {
    font-family: var(--font-mono);
  }

  .truncate {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
