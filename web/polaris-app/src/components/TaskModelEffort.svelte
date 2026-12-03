<script lang="ts">
  import { tick, type Snippet } from "svelte";
  import type { ReasoningEffort } from "../lib/protocol/generated";

  let {
    button = $bindable(), buttonClass, label, modelName, listId, expanded,
    disabled = false, levels = [], effort, onEffortChange, onclick, children,
  }: {
    button?: HTMLButtonElement;
    buttonClass: string;
    label: string;
    modelName?: string;
    listId?: string;
    expanded?: boolean;
    disabled?: boolean;
    levels?: ReasoningEffort[];
    effort?: ReasoningEffort;
    onEffortChange?: (value: ReasoningEffort | undefined) => void;
    onclick: () => void;
    children: Snippet;
  } = $props();

  const id = $props.id();
  const labels: Record<ReasoningEffort, string> = {
    none: "关闭", minimal: "极低", low: "低", medium: "中",
    high: "高", xhigh: "超高", max: "最大", ultra: "极限",
  };
  const adjustable = $derived(!disabled && levels.length > 0);
  const index = $derived(effort === undefined ? 0 : levels.indexOf(effort) + 1);
  const levelLabel = $derived(index ? labels[levels[index - 1]] : "默认");
  const hint = $derived(`思考强度：${levelLabel}。横拖调档；触屏先长按。键盘按 Shift+↓。`);

  type ButtonPointerEvent = PointerEvent & { currentTarget: HTMLButtonElement };

  let range = $state<HTMLInputElement>();
  let hovered = $state(false);
  let focused = $state(false);
  let dragging = $state(false);
  let press: { id: number; x: number; y: number; touch: boolean; moved: boolean } | undefined;
  let hold: ReturnType<typeof setTimeout> | undefined;
  let suppressClick = false;
  const visible = $derived(adjustable && (hovered || focused || dragging));

  $effect(() => {
    if (!adjustable) cancelPress();
    return () => clearTimeout(hold);
  });

  function cancelPress(): void {
    clearTimeout(hold);
    press = undefined;
    dragging = false;
  }

  function pointerDown(event: ButtonPointerEvent): void {
    if (!adjustable || !event.isPrimary || event.button !== 0) return;
    suppressClick = false;
    const touch = event.pointerType === "touch";
    press = { id: event.pointerId, x: event.clientX, y: event.clientY, touch, moved: false };
    event.currentTarget.setPointerCapture(event.pointerId);
    hold = setTimeout(() => {
      dragging = true;
      suppressClick = true;
    }, 450);
  }

  function updateFromPointer(x: number): void {
    if (!range) return;
    const bounds = range.getBoundingClientRect();
    const fraction = Math.max(0, Math.min(1, (x - bounds.left) / bounds.width));
    onEffortChange?.(levels[Math.round(fraction * levels.length) - 1]);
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
    if (dragging && (press.moved || Math.abs(event.clientX - press.x) >= 6)) updateFromPointer(event.clientX);
    const bounds = event.currentTarget.getBoundingClientRect();
    if (event.clientX < bounds.left || event.clientX > bounds.right ||
        event.clientY < bounds.top || event.clientY > bounds.bottom) suppressClick = true;
    hovered = event.pointerType === "mouse" && event.clientX >= bounds.left && event.clientX <= bounds.right &&
      event.clientY >= bounds.top && event.clientY <= bounds.bottom;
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

<svelte:window onkeydown={(event) => { if (event.key === "Escape") hovered = false; }} />
<div class="effort-control">
  <button class={buttonClass} class:adjustable type="button" bind:this={button} {disabled}
    aria-label={label} aria-expanded={expanded} aria-controls={listId}
    aria-describedby={adjustable ? id : undefined}
    aria-keyshortcuts={adjustable ? "Shift+ArrowDown" : undefined}
    title={adjustable ? hint : undefined} onclick={click} onkeydown={enterKeyboardMode}
    onpointerenter={(event) => { hovered = event.pointerType === "mouse"; }}
    onpointerleave={() => { hovered = false; }}
    onpointerdown={pointerDown} onpointermove={pointerMove} onpointerup={pointerUp}
    onlostpointercapture={cancelPress} onpointercancel={cancelPress}
    oncontextmenu={(event) => { if (adjustable && press?.touch) event.preventDefault(); }}>
    {@render children()}
  </button>
  {#if adjustable}
    <span {id} hidden>{hint}</span>
    <input class:visible type="range" tabindex="-1" min="0" max={levels.length} step="1" value={index}
      aria-label={modelName ? `思考强度 · ${modelName}` : "思考强度"} aria-valuetext={levelLabel}
      bind:this={range} onfocus={() => { focused = true; }} onblur={() => { focused = false; }}
      onkeydown={escapeRange}
      oninput={(event) => onEffortChange?.(levels[event.currentTarget.valueAsNumber - 1])} />
  {/if}
</div>

<style>
  .effort-control {
    position: relative;
    min-width: 0;
  }

  .adjustable {
    display: flex;
    touch-action: pan-y;
    -webkit-touch-callout: none;
    user-select: none;
  }

  .adjustable:active:not(:disabled) {
    transform: none;
  }

  input[type="range"] {
    appearance: none;
    position: absolute;
    inset-inline: 8px;
    bottom: 1px;
    width: calc(100% - 16px);
    height: 7px;
    margin: 0;
    background: transparent;
    color: var(--text-primary);
    visibility: hidden;
    /* The button distinguishes a short click from a drag. */
    pointer-events: none;
  }

  input.visible {
    visibility: visible;
  }

  input::-webkit-slider-runnable-track {
    height: 2px;
    background: var(--border-strong);
  }

  input::-moz-range-track {
    height: 2px;
    background: var(--border-strong);
  }

  input::-webkit-slider-thumb {
    appearance: none;
    width: 6px;
    height: 6px;
    margin-top: -2px;
    border-radius: 50%;
    background: currentColor;
  }

  input::-moz-range-thumb {
    width: 6px;
    height: 6px;
    border: 0;
    border-radius: 50%;
    background: currentColor;
  }
</style>
