<script lang="ts">
  import { tick, type Snippet } from "svelte";
  import { effortLabel, t } from "../lib/i18n";

  let {
    button = $bindable(),
    buttonClass,
    label,
    modelName,
    listId,
    expanded,
    disabled = false,
    levels,
    effort,
    onEffortChange,
    onclick,
    children,
  }: {
    button?: HTMLButtonElement;
    buttonClass: string;
    label: string;
    modelName?: string;
    listId?: string;
    expanded?: boolean;
    disabled?: boolean;
    levels: string[];
    effort: string;
    onEffortChange: (value: string) => void;
    onclick: () => void;
    children: Snippet;
  } = $props();

  const id = $props.id();
  const lastIndex = $derived(levels.length - 1);
  const adjustable = $derived(!disabled && lastIndex > 0);
  const index = $derived(levels.indexOf(effort));
  const levelLabel = $derived(effortLabel(effort));
  const hint = $derived(t("effort.hint", { level: levelLabel }));

  type ButtonPointerEvent = PointerEvent & { currentTarget: HTMLButtonElement };

  let range = $state<HTMLInputElement>();
  let hovered = $state(false);
  let focused = $state(false);
  let dragging = $state(false);
  let dragPct = $state<number | null>(null);
  let press:
    | { id: number; x: number; y: number; touch: boolean; moved: boolean }
    | undefined;
  let hold: ReturnType<typeof setTimeout> | undefined;
  let suppressClick = false;
  const visible = $derived(adjustable && (hovered || focused || dragging));

  const snappedPct = $derived(
    adjustable ? Math.round((index / lastIndex) * 100) : 0,
  );
  const fillPct = $derived(dragging && dragPct !== null ? dragPct : snappedPct);

  $effect(() => {
    if (!adjustable) cancelPress();
    return () => clearTimeout(hold);
  });

  function cancelPress(): void {
    clearTimeout(hold);
    press = undefined;
    dragging = false;
    dragPct = null;
  }

  function pointerDown(event: ButtonPointerEvent): void {
    if (!adjustable || !event.isPrimary || event.button !== 0) return;
    suppressClick = false;
    const touch = event.pointerType === "touch";
    press = {
      id: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      touch,
      moved: false,
    };
    event.currentTarget.setPointerCapture(event.pointerId);
    hold = setTimeout(() => {
      dragging = true;
      suppressClick = true;
    }, 450);
  }

  function updateFromPointer(x: number): void {
    if (!range) return;
    const bounds = range.getBoundingClientRect();
    if (!bounds.width) return;
    const fraction = Math.max(0, Math.min(1, (x - bounds.left) / bounds.width));
    dragPct = Math.round(fraction * 100);
    onEffortChange(levels[Math.round(fraction * lastIndex)]);
  }

  function pointerMove(event: PointerEvent): void {
    if (press?.id !== event.pointerId) return;
    const dx = Math.abs(event.clientX - press.x);
    const dy = Math.abs(event.clientY - press.y);
    if (!dragging) {
      if (dx < 6 && dy < 6) return;
      if (press.touch || dy >= dx) {
        suppressClick = true;
        cancelPress();
        return;
      }
      clearTimeout(hold);
      dragging = true;
      suppressClick = true;
    }
    press.moved ||= dx >= 6;
    if (press.moved) updateFromPointer(event.clientX);
  }

  function pointerUp(event: ButtonPointerEvent): void {
    if (press?.id !== event.pointerId) return;
    if (dragging && (press.moved || Math.abs(event.clientX - press.x) >= 6)) {
      updateFromPointer(event.clientX);
    }
    const bounds = event.currentTarget.getBoundingClientRect();
    if (
      event.clientX < bounds.left ||
      event.clientX > bounds.right ||
      event.clientY < bounds.top ||
      event.clientY > bounds.bottom
    ) {
      suppressClick = true;
    }
    hovered =
      event.pointerType === "mouse" &&
      event.clientX >= bounds.left &&
      event.clientX <= bounds.right &&
      event.clientY >= bounds.top &&
      event.clientY <= bounds.bottom;
    cancelPress();
  }

  function click(event: MouseEvent): void {
    if (suppressClick && event.detail !== 0) {
      event.stopPropagation();
      return;
    }
    hovered = false;
    onclick();
  }

  async function enterKeyboardMode(event: KeyboardEvent): Promise<void> {
    if (!adjustable || !event.shiftKey || event.key !== "ArrowDown") return;
    event.preventDefault();
    focused = true;
    await tick();
    if (visible) range?.focus();
  }

  function escapeRange(event: KeyboardEvent): void {
    if (event.key !== "Escape") return;
    event.preventDefault();
    hovered = false;
    button?.focus();
  }
</script>

<svelte:window
  onkeydown={(event) => {
    if (event.key === "Escape") hovered = false;
  }}
/>

<div
  class="effort-control"
  class:is-dragging={dragging}
  class:is-focused={focused}
>
  {#if adjustable}
    <div class="effort-float" aria-hidden="true">
      <strong class="float-level">{levelLabel}</strong>
    </div>
  {/if}

  <button
    class={buttonClass}
    class:adjustable
    class:dragging
    style:--effort-pct={`${fillPct}%`}
    type="button"
    bind:this={button}
    {disabled}
    title={adjustable ? t("effort.adjustableTitle", { level: levelLabel }) : levelLabel ? t("effort.staticTitle", { level: levelLabel }) : undefined}
    data-effort={effort || undefined}
    aria-label={label}
    aria-expanded={expanded}
    aria-controls={listId}
    aria-describedby={adjustable ? id : undefined}
    aria-keyshortcuts={adjustable ? "Shift+ArrowDown" : undefined}
    onclick={click}
    onkeydown={enterKeyboardMode}
    onpointerenter={(event) => {
      hovered = event.pointerType === "mouse";
    }}
    onpointerleave={() => {
      hovered = false;
    }}
    onpointerdown={pointerDown}
    onpointermove={pointerMove}
    onpointerup={pointerUp}
    onlostpointercapture={cancelPress}
    onpointercancel={cancelPress}
    oncontextmenu={(event) => {
      if (adjustable && press?.touch) event.preventDefault();
    }}
  >
    {#if adjustable}
      <span class="effort-fill" aria-hidden="true"></span>
      <span class="effort-notches" aria-hidden="true">
        {#each levels as _, dotIdx (dotIdx)}
          <span class="effort-notch" class:filled={dotIdx <= index}></span>
        {/each}
      </span>
    {/if}
    <span class="effort-inner">
      {@render children()}
      {#if adjustable}
        <span class="effort-bars" aria-hidden="true">
          {#each levels as _, barIdx (barIdx)}
            <span
              class="effort-bar"
              class:active={barIdx <= index}
              style:--bar-h={`${Math.round(35 + ((barIdx + 1) / levels.length) * 65)}%`}
            ></span>
          {/each}
        </span>
      {:else if levelLabel}
        <span class="effort-pill-tag">{levelLabel}</span>
      {/if}
    </span>
  </button>

  {#if adjustable}
    <span {id} hidden>{hint}</span>
    <input
      class:visible
      type="range"
      tabindex="-1"
      min="0"
      max={lastIndex}
      step="1"
      value={index}
      aria-label={modelName ? t("effort.ariaWithModel", { model: modelName }) : t("effort.aria")}
      aria-valuetext={levelLabel}
      bind:this={range}
      onfocus={() => {
        focused = true;
      }}
      onblur={() => {
        focused = false;
      }}
      onkeydown={escapeRange}
      oninput={(event) =>
        onEffortChange(levels[event.currentTarget.valueAsNumber])}
    />
  {/if}
</div>

<style>
  .effort-control {
    position: relative;
    min-width: 0;
  }

  .adjustable {
    position: relative;
    overflow: hidden;
    display: flex;
    touch-action: pan-y;
    -webkit-touch-callout: none;
    user-select: none;
    transition:
      border-color 0.16s ease,
      box-shadow 0.16s ease,
      transform 0.18s cubic-bezier(0.22, 1, 0.36, 1),
      background 0.14s ease;
  }

  .adjustable:active:not(:disabled) {
    transform: none;
  }

  .adjustable.dragging {
    cursor: ew-resize;
    border-color: var(--link-color) !important;
    box-shadow: 0 0 0 3px var(--link-soft);
    transform: scale(1.02);
  }

  .effort-fill {
    position: absolute;
    inset: 0 auto 0 0;
    width: var(--effort-pct, 0%);
    background: linear-gradient(
      90deg,
      color-mix(in srgb, var(--link-color) 18%, transparent),
      color-mix(in srgb, var(--link-color) 42%, transparent)
    );
    border-right: 1.5px solid color-mix(in srgb, var(--link-color) 70%, transparent);
    opacity: 0.35;
    pointer-events: none;
    transition:
      width 0.18s cubic-bezier(0.22, 1, 0.36, 1),
      opacity 0.16s ease;
  }

  .adjustable:hover .effort-fill,
  .effort-control.is-focused .effort-fill {
    opacity: 0.6;
  }

  .adjustable.dragging .effort-fill {
    opacity: 1;
    transition:
      width 0.05s linear,
      opacity 0.1s ease;
  }

  .effort-notches {
    position: absolute;
    inset: auto 10px 3px 10px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    pointer-events: none;
    opacity: 0;
    transition: opacity 0.16s ease;
  }

  .adjustable.dragging .effort-notches,
  .effort-control.is-focused .effort-notches {
    opacity: 0.7;
  }

  .effort-notch {
    width: 3px;
    height: 3px;
    border-radius: 50%;
    background: var(--text-muted);
    transition: background 0.12s ease, transform 0.12s ease;
  }

  .effort-notch.filled {
    background: var(--link-color);
    transform: scale(1.15);
  }

  .effort-inner {
    position: relative;
    z-index: 1;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    width: 100%;
    pointer-events: none;
  }

  .effort-bars {
    margin-left: auto;
    display: inline-flex;
    align-items: flex-end;
    gap: 2px;
    height: 11px;
    flex-shrink: 0;
  }

  .effort-bar {
    width: 2.5px;
    height: var(--bar-h, 60%);
    border-radius: 1px;
    background: var(--border-strong);
    transition: background 0.14s ease, transform 0.14s ease;
  }

  .effort-bar.active {
    background: var(--link-color);
  }

  .effort-pill-tag {
    margin-left: auto;
    font-size: 10.5px;
    font-weight: 600;
    padding: 0 5px;
    border-radius: var(--radius-pill);
    background: var(--link-soft);
    color: var(--link-color);
    line-height: 1.5;
    flex-shrink: 0;
  }

  /* Live floating indicator bubble shown while dragging or keyboard adjusting */
  .effort-float {
    position: absolute;
    bottom: calc(100% + 7px);
    left: 50%;
    transform: translateX(-50%) translateY(5px) scale(0.94);
    opacity: 0;
    pointer-events: none;
    z-index: 30;
    display: inline-flex;
    align-items: center;
    padding: 3px 9px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    border: 1px solid var(--link-color);
    box-shadow: var(--shadow-md);
    font-size: 11.5px;
    white-space: nowrap;
    transition:
      opacity 0.14s ease,
      transform 0.16s cubic-bezier(0.22, 1, 0.36, 1);
  }

  .effort-control.is-dragging .effort-float,
  .effort-control.is-focused .effort-float {
    opacity: 1;
    transform: translateX(-50%) translateY(0) scale(1);
  }

  .float-level {
    color: var(--link-color);
    font-weight: 650;
  }

  /* Keep native accessible range input strictly inside the button bounds */
  input[type="range"] {
    appearance: none;
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    margin: 0;
    padding: 0;
    border: 0;
    opacity: 0;
    visibility: hidden;
    pointer-events: none;
  }

  input.visible {
    visibility: visible;
  }
</style>
