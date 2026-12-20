<script lang="ts">
  import { getContext, onMount, untrack } from "svelte";
  import {
    ChevronDown,
    ChevronRight,
    Download,
    Eye,
    File,
    Maximize2,
    X,
  } from "@lucide/svelte";
  import type { ArtifactRef } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import {
    downloadArtifactBytes,
    formatArtifactSize,
    getCachedArtifactBytes,
    inlineArtifact,
    readArtifactBytes,
  } from "../lib/artifacts";
  import {
    artifactWorkbenchContext,
    type TaskArtifactWorkbenchController,
  } from "../lib/artifact-workbench";
  import { activeTheme } from "../lib/active-theme.svelte";
  import { t, tDynamic } from "../lib/i18n";
  import {
    findPreviewPlugin,
    previewDefaultMode,
    type ArtifactPreviewPlugin,
  } from "../lib/preview-plugins.svelte";
  import ArtifactImageLightbox from "./ArtifactImageLightbox.svelte";

  let { session, taskId, artifact }: { session: Session; taskId: string; artifact: ArtifactRef } = $props();

  const workbench = getContext<TaskArtifactWorkbenchController | undefined>(
    artifactWorkbenchContext,
  );

  const visual = $derived(inlineArtifact(artifact));
  const previewMatch = $derived(visual ? null : findPreviewPlugin(artifact, session.plugins));
  const defaultMode = $derived(
    previewMatch ? previewDefaultMode(previewMatch.info.config) : "panel",
  );
  const wantsInline = $derived(
    Boolean(previewMatch && previewMatch.plugin.shouldInline?.(artifact, previewMatch.info.config)),
  );
  const entry = $derived(workbench?.entryFor(artifact.id));
  const activeInPanel = $derived(workbench?.activeArtifactId() === artifact.id);

  let cachedBytes = $state<Uint8Array | null>(null);
  let url = $state("");
  let loading = $state(false);
  let error = $state("");
  let inlineOpen = $state(false);
  let inlineInitialized = $state(false);
  let previewOpen = $state(false);
  let standaloneLightboxOpen = $state(false);

  const controller = new AbortController();
  let figure: HTMLElement;
  let previewDialog = $state<HTMLDialogElement>();
  let modalHost = $state<HTMLElement>();
  let inlineHost = $state<HTMLElement>();

  let mountedModalPlugin: ArtifactPreviewPlugin | null = null;
  let mountedModalHost: HTMLElement | null = null;
  let mountedInlinePlugin: ArtifactPreviewPlugin | null = null;
  let mountedInlineHost: HTMLElement | null = null;

  function ensureObjectUrl(bytes: Uint8Array): void {
    if (visual && !url) {
      url = URL.createObjectURL(new Blob([bytes.buffer as ArrayBuffer], { type: artifact.mime }));
    }
  }

  async function loadBytes(): Promise<Uint8Array | null> {
    if (cachedBytes) {
      ensureObjectUrl(cachedBytes);
      return cachedBytes;
    }
    const shared = getCachedArtifactBytes(taskId, artifact);
    if (shared) {
      cachedBytes = shared;
      ensureObjectUrl(shared);
      return shared;
    }
    if (loading) return null;
    loading = true;
    error = "";
    try {
      const bytes = await readArtifactBytes(session, taskId, artifact, controller.signal);
      if (controller.signal.aborted) return null;
      cachedBytes = bytes;
      ensureObjectUrl(bytes);
      return bytes;
    } catch (cause) {
      if (!controller.signal.aborted) error = cause instanceof Error ? cause.message : String(cause);
      return null;
    } finally {
      loading = false;
    }
  }

  async function download() {
    const bytes = cachedBytes ?? (await loadBytes());
    if (!bytes || controller.signal.aborted) return;
    downloadArtifactBytes(bytes, artifact.name, visual && url ? url : undefined);
  }

  async function openModalPreview() {
    if (!previewMatch) return;
    const bytes = cachedBytes ?? (await loadBytes());
    if (!bytes || controller.signal.aborted) return;
    previewOpen = true;
    queueMicrotask(() => {
      if (previewDialog && !previewDialog.open) previewDialog.showModal();
    });
  }

  async function openPreview() {
    if (!previewMatch) return;
    if (defaultMode !== "modal" && workbench?.canSplitPanel()) {
      workbench.openArtifact(artifact);
      return;
    }
    await openModalPreview();
  }

  function closePreview() {
    previewOpen = false;
    if (previewDialog?.open) previewDialog.close();
  }

  function openImageViewer() {
    if (workbench) {
      workbench.openImageLightbox(artifact.id);
      return;
    }
    standaloneLightboxOpen = true;
  }

  async function toggleInline() {
    if (!previewMatch) return;
    inlineInitialized = true;
    inlineOpen = !inlineOpen;
    if (inlineOpen && !cachedBytes) {
      await loadBytes();
    }
  }

  $effect(() => {
    if (!inlineInitialized && wantsInline) {
      inlineInitialized = true;
      inlineOpen = true;
      void loadBytes();
    }
  });

  $effect(() => {
    if (!previewOpen || !modalHost || !cachedBytes || !previewMatch) return;
    const { plugin, info } = previewMatch;
    const host = modalHost;
    const bytes = cachedBytes;
    const initialTheme = untrack(() => activeTheme.current);
    host.replaceChildren();
    let cleanup: (() => void) | void;
    try {
      cleanup = plugin.mount(host, {
        artifact,
        bytes,
        config: info.config,
        theme: initialTheme,
        mode: "modal",
        onDownload: () => void download(),
      });
      mountedModalPlugin = plugin;
      mountedModalHost = host;
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
    return () => {
      if (mountedModalHost === host) {
        mountedModalPlugin = null;
        mountedModalHost = null;
      }
      try {
        cleanup?.();
      } catch {}
      host.replaceChildren();
    };
  });

  $effect(() => {
    if (!inlineOpen || !inlineHost || !cachedBytes || !previewMatch) return;
    const { plugin, info } = previewMatch;
    const host = inlineHost;
    const bytes = cachedBytes;
    const initialTheme = untrack(() => activeTheme.current);
    host.replaceChildren();
    let cleanup: (() => void) | void;
    try {
      cleanup = plugin.mount(host, {
        artifact,
        bytes,
        config: info.config,
        theme: initialTheme,
        mode: "inline",
        onDownload: () => void download(),
        onExpand: () => void openPreview(),
      });
      mountedInlinePlugin = plugin;
      mountedInlineHost = host;
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
    return () => {
      if (mountedInlineHost === host) {
        mountedInlinePlugin = null;
        mountedInlineHost = null;
      }
      try {
        cleanup?.();
      } catch {}
      host.replaceChildren();
    };
  });

  // Live theme sync for any mounted modal or inline preview without tearing down iframe state
  $effect(() => {
    const nextTheme = activeTheme.current;
    if (mountedModalPlugin && mountedModalHost && typeof mountedModalPlugin.setTheme === "function") {
      mountedModalPlugin.setTheme(mountedModalHost, nextTheme);
    }
    if (mountedInlinePlugin && mountedInlineHost && typeof mountedInlinePlugin.setTheme === "function") {
      mountedInlinePlugin.setTheme(mountedInlineHost, nextTheme);
    }
  });

  onMount(() => {
    const shared = getCachedArtifactBytes(taskId, artifact);
    if (shared) {
      cachedBytes = shared;
      ensureObjectUrl(shared);
    }
    const observer =
      visual && !shared
        ? new IntersectionObserver(([entry], observer) => {
            if (!entry.isIntersecting) return;
            observer.disconnect();
            void loadBytes();
          })
        : null;
    observer?.observe(figure);
    return () => {
      observer?.disconnect();
      controller.abort();
      if (url) URL.revokeObjectURL(url);
    };
  });
</script>

<figure class="artifact" class:active-in-panel={activeInPanel} bind:this={figure}>
  {#if visual && url}
    <button
      type="button"
      class="image hover-host"
      aria-label={t("artifact.viewOriginal", { name: artifact.name })}
      title={t("artifact.viewOriginalTitle")}
      onclick={openImageViewer}
    >
      <img src={url} alt={artifact.name} />
      <span class="expand hover-actions" aria-hidden="true"><Maximize2 size={14} /></span>
    </button>
  {/if}

  {#if !visual && previewMatch && inlineOpen && cachedBytes}
    <div class="inline-preview" bind:this={inlineHost}></div>
  {/if}

  {#if loading}<p class="detail" role="status">{t("artifact.loading")}</p>{/if}
  {#if error}
    <p class="detail" role="alert">{t("artifact.loadFailed", { error: tDynamic(error) })}</p>
    <button type="button" class="sm" onclick={() => (visual ? loadBytes() : download())}>{t("common.retry")}</button>
  {/if}

  <figcaption>
    {#if previewMatch && wantsInline}
      <button
        type="button"
        class="sm ghost icon-toggle"
        aria-label={inlineOpen
          ? t("artifact.collapsePreviewName", { name: artifact.name })
          : t("artifact.expandPreviewName", { name: artifact.name })}
        title={inlineOpen ? t("artifact.collapsePreview") : t("artifact.expandPreview")}
        onclick={toggleInline}
      >
        {#if inlineOpen}<ChevronDown size={15} />{:else}<ChevronRight size={15} />{/if}
      </button>
    {:else}
      <File size={16} />
    {/if}
    <span class="file-name">{artifact.name}</span>
    {#if entry && entry.totalVersions > 1}
      <span class="version-badge tabular">
        {t("artifact.versionBadge", { version: entry.version })}
      </span>
    {/if}
    <small>{formatArtifactSize(artifact.size_bytes)}</small>
    {#if previewMatch}
      <button
        type="button"
        class="sm ghost"
        class:preview-active={activeInPanel}
        aria-label={t("artifact.previewName", { name: artifact.name })}
        title={defaultMode !== "modal" && workbench?.canSplitPanel()
          ? t("artifact.openInPanel")
          : t("artifact.preview")}
        disabled={loading}
        onclick={openPreview}
      >
        <Eye size={15} />
      </button>
    {/if}
    <button
      type="button"
      class="sm ghost"
      aria-label={t("artifact.download", { name: artifact.name })}
      title={t("artifact.downloadTitle")}
      disabled={loading}
      onclick={download}
    >
      <Download size={15} />
    </button>
  </figcaption>
</figure>

{#if visual && !workbench && standaloneLightboxOpen}
  <ArtifactImageLightbox
    {session}
    items={[{ artifact, taskId }]}
    activeId={artifact.id}
    onClose={() => (standaloneLightboxOpen = false)}
    onSelect={() => {}}
  />
{/if}

{#if previewMatch}
  <dialog
    bind:this={previewDialog}
    aria-label={artifact.name}
    class="preview-modal"
    onclose={() => {
      previewOpen = false;
    }}
  >
    <div class="preview-header">
      <div class="preview-title">
        <strong>{artifact.name}</strong>
        {#if entry && entry.totalVersions > 1}
          <span class="version-badge tabular">
            {t("artifact.versionBadge", { version: entry.version })}
          </span>
        {/if}
        <small>{formatArtifactSize(artifact.size_bytes)}</small>
      </div>
      <div class="preview-actions">
        <button
          type="button"
          class="sm ghost"
          aria-label={t("artifact.download", { name: artifact.name })}
          title={t("artifact.downloadTitle")}
          onclick={download}
        >
          <Download size={16} />
        </button>
        <button
          type="button"
          class="sm ghost"
          aria-label={t("artifact.closePreview")}
          title={t("artifact.closePreviewTitle")}
          onclick={closePreview}
        >
          <X size={18} />
        </button>
      </div>
    </div>
    <div class="preview-body" bind:this={modalHost}></div>
  </dialog>
{/if}

<style>
  .artifact { margin: 10px 0 0; border: 1px solid var(--border); border-radius: 8px; overflow: hidden; transition: border-color 0.14s ease; }
  .artifact.active-in-panel { border-color: var(--accent, var(--link-color)); }
  .image { display: block; position: relative; padding: 0; border: 0; background: transparent; width: 100%; cursor: zoom-in; text-align: left; }
  .image img { display: block; width: auto; height: auto; max-width: 100%; max-height: 72vh; margin: auto; }
  .expand { position: absolute; right: 8px; bottom: 8px; width: 28px; height: 28px; padding: 0; display: grid; place-items: center; background: var(--bg-glass); color: var(--text-primary); border: 1px solid var(--border); border-radius: 6px; backdrop-filter: blur(8px); }
  .image:focus-visible .expand { opacity: 1; }
  @media (hover: none) { .expand { opacity: 1; } }
  .inline-preview { width: 100%; height: 420px; border-bottom: 1px solid var(--border); background: var(--bg-surface); overflow: hidden; }
  figcaption { display: flex; align-items: center; gap: 7px; padding: 7px 9px; min-width: 0; }
  .icon-toggle { padding: 2px; }
  .file-name { overflow-wrap: anywhere; flex: 1; }
  .version-badge { font-size: 10.5px; font-weight: 600; padding: 1px 6px; border-radius: 999px; background: var(--bg-surface-2); border: 1px solid var(--border); color: var(--text-secondary); flex-shrink: 0; }
  .preview-active { background: var(--bg-surface-2); color: var(--accent, var(--text-primary)); }
  small { white-space: nowrap; opacity: .7; }
  .detail { margin: 5px 9px; font-size: 12px; }
  .preview-modal { width: min(95vw, 1520px); height: min(92vh, 980px); max-width: 96vw; max-height: 94vh; padding: 0; color: var(--text-primary); background: var(--bg-surface); border: 1px solid var(--border); border-radius: 10px; overflow: hidden; }
  .preview-modal[open] { display: flex; flex-direction: column; }
  .preview-modal::backdrop { background: rgba(0, 0, 0, 0.65); }
  .preview-header { display: flex; justify-content: space-between; align-items: center; gap: 12px; padding: 8px 12px; border-bottom: 1px solid var(--border); flex-shrink: 0; }
  .preview-title { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .preview-title strong { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 13px; }
  .preview-actions { display: inline-flex; align-items: center; gap: 4px; flex-shrink: 0; }
  .preview-body { flex: 1; min-height: 0; width: 100%; overflow: hidden; display: flex; flex-direction: column; }
</style>
