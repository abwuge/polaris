<script lang="ts">
  import { untrack } from "svelte";
  import {
    Check,
    ChevronLeft,
    ChevronRight,
    Copy,
    Crosshair,
    Download,
    Maximize2,
    Minimize2,
    X,
    ZoomIn,
    ZoomOut,
  } from "@lucide/svelte";
  import type { ArtifactRef } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import {
    copyImageBytesToClipboard,
    downloadArtifactBytes,
    formatArtifactSize,
    getCachedArtifactBytes,
    readArtifactBytes,
  } from "../lib/artifacts";
  import { t, tDynamic } from "../lib/i18n";

  const ZOOM_STEPS = [0.5, 0.75, 1, 1.5, 2, 3] as const;

  export interface LightboxImageItem {
    artifact: ArtifactRef;
    taskId: string;
    messageId?: string | null;
    version?: number;
    totalVersions?: number;
  }

  let {
    session,
    items,
    activeId,
    onClose,
    onSelect,
    onLocate,
  }: {
    session: Session;
    items: LightboxImageItem[];
    activeId: string | null;
    onClose: () => void;
    onSelect: (artifactId: string) => void;
    onLocate?: (messageId: string | null) => void;
  } = $props();

  let dialog = $state<HTMLDialogElement>();
  let zoomMode = $state<"fit" | "scale">("fit");
  let zoomScale = $state<number>(1);
  let naturalWidth = $state(0);
  let naturalHeight = $state(0);
  let loading = $state(false);
  let error = $state("");
  let imageUrl = $state("");
  let currentBytes = $state<Uint8Array | null>(null);
  let copyFeedback = $state<"idle" | "copied" | "error">("idle");
  let copyTimer: number | undefined;

  const activeIndex = $derived(
    activeId ? items.findIndex((item) => item.artifact.id === activeId) : -1,
  );
  const active = $derived(activeIndex >= 0 ? items[activeIndex] : null);
  const isFit = $derived(zoomMode === "fit");
  const zoomSelectValue = $derived(isFit ? "fit" : String(zoomScale));
  const canZoomIn = $derived(isFit || zoomScale < ZOOM_STEPS[ZOOM_STEPS.length - 1]);
  const canZoomOut = $derived(isFit || zoomScale > ZOOM_STEPS[0]);

  function clearCopyTimer() {
    if (copyTimer !== undefined) {
      window.clearTimeout(copyTimer);
      copyTimer = undefined;
    }
  }

  function resetZoom() {
    zoomMode = "fit";
    zoomScale = 1;
  }

  function setZoom(scale: number) {
    zoomMode = "scale";
    zoomScale = scale;
  }

  function zoomIn() {
    if (isFit) {
      setZoom(1);
      return;
    }
    const next = ZOOM_STEPS.find((step) => step > zoomScale + 0.001);
    if (next !== undefined) setZoom(next);
  }

  function zoomOut() {
    if (isFit) {
      setZoom(0.75);
      return;
    }
    for (let i = ZOOM_STEPS.length - 1; i >= 0; i--) {
      if (ZOOM_STEPS[i] < zoomScale - 0.001) {
        setZoom(ZOOM_STEPS[i]);
        return;
      }
    }
  }

  function toggleFitActual() {
    if (isFit) setZoom(1);
    else resetZoom();
  }

  function handleZoomSelect(event: Event) {
    const val = (event.currentTarget as HTMLSelectElement).value;
    if (val === "fit") {
      resetZoom();
      return;
    }
    const parsed = Number(val);
    if (Number.isFinite(parsed) && parsed > 0) {
      setZoom(parsed);
    }
  }

  function handleStageWheel(event: WheelEvent) {
    if (!event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    if (event.deltaY < 0) zoomIn();
    else if (event.deltaY > 0) zoomOut();
  }

  function handleImageLoad(event: Event) {
    const img = event.currentTarget as HTMLImageElement;
    if (img.naturalWidth > 0 && img.naturalHeight > 0) {
      naturalWidth = img.naturalWidth;
      naturalHeight = img.naturalHeight;
    }
  }

  function closeLightbox() {
    resetZoom();
    clearCopyTimer();
    copyFeedback = "idle";
    if (dialog?.open) dialog.close();
    onClose();
  }

  function step(delta: number) {
    if (activeIndex < 0 || items.length <= 1) return;
    const nextIndex = (activeIndex + delta + items.length) % items.length;
    resetZoom();
    onSelect(items[nextIndex].artifact.id);
  }

  function handleDialogKeydown(event: KeyboardEvent) {
    const target = event.target as HTMLElement | null;
    const isSelect = target?.tagName === "SELECT";

    if (event.key === "ArrowLeft" && !isSelect && items.length > 1) {
      event.preventDefault();
      step(-1);
      return;
    }
    if (event.key === "ArrowRight" && !isSelect && items.length > 1) {
      event.preventDefault();
      step(1);
      return;
    }
    if (event.key === "+" || event.key === "=") {
      event.preventDefault();
      zoomIn();
      return;
    }
    if (event.key === "-" || event.key === "_") {
      event.preventDefault();
      zoomOut();
      return;
    }
    if (event.key === "0") {
      event.preventDefault();
      resetZoom();
    }
  }

  async function copyCurrentImage() {
    if (!active || loading) return;
    const bytes =
      currentBytes ??
      getCachedArtifactBytes(active.taskId, active.artifact) ??
      (await readArtifactBytes(session, active.taskId, active.artifact, new AbortController().signal).catch(
        () => null,
      ));
    clearCopyTimer();
    if (!bytes) {
      copyFeedback = "error";
      copyTimer = window.setTimeout(() => {
        copyFeedback = "idle";
      }, 2400);
      return;
    }
    const ok = await copyImageBytesToClipboard(bytes, active.artifact.mime);
    copyFeedback = ok ? "copied" : "error";
    copyTimer = window.setTimeout(() => {
      copyFeedback = "idle";
    }, ok ? 1600 : 2400);
  }

  async function downloadCurrent() {
    if (!active) return;
    const bytes =
      currentBytes ??
      getCachedArtifactBytes(active.taskId, active.artifact) ??
      (await readArtifactBytes(session, active.taskId, active.artifact, new AbortController().signal).catch(
        () => null,
      ));
    if (!bytes) return;
    downloadArtifactBytes(bytes, active.artifact.name, imageUrl || undefined);
  }

  $effect(() => {
    const item = active;
    if (!item) {
      untrack(() => {
        if (dialog?.open) dialog.close();
        if (imageUrl) {
          URL.revokeObjectURL(imageUrl);
          imageUrl = "";
        }
        currentBytes = null;
        naturalWidth = 0;
        naturalHeight = 0;
        error = "";
        loading = false;
        resetZoom();
        clearCopyTimer();
        copyFeedback = "idle";
      });
      return;
    }

    queueMicrotask(() => {
      if (dialog && !dialog.open) dialog.showModal();
    });

    const controller = new AbortController();
    let createdUrl = "";

    untrack(() => {
      naturalWidth = 0;
      naturalHeight = 0;
      resetZoom();
      clearCopyTimer();
      copyFeedback = "idle";
    });

    const applyBytes = (bytes: Uint8Array) => {
      createdUrl = URL.createObjectURL(
        new Blob([bytes.buffer as ArrayBuffer], { type: item.artifact.mime }),
      );
      untrack(() => {
        if (imageUrl) URL.revokeObjectURL(imageUrl);
        imageUrl = createdUrl;
        currentBytes = bytes;
        error = "";
        loading = false;
      });
    };

    const cached = getCachedArtifactBytes(item.taskId, item.artifact);
    if (cached) {
      applyBytes(cached);
    } else {
      untrack(() => {
        loading = true;
        error = "";
        currentBytes = null;
        if (imageUrl) {
          URL.revokeObjectURL(imageUrl);
          imageUrl = "";
        }
      });
      void readArtifactBytes(session, item.taskId, item.artifact, controller.signal)
        .then((bytes) => {
          if (controller.signal.aborted) return;
          applyBytes(bytes);
        })
        .catch((cause) => {
          if (controller.signal.aborted) return;
          untrack(() => {
            loading = false;
            error = cause instanceof Error ? cause.message : String(cause);
          });
        });
    }

    return () => {
      controller.abort();
      clearCopyTimer();
      if (createdUrl) {
        URL.revokeObjectURL(createdUrl);
        untrack(() => {
          if (imageUrl === createdUrl) imageUrl = "";
        });
      }
    };
  });
</script>

{#if active}
  <dialog
    bind:this={dialog}
    aria-label={active.artifact.name}
    class="lightbox"
    onclose={() => {
      resetZoom();
      clearCopyTimer();
      copyFeedback = "idle";
      onClose();
    }}
    onkeydown={handleDialogKeydown}
    onclick={(event) => {
      if (event.target === dialog) closeLightbox();
    }}
  >
    <div class="lightbox-header">
      <div class="lightbox-title">
        <strong>{active.artifact.name}</strong>
        {#if active.totalVersions && active.totalVersions > 1 && active.version}
          <span class="version-pill tabular">
            {t("artifact.versionBadge", { version: active.version })}
          </span>
        {/if}
        <small class="tabular">{formatArtifactSize(active.artifact.size_bytes)}</small>
        {#if naturalWidth > 0 && naturalHeight > 0}
          <small class="tabular" data-lightbox-dimensions>{naturalWidth} × {naturalHeight}</small>
        {/if}
        {#if items.length > 1}
          <small class="tabular" data-lightbox-counter>{activeIndex + 1} / {items.length}</small>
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

        <div class="lightbox-zoom-group" role="group" aria-label={t("images.zoomLevel")}>
          <button
            type="button"
            class="sm ghost zoom-step-btn"
            aria-label={t("images.zoomStepOut")}
            title={`${t("images.zoomStepOut")} (-)`}
            disabled={!canZoomOut}
            onclick={zoomOut}
          >
            <ZoomOut size={15} />
          </button>
          <select
            class="zoom-select tabular"
            aria-label={t("images.zoomLevel")}
            data-lightbox-zoom
            value={zoomSelectValue}
            onchange={handleZoomSelect}
          >
            <option value="fit">{t("images.zoomFitLabel")}</option>
            {#each ZOOM_STEPS as preset (preset)}
              <option value={String(preset)}>{Math.round(preset * 100)}%</option>
            {/each}
          </select>
          <button
            type="button"
            class="sm ghost zoom-step-btn"
            aria-label={t("images.zoomStepIn")}
            title={`${t("images.zoomStepIn")} (+)`}
            disabled={!canZoomIn}
            onclick={zoomIn}
          >
            <ZoomIn size={15} />
          </button>
          <button
            type="button"
            class="sm ghost zoom-fit-btn"
            aria-label={isFit ? t("images.zoomIn") : t("images.zoomOut")}
            title={isFit ? `${t("images.zoomIn")} (100%)` : `${t("images.zoomReset")} (0)`}
            data-lightbox-fit
            onclick={toggleFitActual}
          >
            {#if isFit}
              <Maximize2 size={14} />
            {:else}
              <Minimize2 size={14} />
            {/if}
          </button>
        </div>

        <button
          type="button"
          class="sm ghost"
          class:copied={copyFeedback === "copied"}
          aria-label={copyFeedback === "copied" ? t("images.copied") : t("images.copy")}
          title={copyFeedback === "copied"
            ? t("images.copied")
            : copyFeedback === "error"
              ? t("images.copyFailed")
              : t("images.copy")}
          data-lightbox-copy
          disabled={loading || !currentBytes}
          onclick={() => void copyCurrentImage()}
        >
          {#if copyFeedback === "copied"}
            <Check size={15} />
          {:else}
            <Copy size={15} />
          {/if}
        </button>

        {#if onLocate && active.messageId !== undefined}
          <button
            type="button"
            class="sm ghost"
            aria-label={t("artifact.locateMessage")}
            title={t("artifact.locateMessage")}
            onclick={() => {
              const target = active.messageId ?? null;
              closeLightbox();
              onLocate(target);
            }}
          >
            <Crosshair size={15} />
          </button>
        {/if}
        <button
          type="button"
          class="sm ghost"
          aria-label={t("artifact.download", { name: active.artifact.name })}
          title={t("artifact.downloadTitle")}
          disabled={loading}
          onclick={() => void downloadCurrent()}
        >
          <Download size={16} />
        </button>
        <button
          type="button"
          class="sm ghost"
          aria-label={t("artifact.closeOriginal")}
          title={t("images.closeViewerTitle")}
          onclick={closeLightbox}
        >
          <X size={18} />
        </button>
      </div>
    </div>

    {#if copyFeedback === "error"}
      <div class="lightbox-notice" aria-live="polite" data-lightbox-copy-notice>
        {t("images.copyFailed")}
      </div>
    {/if}

    <div
      class="lightbox-stage"
      class:actual={!isFit}
      onwheel={handleStageWheel}
    >
      {#if loading}
        <p class="lightbox-status" aria-live="polite">{t("artifact.loading")}</p>
      {:else if error}
        <p class="lightbox-status error" role="alert">
          {t("artifact.loadFailed", { error: tDynamic(error) })}
        </p>
      {:else if imageUrl}
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="stage-img-wrap"
          class:zoomed={!isFit}
          ondblclick={toggleFitActual}
        >
          <img
            src={imageUrl}
            alt={active.artifact.name}
            onload={handleImageLoad}
            style:width={!isFit && naturalWidth > 0 ? `${Math.round(naturalWidth * zoomScale)}px` : undefined}
            style:height={!isFit && naturalHeight > 0 ? `${Math.round(naturalHeight * zoomScale)}px` : undefined}
          />
        </div>
      {/if}
    </div>
  </dialog>
{/if}

<style>
  .lightbox {
    margin: auto;
    width: min(94vw, 1280px);
    height: min(90vh, 920px);
    max-width: 94vw;
    max-height: 90vh;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: 10px;
    background: var(--bg-surface);
    color: var(--text-primary);
    overflow: hidden;
  }

  .lightbox[open] {
    display: flex;
    flex-direction: column;
  }

  .lightbox::backdrop {
    background: var(--overlay-backdrop-strong);
  }

  .lightbox-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px 10px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    background: var(--bg-surface-2);
    flex-wrap: wrap;
    flex-shrink: 0;
  }

  .lightbox-title {
    display: flex;
    align-items: baseline;
    gap: 8px;
    min-width: 0;
    flex: 1 1 200px;
  }

  .lightbox-title strong {
    font-size: 13px;
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .lightbox-title small {
    color: var(--text-muted);
    font-size: 11.5px;
    flex-shrink: 0;
  }

  .version-pill {
    font-size: 10.5px;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--bg-elevated);
    border: 1px solid var(--border);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .lightbox-actions {
    display: flex;
    align-items: center;
    gap: 4px;
    flex-wrap: wrap;
    flex-shrink: 0;
  }

  .lightbox-zoom-group {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 0 4px;
    border-left: 1px solid var(--border-subtle);
    border-right: 1px solid var(--border-subtle);
  }

  .zoom-step-btn,
  .zoom-fit-btn {
    padding: 3px 5px;
  }

  .zoom-select {
    height: 26px;
    padding: 0 20px 0 7px;
    font-size: 11.5px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--bg-surface);
    color: var(--text-primary);
    cursor: pointer;
  }

  .lightbox-notice {
    padding: 6px 12px;
    font-size: 12px;
    color: var(--text-secondary);
    background: var(--bg-surface-2);
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .lightbox-stage {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 16px;
    background: var(--bg-canvas);
  }

  .lightbox-stage.actual {
    align-items: flex-start;
    justify-content: flex-start;
  }

  .stage-img-wrap {
    display: flex;
    align-items: center;
    justify-content: center;
    margin: auto;
    cursor: zoom-in;
  }

  .stage-img-wrap.zoomed {
    cursor: zoom-out;
  }

  .stage-img-wrap img {
    display: block;
    max-width: min(88vw, 1200px);
    max-height: calc(90vh - 96px);
    width: auto;
    height: auto;
    object-fit: contain;
    border-radius: 4px;
    user-select: none;
  }

  .lightbox-stage.actual .stage-img-wrap img {
    max-width: none;
    max-height: none;
  }

  .lightbox-status {
    margin: auto;
    font-size: 13px;
    color: var(--text-muted);
  }

  .lightbox-status.error {
    color: var(--status-danger);
  }
</style>
