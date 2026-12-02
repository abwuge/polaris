<script lang="ts">
  import { HatGlasses } from "@lucide/svelte";

  let {
    enabled,
    disabled = false,
    tooltipAlign = "end",
    ontoggle,
  }: {
    enabled: boolean;
    disabled?: boolean;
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
    class="icon-btn"
    aria-label="停用本次任务的长期记忆"
    aria-pressed={!enabled}
    aria-describedby={tooltipId}
    disabled={disabled || updating}
    onclick={toggle}
  >
    <HatGlasses size={16} aria-hidden="true" />
  </button>
  <span class="tooltip" id={tooltipId} role="tooltip">
    {enabled ? "长期记忆已开启" : "长期记忆已关闭"}
  </span>
</span>

<style>
  .memory-toggle {
    position: relative;
    display: inline-flex;
  }

  button.icon-btn {
    color: var(--text-muted);
  }

  button.icon-btn[aria-pressed="true"] {
    background: var(--bg-elevated);
    color: var(--text-primary);
  }

  .tooltip {
    position: absolute;
    inset-block-start: 100%;
    inset-inline-end: 0;
    z-index: 5;
    visibility: hidden;
    padding: 4px 8px;
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-elevated);
    color: var(--text-primary);
    box-shadow: var(--shadow-sm);
    font-size: 12px;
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
