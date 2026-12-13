<script lang="ts">
  import { Info } from "@lucide/svelte";
  import { t } from "../lib/i18n";

  let {
    text,
    label,
    align = "start",
  }: {
    text: string;
    label?: string;
    align?: "start" | "center" | "end";
  } = $props();

  const tipId = $props.id();
  let pinned = $state(false);
  let root: HTMLSpanElement;

  function dismissOutside(event: PointerEvent): void {
    if (pinned && !root.contains(event.target as Node)) {
      pinned = false;
    }
  }

  function handleKeyDown(event: KeyboardEvent): void {
    if (event.key === "Escape" && pinned) {
      event.preventDefault();
      pinned = false;
    }
  }
</script>

<svelte:window onpointerdown={dismissOutside} onkeydown={handleKeyDown} />

<span
  class="info-hint"
  class:is-open={pinned}
  class:align-center={align === "center"}
  class:align-end={align === "end"}
  bind:this={root}
>
  <button
    type="button"
    class="info-hint-trigger"
    aria-label={label ?? t("common.viewDetails")}
    aria-expanded={pinned}
    aria-describedby={tipId}
    onclick={(event) => {
      event.preventDefault();
      event.stopPropagation();
      pinned = !pinned;
    }}
  >
    <Info size={13} />
  </button>
  <span id={tipId} class="info-hint-popover" role="tooltip">{text}</span>
</span>

<style>
  .info-hint {
    position: relative;
    display: inline-flex;
    align-items: center;
    vertical-align: middle;
    flex-shrink: 0;
  }

  .info-hint-trigger {
    width: 18px;
    height: 18px;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: transparent;
    color: var(--text-muted);
    display: inline-grid;
    place-items: center;
    cursor: pointer;
    transition: color 0.14s ease, background 0.14s ease;
  }

  .info-hint-trigger:hover,
  .info-hint-trigger:focus-visible,
  .info-hint.is-open .info-hint-trigger {
    color: var(--text-primary);
    background: var(--bg-elevated);
  }

  .info-hint-popover {
    position: absolute;
    bottom: calc(100% + 7px);
    left: 0;
    z-index: 40;
    width: max-content;
    max-width: min(280px, calc(100vw - 40px));
    padding: 8px 11px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--border-strong);
    background: var(--bg-surface);
    color: var(--text-secondary);
    box-shadow: var(--shadow-md);
    font-size: 12px;
    font-weight: 400;
    line-height: 1.55;
    white-space: normal;
    text-align: left;
    opacity: 0;
    visibility: hidden;
    pointer-events: none;
    transform: translateY(4px);
    transition: opacity 0.14s ease, transform 0.14s ease, visibility 0.14s ease;
  }

  .info-hint.align-center .info-hint-popover {
    left: 50%;
    transform: translateX(-50%) translateY(4px);
  }

  .info-hint.align-end .info-hint-popover {
    left: auto;
    right: 0;
  }

  .info-hint:hover .info-hint-popover,
  .info-hint:focus-within .info-hint-popover,
  .info-hint.is-open .info-hint-popover {
    opacity: 1;
    visibility: visible;
    transform: translateY(0);
  }

  .info-hint.align-center:hover .info-hint-popover,
  .info-hint.align-center:focus-within .info-hint-popover,
  .info-hint.align-center.is-open .info-hint-popover {
    transform: translateX(-50%) translateY(0);
  }

  .info-hint.is-open .info-hint-popover {
    pointer-events: auto;
  }
</style>
