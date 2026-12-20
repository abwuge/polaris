<script lang="ts">
  import { untrack } from "svelte";
  import {
    ChevronLeft,
    ChevronRight,
    Crosshair,
    Download,
    X,
    ZoomIn,
    ZoomOut,
  } from "@lucide/svelte";
  import type { ArtifactRef } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import {
    downloadArtifactBytes,
    formatArtifactSize,
    getCachedArtifactBytes,
    readArtifactBytes,
  } from "../lib/artifacts";
  import { t, tDynamic } from "../lib/i18n";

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
  let actualSize = $state(false);
  let loading = $state(false);
  let error = $state("");
  let imageUrl = $state("");
  let currentBytes = $state<Uint8Array | null>(null);

  const activeIndex = $derived(
    activeId ? items.findIndex((item) => item.artifact.id === activeId) : -1,
  );
  const active = $derived(activeIndex >= 0 ? items[activeIndex] : null);

  function closeLightbox() {
    actualSize = false;
    if (dialog?.open) dialog.close();
    onClose();
  }

  function step(delta: number) {
    if (activeIndex < 0 || items.length <= 1) return;
    const nextIndex = (activeIndex + delta + items.length) % items.length;
    actualSize = false;
    onSelect(items[nextIndex].artifact.id);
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
        error = "";
        loading = false;
      });
      return;
    }

    queueMicrotask(() => {
      if (dialog && !dialog.open) dialog.showModal();
    });

    const controller = new AbortController();
    let createdUrl = "";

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
      actualSize = false;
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
    <div class="lightbox-stage" class:actual={actualSize}>
      {#if loading}
        <p class="lightbox-status" role="status">{t("artifact.loading")}</p>
      {:else if error}
        <p class="lightbox-status error" role="alert">
          {t("artifact.loadFailed", { error: tDynamic(error) })}
        </p>
      {:else if imageUrl}
        <button
          type="button"
          class="stage-img-btn"
          aria-label={actualSize ? t("images.zoomOut") : t("images.zoomIn")}
          onclick={() => (actualSize = !actualSize)}
        >
          <img src={imageUrl} alt={active.artifact.name} />
        </button>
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
    gap: 10px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .lightbox-title {
    display: flex;
    align-items: baseline;
    gap: 8px;
    min-width: 0;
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

  .stage-img-btn {
    padding: 0;
    border: 0;
    background: transparent;
    cursor: zoom-in;
    display: flex;
    align-items: center;
    justify-content: center;
    margin: auto;
  }

  .lightbox-stage.actual .stage-img-btn {
    cursor: zoom-out;
  }

  .stage-img-btn img {
    display: block;
    max-width: min(88vw, 1200px);
    max-height: calc(90vh - 96px);
    width: auto;
    height: auto;
    object-fit: contain;
    border-radius: 4px;
  }

  .lightbox-stage.actual .stage-img-btn img {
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
