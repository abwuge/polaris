<script lang="ts">
  import {
    ShieldAlert,
    Terminal,
    Flag,
    Power,
    Activity,
  } from "@lucide/svelte";
  import type {
    AgentNode,
    Decision,
    Event,
  } from "../lib/protocol/generated";
  import { memberLabel } from "../lib/chat";
  import { interventionLabel, deviationLabel, t } from "../lib/i18n";
  import { formatTime } from "../lib/format";
  import { formatCommandTimeoutSummary } from "../lib/tool-steps";
  import EntityText from "./EntityText.svelte";

  let {
    nodes,
    events,
    limit,
    decisions,
  }: {
    nodes: AgentNode[];
    events: Event[];
    limit: number;
    decisions: Decision[];
  } = $props();

  const notableEvents = $derived.by(() => {
    const recent: Event[] = [];
    for (let i = events.length - 1; i >= 0 && recent.length < limit; i--) {
      const { type } = events[i].kind;
      if (type === "tool_call" || type === "self_report" || type === "executor_exited") {
        recent.push(events[i]);
      }
    }
    return recent;
  });

  const orderedDecisions = $derived([...decisions].reverse());

  function levelTone(level: string): string {
    if (level === "terminate") return "danger";
    if (level === "correct") return "warn";
    if (level === "remind") return "info";
    return "success";
  }
</script>

<div class="activity-feed">
  {#if orderedDecisions.length > 0}
    <section class="feed-block">
      <div class="feed-head">
        <span class="feed-title">
          <ShieldAlert size={13} />
          {t("activity.qaDecisions")}
        </span>
        <span class="muted tabular">{orderedDecisions.length}</span>
      </div>
      <div class="decision-list">
        {#each orderedDecisions as d (d.id)}
          <article class="decision-card">
            <div class="row-between">
              <strong class="decision-agent">
                {memberLabel(nodes, d.agent_id)}
              </strong>
              <div class="row-gap">
                <span class={`pill ${levelTone(d.level)}`}>
                  {interventionLabel(d.level)}
                </span>
                {#if d.deviation !== "none"}
                  <span class="pill warn">{deviationLabel(d.deviation)}</span>
                {/if}
              </div>
            </div>
            <p class="decision-rationale"><EntityText text={d.rationale} compact /></p>
            {#if d.instruction}
              <div class="decision-instruction">
                <span>{t("activity.instruction")}</span><EntityText text={d.instruction} compact />
              </div>
            {/if}
            <div class="decision-foot muted tabular">
              <span>{t("activity.snapshot", { seq: d.applies_at })}</span>
              <span>{t("activity.confidence", { pct: Math.round(d.confidence * 100) })}</span>
            </div>
          </article>
        {/each}
      </div>
    </section>
  {/if}

  <section class="feed-block">
    <div class="feed-head">
      <span class="feed-title">
        <Activity size={13} />
        {t("activity.eventStream")}
      </span>
      <span class="muted tabular">{notableEvents.length}</span>
    </div>

    {#if notableEvents.length > 0}
      <div class="event-list">
        {#each notableEvents as ev (ev.seq)}
          <div class="event-row">
            <span class="event-icon" data-kind={ev.kind.type}>
              {#if ev.kind.type === "tool_call"}
                <Terminal size={12} />
              {:else if ev.kind.type === "executor_exited"}
                <Power size={12} />
              {:else}
                <Flag size={12} />
              {/if}
            </span>
            <div class="event-body">
              <div class="event-meta">
                {#if ev.agent_id}
                  <strong>{memberLabel(nodes, ev.agent_id)}</strong>
                {/if}
                <time class="muted tabular">{formatTime(ev.timestamp)}</time>
              </div>
              {#if ev.kind.type === "tool_call"}
                <div class="event-text mono">
                  {ev.kind.tool}
                  {#if ev.kind.command}
                    · {ev.kind.command}
                  {:else if ev.kind.file}
                    · <EntityText text={ev.kind.file} compact />
                  {/if}
                </div>
                {#if ev.kind.timeout}
                  <div class="event-error">{formatCommandTimeoutSummary(ev.kind.timeout)}</div>
                  <div class="event-text">{t("tool.timeoutSideEffectsHint")}</div>
                  {#if ev.kind.error}
                    <div class="event-text mono">{ev.kind.error}</div>
                  {/if}
                {:else if ev.kind.error}
                  <div class="event-error"><EntityText text={ev.kind.error} compact /></div>
                {:else if ev.kind.exit_code !== null && ev.kind.exit_code !== 0}
                  <div class="event-error">{t("activity.exitCode", { code: ev.kind.exit_code })}</div>
                {/if}
              {:else if ev.kind.type === "self_report"}
                <div class="event-text">
                  <EntityText
                    text={t("activity.stepAction", { step: ev.kind.step, action: ev.kind.current_action })}
                    compact
                  />
                </div>
                {#if ev.kind.blocked}
                  <div class="event-error">
                    <EntityText text={t("activity.blocked", { reason: ev.kind.blocked })} compact />
                  </div>
                {/if}
              {:else if ev.kind.type === "executor_exited"}
                <div class="event-text">
                  <EntityText
                    text={t("activity.finished", { code: ev.kind.exit_code, reason: ev.kind.reason })}
                    compact
                  />
                </div>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    {:else}
      <div class="feed-empty">{t("activity.empty")}</div>
    {/if}
  </section>
</div>

<style>
  .activity-feed {
    display: flex;
    flex-direction: column;
    gap: 18px;
  }

  .feed-block {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .feed-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 2px;
  }

  .feed-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11.5px;
    font-weight: 600;
    letter-spacing: 0.03em;
    color: var(--text-muted);
    text-transform: uppercase;
  }

  .decision-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .decision-card {
    padding: 11px 12px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .decision-agent {
    font-size: 12.5px;
    font-weight: 600;
  }

  .decision-rationale {
    font-size: 12px;
    line-height: 1.55;
    color: var(--text-secondary);
  }

  .decision-instruction {
    font-size: 12px;
    padding: 7px 9px;
    border-radius: var(--radius-xs);
    background: var(--bg-surface-2);
    border-left: 2px solid var(--accent);
    color: var(--text-primary);
    line-height: 1.5;
  }

  .decision-instruction span {
    color: var(--accent);
    font-weight: 600;
  }

  .decision-foot {
    display: flex;
    justify-content: space-between;
    font-size: 11px;
  }

  .event-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .event-row {
    display: flex;
    align-items: flex-start;
    gap: 9px;
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
  }

  .event-icon {
    width: 22px;
    height: 22px;
    border-radius: 6px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    margin-top: 1px;
  }

  .event-icon[data-kind="anomaly_signal"] {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .event-icon[data-kind="checkpoint_created"] {
    background: var(--status-success-soft);
    color: var(--status-success);
  }

  .event-icon[data-kind="tool_call"] {
    background: var(--status-info-soft);
    color: var(--status-info);
  }

  .event-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .event-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    font-size: 11.5px;
  }

  .event-meta strong {
    font-weight: 600;
    color: var(--text-primary);
  }

  .event-text {
    font-size: 12px;
    line-height: 1.5;
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  .event-text.mono {
    font-family: var(--font-mono);
    font-size: 11.5px;
  }

  .event-error {
    font-size: 11.5px;
    color: var(--status-danger);
    overflow-wrap: anywhere;
  }

  .feed-empty {
    padding: 20px 14px;
    text-align: center;
    font-size: 12.5px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }
</style>
