<script lang="ts">
  import { BrainCircuit } from "@lucide/svelte";

  let {
    enabled,
    disabled = false,
    compact = false,
    tooltipAlign = "end",
    ontoggle,
  }: {
    enabled: boolean;
    disabled?: boolean;
    compact?: boolean;
    tooltipAlign?: "start" | "end";
    ontoggle: (enabled: boolean) => void | Promise<void>;
  } = $props();

  const tooltipId = $props.id();
  let updating = $state(false);

  async function toggle(): Promise<void> {
    updating = true;
    try {
      await ontoggle(!enabled);
    } finally {
      updating = false;
    }
  }
</script>

<span class="memory-toggle" class:align-start={tooltipAlign === "start"}>
  <button
    type="button"
    class="mem-pill"
    class:on={enabled}
    class:off={!enabled}
    class:compact
    aria-label="停用本次任务的长期记忆"
    aria-pressed={!enabled}
    aria-describedby={tooltipId}
    disabled={disabled || updating}
    onclick={toggle}
  >
    <span class="mem-icon" aria-hidden="true">
      <BrainCircuit size={14} />
      {#if !enabled}
        <span class="mem-slash"></span>
      {/if}
    </span>
    <span class="mem-label">
      {#if compact}
        {enabled ? "记忆开" : "记忆关"}
      {:else}
        {enabled ? "长期记忆 · 开" : "长期记忆 · 关"}
      {/if}
    </span>
    {#if enabled}
      <span class="mem-dot" aria-hidden="true"></span>
    {/if}
  </button>
  <span class="tooltip" id={tooltipId} role="tooltip">
    {enabled ? "长期记忆已开启（点击关闭）" : "长期记忆已关闭（点击开启）"}
  </span>
</span>

<style>
  .memory-toggle {
    position: relative;
    display: inline-flex;
  }

  .mem-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 10px;
    border-radius: var(--radius-pill);
    font-size: 12px;
    font-weight: 550;
    line-height: 1.3;
    transition:
      background 0.14s ease,
      border-color 0.14s ease,
      color 0.14s ease;
  }

  .mem-pill.compact {
    padding: 4px 8px;
    font-size: 11.5px;
  }

  .mem-pill.on {
    background: var(--status-success-soft);
    border: 1px solid color-mix(in srgb, var(--status-success) 38%, transparent);
    color: var(--status-success);
  }

  .mem-pill.on:hover:not(:disabled) {
    background: color-mix(in srgb, var(--status-success) 20%, transparent);
    border-color: color-mix(in srgb, var(--status-success) 55%, transparent);
  }

  .mem-pill.off {
    background: transparent;
    border: 1px dashed var(--border-strong);
    color: var(--text-muted);
  }

  .mem-pill.off:hover:not(:disabled) {
    background: var(--bg-surface-2);
    color: var(--text-secondary);
  }

  .mem-icon {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }

  .mem-slash {
    position: absolute;
    width: 16px;
    height: 1.5px;
    background: currentColor;
    transform: rotate(-45deg);
    border-radius: 1px;
  }

  .mem-dot {
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: currentColor;
    flex-shrink: 0;
  }

  .tooltip {
    position: absolute;
    inset-block-start: calc(100% + 6px);
    inset-inline-end: 0;
    z-index: 10;
    visibility: hidden;
    padding: 4px 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    box-shadow: var(--shadow-md);
    font-size: 11.5px;
    white-space: nowrap;
  }

  .align-start .tooltip {
    inset-inline: 0 auto;
  }

  .memory-toggle:hover .tooltip,
  button:focus-visible + .tooltip {
    visibility: visible;
  }
</style>
