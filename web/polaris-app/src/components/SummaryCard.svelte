<script lang="ts">
  import type { SummaryCardData } from "../lib/rich-markdown";
  import EntityText from "./EntityText.svelte";

  let {
    data,
    pending = false,
    workspace,
  }: {
    data: SummaryCardData;
    pending?: boolean;
    workspace?: string;
  } = $props();

  const dotClass = $derived(
    data.status === "ok"
      ? "succeeded"
      : data.status === "warn"
        ? "waiting"
        : data.status === "error"
          ? "failed"
          : "running",
  );

  const showBadge = $derived(Boolean(data.badge));
</script>

<section
  class="summary-card"
  class:is-pending={pending}
  data-rich-block="summary"
  data-status={data.status}
  aria-label={data.title || undefined}
>
  {#if data.title || showBadge}
    <header class="sc-head">
      <div class="sc-title-wrap">
        <span class={`status-dot ${dotClass}`} aria-hidden="true"></span>
        {#if data.title}
          <strong class="sc-title"><EntityText text={data.title} {workspace} compact /></strong>
        {/if}
      </div>
      {#if showBadge}
        <span class={`sc-badge is-${data.status}`}>{data.badge}</span>
      {/if}
    </header>
  {/if}

  {#if data.summary}
    <p class="sc-summary"><EntityText text={data.summary} {workspace} /></p>
  {/if}

  {#if data.metrics.length > 0}
    <dl
      class="sc-metrics"
      style={`--sc-cols: ${Math.min(Math.max(data.metrics.length, 1), 3)}`}
    >
      {#each data.metrics as metric (`${metric.label}:${metric.value}`)}
        <div class="sc-metric">
          <dt>{metric.label}</dt>
          <dd class="tabular"><EntityText text={metric.value} {workspace} compact /></dd>
        </div>
      {/each}
    </dl>
  {/if}
</section>

<style>
  .summary-card {
    margin: 0.55em 0 0.85em;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 9px;
  }

  .summary-card[data-status="warn"] {
    border-color: color-mix(in srgb, var(--status-warn) 34%, var(--border));
  }

  .summary-card[data-status="error"] {
    border-color: color-mix(in srgb, var(--status-danger) 36%, var(--border));
  }

  .summary-card.is-pending {
    opacity: 0.82;
  }

  .sc-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .sc-title-wrap {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .sc-title {
    font-size: 13.5px;
    font-weight: 650;
    color: var(--text-primary);
    line-height: 1.35;
  }

  .sc-badge {
    font-size: 11px;
    font-weight: 550;
    line-height: 1.3;
    padding: 2px 8px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    border: 1px solid var(--border);
  }

  .sc-badge.is-ok {
    background: var(--status-success-soft);
    color: var(--status-success);
    border-color: color-mix(in srgb, var(--status-success) 28%, transparent);
  }

  .sc-badge.is-info {
    background: var(--status-info-soft);
    color: var(--status-info);
    border-color: color-mix(in srgb, var(--status-info) 28%, transparent);
  }

  .sc-badge.is-warn {
    background: var(--status-warn-soft);
    color: var(--status-warn);
    border-color: color-mix(in srgb, var(--status-warn) 30%, transparent);
  }

  .sc-badge.is-error {
    background: var(--status-danger-soft);
    color: var(--status-danger);
    border-color: color-mix(in srgb, var(--status-danger) 30%, transparent);
  }

  .sc-summary {
    margin: 0;
    font-size: 13px;
    line-height: 1.55;
    color: var(--text-secondary);
  }

  .sc-metrics {
    margin: 0;
    display: grid;
    grid-template-columns: repeat(var(--sc-cols, 3), minmax(0, 1fr));
    gap: 7px;
  }

  @media (max-width: 560px) {
    .sc-metrics {
      grid-template-columns: repeat(auto-fit, minmax(120px, 1fr));
    }
  }

  .sc-metric {
    margin: 0;
    padding: 7px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    min-width: 0;
  }

  .sc-metric dt {
    font-size: 11px;
    color: var(--text-muted);
    line-height: 1.3;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .sc-metric dd {
    margin: 2px 0 0;
    font-size: 12.5px;
    font-weight: 620;
    color: var(--text-primary);
    line-height: 1.35;
    overflow-wrap: anywhere;
  }
</style>
