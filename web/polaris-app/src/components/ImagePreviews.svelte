<script lang="ts">
  import { ChevronLeft, ChevronRight, Maximize2, X, ZoomIn, ZoomOut } from "@lucide/svelte";
  import { inlineImage } from "../lib/clipboard-images.svelte";
  import { t } from "../lib/i18n";
  import type { ImageAttachment } from "../lib/protocol/generated";

  let { images, remove, disabled = false }: {
    images: ImageAttachment[];
    remove?: (index: number) => void;
    disabled?: boolean;
  } = $props();

  const items = $derived(
    images.flatMap((image, index) => {
      const src = inlineImage(image);
      return src ? [{ index, src }] : [];
    }),
  );

  let activePos = $state<number | null>(null);
  let actualSize = $state(false);
  let dialog = $state<HTMLDialogElement>();

  const active = $derived(activePos !== null ? items[activePos] ?? null : null);

  function openViewer(pos: number) {
    activePos = pos;
    actualSize = false;
    queueMicrotask(() => {
      if (dialog && !dialog.open) dialog.showModal();
    });
  }

  function closeViewer() {
    actualSize = false;
    activePos = null;
    if (dialog?.open) dialog.close();
  }

  function step(delta: number) {
    if (activePos === null || items.length <= 1) return;
    activePos = (activePos + delta + items.length) % items.length;
    actualSize = false;
  }

  function handleDialogKeydown(event: KeyboardEvent) {
    if (items.length <= 1) return;
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      step(-1);
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      step(1);
    }
  }

  $effect(() => {
    if (activePos !== null && activePos >= items.length) {
      if (items.length === 0) {
        closeViewer();
      } else {
        activePos = items.length - 1;
      }
    }
  });
</script>

{#if items.length}
  <div class="images" aria-label={remove ? t("images.pendingLabel") : t("images.attachedLabel")}>
    {#each items as item, pos (item.index)}
      <div class="preview" class:compact={Boolean(remove)}>
        <button
          type="button"
          class="thumb hover-host"
          aria-label={t("images.view", { index: item.index + 1 })}
          title={t("images.viewTitle")}
          onclick={() => openViewer(pos)}
        >
          <img src={item.src} alt={t("images.alt", { index: item.index + 1 })} />
          <span class="expand hover-actions" aria-hidden="true"><Maximize2 size={13} /></span>
        </button>
        {#if remove}
          <button
            type="button"
            class="remove sm ghost"
            aria-label={t("images.remove", { index: item.index + 1 })}
            {disabled}
            onclick={() => remove?.(item.index)}
          >
            <X size={14} />
          </button>
        {/if}
      </div>
    {/each}
  </div>
{/if}

{#if active}
  <dialog
    bind:this={dialog}
    aria-label={t("images.alt", { index: active.index + 1 })}
    class="lightbox"
    onclose={() => {
      activePos = null;
      actualSize = false;
    }}
    onkeydown={handleDialogKeydown}
    onclick={(event) => {
      if (event.target === dialog) closeViewer();
    }}
  >
    <div class="lightbox-header">
      <div class="lightbox-title">
        <strong>{t("images.alt", { index: active.index + 1 })}</strong>
        {#if items.length > 1 && activePos !== null}
          <small class="tabular">{activePos + 1} / {items.length}</small>
        {/if}
      </div>
      <div class="lightbox-actions">
        {#if items.length > 1}
          <button
            type="button"
            class="sm ghost"
            aria-label={t("images.prev")}
            title={t("images.prev")}
            onclick={() => step(-1)}
          >
            <ChevronLeft size={16} />
          </button>
          <button
            type="button"
            class="sm ghost"
            aria-label={t("images.next")}
            title={t("images.next")}
            onclick={() => step(1)}
          >
            <ChevronRight size={16} />
          </button>
        {/if}
        <button
          type="button"
          class="sm ghost"
          aria-label={actualSize ? t("images.zoomOut") : t("images.zoomIn")}
          title={actualSize ? t("images.zoomOut") : t("images.zoomIn")}
          onclick={() => (actualSize = !actualSize)}
        >
          {#if actualSize}
            <ZoomOut size={16} />
          {:else}
            <ZoomIn size={16} />
          {/if}
        </button>
        <button
          type="button"
          class="sm ghost"
          aria-label={t("images.closeViewer")}
          title={t("images.closeViewerTitle")}
          onclick={closeViewer}
        >
          <X size={18} />
        </button>
      </div>
    </div>
    <div class="lightbox-stage" class:actual={actualSize}>
      <button
        type="button"
        class="stage-image"
        class:actual={actualSize}
        aria-label={actualSize ? t("images.zoomOut") : t("images.zoomIn")}
        onclick={() => (actualSize = !actualSize)}
      >
        <img src={active.src} alt={t("images.alt", { index: active.index + 1 })} />
      </button>
    </div>
  </dialog>
{/if}

<style>
  .images {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: 8px;
    margin: 6px 0;
  }
  .preview {
    position: relative;
    max-width: min(100%, 224px);
  }
  .preview.compact {
    max-width: min(100%, 112px);
  }
  .thumb {
    display: block;
    position: relative;
    max-width: 100%;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: 6px;
    background: transparent;
    overflow: hidden;
    cursor: zoom-in;
    transition: border-color 120ms ease;
  }
  .thumb:hover:not(:disabled),
  .thumb:focus-visible {
    background: transparent;
    border-color: var(--accent, var(--border));
  }
  .thumb img {
    display: block;
    width: auto;
    height: auto;
    max-width: 100%;
    max-height: 156px;
  }
  .preview.compact .thumb img {
    min-width: 56px;
    min-height: 56px;
    max-width: 100%;
    max-height: 88px;
    object-fit: cover;
  }
  .expand {
    position: absolute;
    right: 5px;
    bottom: 5px;
    width: 24px;
    height: 24px;
    padding: 0;
    display: grid;
    place-items: center;
    background: var(--bg-glass);
    color: var(--text-primary);
    border: 1px solid var(--border);
    border-radius: 5px;
    backdrop-filter: blur(8px);
    pointer-events: none;
  }
  .thumb:focus-visible .expand { opacity: 1; }
  @media (hover: none) { .expand { opacity: 1; } }
  .remove {
    position: absolute;
    top: 3px;
    right: 3px;
    width: 20px;
    height: 20px;
    padding: 0;
    z-index: 1;
    background: var(--bg-glass);
    backdrop-filter: blur(8px);
  }

  .lightbox {
    max-width: 96vw;
    max-height: 94vh;
    padding: 0;
    color: var(--text-primary);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: 10px;
    overflow: hidden;
  }
  .lightbox[open] {
    display: flex;
    flex-direction: column;
  }
  .lightbox::backdrop {
    background: rgba(0, 0, 0, 0.72);
  }
  .lightbox-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }
  .lightbox-title {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .lightbox-title strong {
    font-size: 13px;
  }
  .lightbox-title small {
    color: var(--text-secondary);
    font-size: 12px;
  }
  .lightbox-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }
  .lightbox-stage {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: grid;
    place-items: center;
    padding: 12px;
    background: var(--bg-surface-2, var(--bg-surface));
  }
  .lightbox-stage.actual {
    place-items: start;
  }
  .stage-image {
    display: block;
    padding: 0;
    border: 0;
    background: transparent;
    cursor: zoom-in;
    margin: auto;
  }
  .stage-image.actual {
    cursor: zoom-out;
  }
  .stage-image img {
    display: block;
    max-width: min(92vw, 1560px);
    max-height: calc(90vh - 76px);
    width: auto;
    height: auto;
    object-fit: contain;
    border-radius: 4px;
  }
  .stage-image.actual img {
    max-width: none;
    max-height: none;
  }
</style>
