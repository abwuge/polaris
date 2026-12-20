<script lang="ts">
  import { untrack } from "svelte";
  import {
    ArrowLeft,
    ArrowUpRight,
    Crosshair,
    Download,
    File,
    FileCode2,
    FileImage,
    FileSpreadsheet,
    FileText,
    GitCompare,
    LayoutPanelTop,
    Maximize2,
    Search,
    X,
    ZoomIn,
    ZoomOut,
  } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import type {
    DockedCardItem,
    TaskArtifactEntry,
    TaskArtifactIndex,
  } from "../lib/artifact-workbench";
  import {
    artifactExtension,
    downloadArtifactBytes,
    formatArtifactSize,
    getCachedArtifactBytes,
    isDiffableArtifact,
    readArtifactBytes,
  } from "../lib/artifacts";
  import { activeTheme } from "../lib/active-theme.svelte";
  import { t, tDynamic } from "../lib/i18n";
  import {
    findPreviewPlugin,
    type ArtifactPreviewPlugin,
  } from "../lib/preview-plugins.svelte";
  import {
    parsePreviewBridgeMessage,
    type PreviewSelection,
  } from "../lib/preview-choice-bridge";
  import { prepareInlineCardDocument } from "../lib/rich-markdown";
  import ArtifactDiffView from "./ArtifactDiffView.svelte";

  let {
    session,
    index,
    selectedArtifactId,
    dockedCard,
    viewMode,
    diffMode,
    diffBaseId,
    onSelectArtifact,
    onOpenList,
    onToggleDiff,
    onSelectDiffBase,
    onExpandModal,
    onOpenLightbox,
    onLocateMessage,
    onSelectCard,
    onUndockCard,
  }: {
    session: Session;
    index: TaskArtifactIndex;
    selectedArtifactId: string | null;
    dockedCard: DockedCardItem | null;
    viewMode: "list" | "preview" | "card";
    diffMode: boolean;
    diffBaseId: string | null;
    onSelectArtifact: (artifactId: string) => void;
    onOpenList: () => void;
    onToggleDiff: (enabled: boolean) => void;
    onSelectDiffBase: (artifactId: string) => void;
    onExpandModal: (artifactId: string) => void;
    onOpenLightbox: (artifactId: string) => void;
    onLocateMessage: (messageId: string | null) => void;
    onSelectCard: () => void;
    onUndockCard: () => void;
  } = $props();

  let filterQuery = $state("");
  let filterKind = $state<"all" | "files" | "images">("all");

  // Active artifact state
  const activeEntry = $derived<TaskArtifactEntry | null>(
    selectedArtifactId ? (index.byId.get(selectedArtifactId) ?? null) : null,
  );
  const activeGroup = $derived(
    activeEntry ? (index.groupsByKey.get(activeEntry.groupKey) ?? null) : null,
  );
  const activeVersions = $derived(activeGroup?.versions ?? []);
  const canCompare = $derived(
    Boolean(activeEntry && activeVersions.length > 1 && isDiffableArtifact(activeEntry.artifact)),
  );
  const resolvedBaseEntry = $derived.by<TaskArtifactEntry | null>(() => {
    if (!activeEntry || activeVersions.length <= 1) return null;
    if (diffBaseId && diffBaseId !== activeEntry.artifact.id) {
      const explicit = activeVersions.find((v) => v.artifact.id === diffBaseId);
      if (explicit) return explicit;
    }
    const currentIdx = activeVersions.findIndex((v) => v.artifact.id === activeEntry.artifact.id);
    if (currentIdx > 0) return activeVersions[currentIdx - 1];
    return activeVersions[activeVersions.length - 1] ?? null;
  });

  const previewMatch = $derived(
    activeEntry && !activeEntry.isImage
      ? findPreviewPlugin(activeEntry.artifact, session.plugins)
      : null,
  );

  let activeBytes = $state<Uint8Array | null>(null);
  let activeLoading = $state(false);
  let activeError = $state("");
  let activeImageUrl = $state("");
  let imageActualSize = $state(false);

  let baseBytes = $state<Uint8Array | null>(null);
  let baseLoading = $state(false);
  let baseError = $state("");

  let previewHost = $state<HTMLElement>();
  let mountedPlugin: ArtifactPreviewPlugin | null = null;
  let mountedHost: HTMLElement | null = null;

  // Docked polaris-card state
  let cardFrame = $state<HTMLIFrameElement>();
  let cardModal = $state<HTMLDialogElement>();
  let cardModalFrame = $state<HTMLIFrameElement>();
  let cardModalOpen = $state(false);
  let cardSelection = $state<PreviewSelection | null>(null);

  const cardBridgeToken =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : Math.random().toString(36).slice(2);

  const dockedCardSrcdoc = $derived(
    dockedCard
      ? prepareInlineCardDocument(dockedCard.html, {
          token: cardBridgeToken,
          theme: activeTheme.current,
        })
      : "",
  );

  // Reset selection when docked card changes
  let prevCardId = "";
  $effect(() => {
    const id = dockedCard?.id ?? "";
    if (id !== prevCardId) {
      prevCardId = id;
      cardSelection = null;
      cardModalOpen = false;
    }
  });

  $effect(() => {
    if (!dockedCard || !dockedCardSrcdoc) return;
    const onMessage = (event: MessageEvent) => {
      const fromPanel = Boolean(
        cardFrame?.contentWindow && event.source === cardFrame.contentWindow,
      );
      const fromModal = Boolean(
        cardModalFrame?.contentWindow && event.source === cardModalFrame.contentWindow,
      );
      if (!fromPanel && !fromModal) return;

      const bridge = parsePreviewBridgeMessage(event.data, cardBridgeToken);
      if (!bridge) return;
      if (bridge.kind === "clear") {
        cardSelection = null;
        return;
      }
      if (bridge.selection.source === "iframe_initial") return;
      cardSelection = bridge.selection;
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  });

  function applyCardSelection() {
    if (!cardSelection || !dockedCard?.onSelectChoice) return;
    dockedCard.onSelectChoice(cardSelection.choice, cardSelection.detail);
    if (cardModalOpen) closeCardModal();
  }

  function openCardModal() {
    cardModalOpen = true;
    queueMicrotask(() => {
      if (cardModal && !cardModal.open) cardModal.showModal();
    });
  }

  function closeCardModal() {
    cardModalOpen = false;
    if (cardModal?.open) cardModal.close();
  }

  // Load bytes for the active artifact
  $effect(() => {
    const entry = viewMode === "preview" ? activeEntry : null;
    if (!entry) {
      untrack(() => {
        activeBytes = null;
        activeLoading = false;
        activeError = "";
        if (activeImageUrl) {
          URL.revokeObjectURL(activeImageUrl);
          activeImageUrl = "";
        }
      });
      return;
    }

    const controller = new AbortController();
    let createdUrl = "";

    const apply = (bytes: Uint8Array) => {
      if (entry.isImage) {
        createdUrl = URL.createObjectURL(
          new Blob([bytes.buffer as ArrayBuffer], { type: entry.artifact.mime }),
        );
      }
      untrack(() => {
        if (activeImageUrl) URL.revokeObjectURL(activeImageUrl);
        activeImageUrl = createdUrl;
        activeBytes = bytes;
        activeLoading = false;
        activeError = "";
        imageActualSize = false;
      });
    };

    const cached = getCachedArtifactBytes(entry.taskId, entry.artifact);
    if (cached) {
      apply(cached);
    } else {
      untrack(() => {
        activeLoading = true;
        activeError = "";
        activeBytes = null;
        if (activeImageUrl) {
          URL.revokeObjectURL(activeImageUrl);
          activeImageUrl = "";
        }
      });
      void readArtifactBytes(session, entry.taskId, entry.artifact, controller.signal)
        .then((bytes) => {
          if (controller.signal.aborted) return;
          apply(bytes);
        })
        .catch((cause) => {
          if (controller.signal.aborted) return;
          untrack(() => {
            activeLoading = false;
            activeError = cause instanceof Error ? cause.message : String(cause);
          });
        });
    }

    return () => {
      controller.abort();
      if (createdUrl) {
        URL.revokeObjectURL(createdUrl);
        untrack(() => {
          if (activeImageUrl === createdUrl) activeImageUrl = "";
        });
      }
    };
  });

  // Load bytes for the diff base artifact when diffMode is active
  $effect(() => {
    const base = viewMode === "preview" && diffMode && canCompare ? resolvedBaseEntry : null;
    if (!base) {
      untrack(() => {
        baseBytes = null;
        baseLoading = false;
        baseError = "";
      });
      return;
    }

    const cached = getCachedArtifactBytes(base.taskId, base.artifact);
    if (cached) {
      untrack(() => {
        baseBytes = cached;
        baseLoading = false;
        baseError = "";
      });
      return;
    }

    const controller = new AbortController();
    untrack(() => {
      baseLoading = true;
      baseError = "";
      baseBytes = null;
    });
    void readArtifactBytes(session, base.taskId, base.artifact, controller.signal)
      .then((bytes) => {
        if (controller.signal.aborted) return;
        untrack(() => {
          baseBytes = bytes;
          baseLoading = false;
          baseError = "";
        });
      })
      .catch((cause) => {
        if (controller.signal.aborted) return;
        untrack(() => {
          baseLoading = false;
          baseError = cause instanceof Error ? cause.message : String(cause);
        });
      });

    return () => controller.abort();
  });

  // Mount preview plugin in panel mode without tearing down on theme switches when plugin supports setTheme
  $effect(() => {
    if (viewMode !== "preview" || diffMode || !activeEntry || activeEntry.isImage) return;
    const host = previewHost;
    const bytes = activeBytes;
    const match = previewMatch;
    if (!host || !bytes || !match) return;

    const { plugin, info } = match;
    const initialTheme = untrack(() => activeTheme.current);
    host.replaceChildren();
    let cleanup: (() => void) | void;
    try {
      cleanup = plugin.mount(host, {
        artifact: activeEntry.artifact,
        bytes,
        config: info.config,
        theme: initialTheme,
        mode: "panel",
        onDownload: () => downloadArtifactBytes(bytes, activeEntry.artifact.name),
        onExpand: () => onExpandModal(activeEntry.artifact.id),
      });
      mountedPlugin = plugin;
      mountedHost = host;
    } catch (cause) {
      activeError = cause instanceof Error ? cause.message : String(cause);
    }

    return () => {
      if (mountedHost === host) {
        mountedPlugin = null;
        mountedHost = null;
      }
      try {
        cleanup?.();
      } catch {}
      host.replaceChildren();
    };
  });

  // Live theme sync without losing iframe state
  $effect(() => {
    const nextTheme = activeTheme.current;
    if (!mountedPlugin || !mountedHost) return;
    if (typeof mountedPlugin.setTheme === "function") {
      mountedPlugin.setTheme(mountedHost, nextTheme);
    }
  });

  async function downloadEntry(entry: TaskArtifactEntry) {
    const cached = getCachedArtifactBytes(entry.taskId, entry.artifact);
    if (cached) {
      downloadArtifactBytes(cached, entry.artifact.name);
      return;
    }
    try {
      const bytes = await readArtifactBytes(
        session,
        entry.taskId,
        entry.artifact,
        new AbortController().signal,
      );
      downloadArtifactBytes(bytes, entry.artifact.name);
    } catch {
      // Errors are surfaced when opening preview
    }
  }

  function fileIconKind(entry: TaskArtifactEntry): "image" | "sheet" | "code" | "doc" | "file" {
    if (entry.isImage) return "image";
    const ext = artifactExtension(entry.artifact.name);
    if (ext === "csv") return "sheet";
    if (["html", "htm", "js", "ts", "tsx", "jsx", "svelte", "rs", "py", "json", "yaml", "yml", "css", "sql", "sh"].includes(ext)) {
      return "code";
    }
    if (["md", "markdown", "txt", "pdf"].includes(ext)) return "doc";
    return "file";
  }

  const filteredGroups = $derived.by(() => {
    const q = filterQuery.trim().toLowerCase();
    return index.groups.filter((group) => {
      if (filterKind === "images" && !group.isImage) return false;
      if (filterKind === "files" && group.isImage) return false;
      if (q && !group.name.toLowerCase().includes(q)) return false;
      return true;
    });
  });

  const effectiveView = $derived<"list" | "preview" | "card">(
    viewMode === "card" && dockedCard
      ? "card"
      : viewMode === "preview" && activeEntry
        ? "preview"
        : "list",
  );
</script>

<div class="workbench" data-artifact-workbench data-workbench-view={effectiveView}>
  {#if effectiveView === "preview" && activeEntry}
    <div class="wb-bar">
      <div class="wb-bar-left">
        <button
          type="button"
          class="sm ghost wb-back"
          title={t("artifact.backToList")}
          aria-label={t("artifact.backToList")}
          onclick={onOpenList}
        >
          <ArrowLeft size={14} />
          <span class="tabular">{index.groups.length}</span>
        </button>
        <div class="wb-title-block">
          <strong class="wb-filename" title={activeEntry.artifact.name}>
            {activeEntry.artifact.name}
          </strong>
          <small class="tabular">{formatArtifactSize(activeEntry.artifact.size_bytes)}</small>
        </div>
        {#if activeVersions.length > 1}
          <label class="wb-version-picker">
            <span class="sr-only">{t("artifact.versionSelect")}</span>
            <select
              aria-label={t("artifact.versionSelect")}
              data-version-select
              value={activeEntry.artifact.id}
              onchange={(event) => onSelectArtifact((event.currentTarget as HTMLSelectElement).value)}
            >
              {#each activeVersions as ver (ver.artifact.id)}
                <option value={ver.artifact.id}>
                  {ver.isLatest
                    ? t("artifact.versionLatest", { version: ver.version })
                    : t("artifact.versionBadge", { version: ver.version })}
                </option>
              {/each}
            </select>
          </label>
        {/if}
      </div>

      <div class="wb-bar-actions">
        {#if canCompare}
          <button
            type="button"
            class="sm ghost wb-diff-btn"
            class:active={diffMode}
            aria-pressed={diffMode}
            title={diffMode ? t("artifact.exitCompare") : t("artifact.compareTitle")}
            onclick={() => onToggleDiff(!diffMode)}
          >
            <GitCompare size={14} />
            <span>{t("artifact.compare")}</span>
          </button>
        {/if}
        <button
          type="button"
          class="icon-btn sm-btn"
          aria-label={t("artifact.locateMessage")}
          title={t("artifact.locateMessage")}
          onclick={() => onLocateMessage(activeEntry.messageId)}
        >
          <Crosshair size={14} />
        </button>
        <button
          type="button"
          class="icon-btn sm-btn"
          aria-label={t("artifact.download", { name: activeEntry.artifact.name })}
          title={t("artifact.downloadTitle")}
          disabled={activeLoading}
          onclick={() => void downloadEntry(activeEntry)}
        >
          <Download size={14} />
        </button>
        <button
          type="button"
          class="icon-btn sm-btn"
          aria-label={activeEntry.isImage
            ? t("artifact.openLightbox")
            : t("artifact.openModalName", { name: activeEntry.artifact.name })}
          title={activeEntry.isImage ? t("artifact.openLightbox") : t("artifact.openModal")}
          disabled={activeLoading}
          onclick={() =>
            activeEntry.isImage
              ? onOpenLightbox(activeEntry.artifact.id)
              : onExpandModal(activeEntry.artifact.id)}
        >
          <Maximize2 size={14} />
        </button>
      </div>
    </div>

    {#if index.groups.length > 1 || dockedCard}
      <div class="wb-strip" role="tablist" aria-label={t("artifact.listTitle")}>
        {#each index.groups as group (group.key)}
          {@const selected = activeEntry.groupKey === group.key}
          <button
            type="button"
            role="tab"
            class="wb-chip"
            class:active={selected}
            aria-selected={selected}
            title={group.name}
            onclick={() => onSelectArtifact(selected ? activeEntry.artifact.id : group.latest.artifact.id)}
          >
            <span class="wb-chip-name">{group.name}</span>
            {#if group.versions.length > 1}
              <span class="wb-chip-ver tabular">v{group.latest.version}</span>
            {/if}
          </button>
        {/each}
        {#if dockedCard}
          <button
            type="button"
            role="tab"
            class="wb-chip card-chip"
            aria-selected="false"
            title={dockedCard.title}
            onclick={onSelectCard}
          >
            <LayoutPanelTop size={12} />
            <span class="wb-chip-name">{dockedCard.title || t("rich.interactiveCard")}</span>
          </button>
        {/if}
      </div>
    {/if}

    <div class="wb-stage">
      {#if diffMode && canCompare && resolvedBaseEntry}
        {#if activeLoading || baseLoading}
          <div class="wb-state" aria-live="polite" aria-busy="true">{t("artifact.loading")}</div>
        {:else if activeError || baseError}
          <div class="wb-state error" role="alert">
            {t("artifact.loadFailed", { error: tDynamic(activeError || baseError) })}
          </div>
        {:else if activeBytes && baseBytes}
          <ArtifactDiffView
            beforeEntry={resolvedBaseEntry}
            afterEntry={activeEntry}
            beforeBytes={baseBytes}
            afterBytes={activeBytes}
            allVersions={activeVersions}
            onSelectBase={onSelectDiffBase}
          />
        {/if}
      {:else if activeLoading}
        <div class="wb-state" aria-live="polite" aria-busy="true">{t("artifact.loading")}</div>
      {:else if activeError}
        <div class="wb-state error" role="alert">
          <p>{t("artifact.loadFailed", { error: tDynamic(activeError) })}</p>
        </div>
      {:else if activeEntry.isImage && activeImageUrl}
        <div class="wb-image-wrap">
          <div class="wb-image-bar">
            <span class="wb-image-meta">{activeEntry.artifact.mime}</span>
            <div class="wb-image-actions">
              <button
                type="button"
                class="sm ghost"
                aria-label={imageActualSize ? t("images.zoomOut") : t("images.zoomIn")}
                title={imageActualSize ? t("images.zoomOut") : t("images.zoomIn")}
                onclick={() => (imageActualSize = !imageActualSize)}
              >
                {#if imageActualSize}
                  <ZoomOut size={14} />
                {:else}
                  <ZoomIn size={14} />
                {/if}
              </button>
              <button
                type="button"
                class="sm ghost"
                onclick={() => onOpenLightbox(activeEntry.artifact.id)}
              >
                <Maximize2 size={13} />
                <span>{t("artifact.openLightbox")}</span>
              </button>
            </div>
          </div>
          <div class="wb-image-stage" class:actual={imageActualSize}>
            <button
              type="button"
              class="wb-image-btn"
              aria-label={imageActualSize ? t("images.zoomOut") : t("images.zoomIn")}
              onclick={() => (imageActualSize = !imageActualSize)}
            >
              <img src={activeImageUrl} alt={activeEntry.artifact.name} />
            </button>
          </div>
        </div>
      {:else if previewMatch && activeBytes}
        <div class="wb-plugin-host" bind:this={previewHost}></div>
      {:else if activeBytes}
        <div class="wb-fallback">
          <File size={32} />
          <strong>{activeEntry.artifact.name}</strong>
          <p class="muted">{t("artifact.unsupportedPreview")}</p>
          <small class="muted tabular">
            {activeEntry.artifact.mime} · {formatArtifactSize(activeEntry.artifact.size_bytes)}
          </small>
          <button type="button" class="sm primary" onclick={() => void downloadEntry(activeEntry)}>
            <Download size={14} />
            <span>{t("artifact.downloadTitle")}</span>
          </button>
        </div>
      {/if}
    </div>
  {:else if effectiveView === "card" && dockedCard}
    <div class="wb-bar">
      <div class="wb-bar-left">
        {#if index.groups.length > 0}
          <button
            type="button"
            class="sm ghost wb-back"
            title={t("artifact.backToList")}
            aria-label={t("artifact.backToList")}
            onclick={onOpenList}
          >
            <ArrowLeft size={14} />
            <span class="tabular">{index.groups.length}</span>
          </button>
        {/if}
        <div class="wb-title-block">
          <strong class="wb-filename" title={dockedCard.title || t("rich.interactiveCard")}>
            {dockedCard.title || t("rich.interactiveCard")}
          </strong>
          <small>{t("artifact.dockedCard")}</small>
        </div>
      </div>

      <div class="wb-bar-actions">
        <button
          type="button"
          class="icon-btn sm-btn"
          aria-label={t("rich.expandCardModal")}
          title={t("rich.expandCardModal")}
          onclick={openCardModal}
        >
          <Maximize2 size={14} />
        </button>
        <button
          type="button"
          class="icon-btn sm-btn"
          aria-label={t("artifact.undockCard")}
          title={t("artifact.undockCard")}
          onclick={onUndockCard}
        >
          <X size={15} />
        </button>
      </div>
    </div>

    <div class="wb-card-stage" data-docked-card-panel>
      <iframe
        bind:this={cardFrame}
        class="wb-card-frame"
        sandbox="allow-scripts"
        referrerpolicy="no-referrer"
        title={dockedCard.title || t("rich.interactiveCard")}
        srcdoc={dockedCardSrcdoc}
      ></iframe>

      {#if cardSelection && dockedCard.onSelectChoice}
        <footer class="wb-card-selection" data-docked-card-selection>
          <span class="selection-text" title={cardSelection.choice}>{cardSelection.choice}</span>
          <div class="selection-actions">
            <button type="button" class="sm primary" onclick={applyCardSelection}>
              <span>{t("rich.useSelection")}</span>
              <ArrowUpRight size={12} />
            </button>
            <button
              type="button"
              class="icon-btn sm-btn"
              aria-label={t("autonomous.preview.clearSelection")}
              title={t("autonomous.preview.clearSelection")}
              onclick={() => (cardSelection = null)}
            >
              <X size={13} />
            </button>
          </div>
        </footer>
      {/if}
    </div>

    <dialog
      bind:this={cardModal}
      class="card-modal"
      aria-label={dockedCard.title || t("rich.interactiveCard")}
      onclose={() => (cardModalOpen = false)}
      onclick={(event) => {
        if (event.target === cardModal) closeCardModal();
      }}
    >
      <div class="card-modal-head">
        <strong>{dockedCard.title || t("rich.interactiveCard")}</strong>
        <button
          type="button"
          class="icon-btn sm-btn"
          aria-label={t("artifact.closePreview")}
          title={t("artifact.closePreviewTitle")}
          onclick={closeCardModal}
        >
          <X size={16} />
        </button>
      </div>
      {#if cardModalOpen}
        <iframe
          bind:this={cardModalFrame}
          class="card-modal-frame"
          sandbox="allow-scripts"
          referrerpolicy="no-referrer"
          title={dockedCard.title || t("rich.interactiveCard")}
          srcdoc={dockedCardSrcdoc}
        ></iframe>
      {/if}
      {#if cardSelection && dockedCard.onSelectChoice}
        <footer class="wb-card-selection">
          <span class="selection-text" title={cardSelection.choice}>{cardSelection.choice}</span>
          <button type="button" class="sm primary" onclick={applyCardSelection}>
            <span>{t("rich.useSelection")}</span>
            <ArrowUpRight size={12} />
          </button>
        </footer>
      {/if}
    </dialog>
  {:else}
    <div class="wb-list-shell" data-artifact-list>
      {#if dockedCard}
        <div class="docked-banner">
          <button type="button" class="docked-banner-main" onclick={onSelectCard}>
            <LayoutPanelTop size={14} />
            <span class="docked-banner-title">{dockedCard.title || t("rich.interactiveCard")}</span>
            <span class="docked-pill">{t("artifact.dockedCard")}</span>
          </button>
          <button
            type="button"
            class="icon-btn sm-btn"
            aria-label={t("artifact.undockCard")}
            title={t("artifact.undockCard")}
            onclick={onUndockCard}
          >
            <X size={13} />
          </button>
        </div>
      {/if}

      {#if index.groups.length === 0}
        <div class="wb-empty">
          <File size={26} />
          <p>{t("artifact.empty")}</p>
        </div>
      {:else}
        <div class="wb-list-controls">
          <label class="wb-search">
            <Search size={13} />
            <input
              type="search"
              placeholder={t("artifact.searchPlaceholder")}
              aria-label={t("artifact.searchPlaceholder")}
              bind:value={filterQuery}
            />
          </label>
          {#if index.images.length > 0 && index.images.length < index.entries.length}
            <div class="segmented wb-filter" role="tablist">
              <button
                type="button"
                role="tab"
                class:active={filterKind === "all"}
                aria-selected={filterKind === "all"}
                onclick={() => (filterKind = "all")}
              >
                {t("artifact.filterAll")}
              </button>
              <button
                type="button"
                role="tab"
                class:active={filterKind === "files"}
                aria-selected={filterKind === "files"}
                onclick={() => (filterKind = "files")}
              >
                {t("artifact.filterDocs")}
              </button>
              <button
                type="button"
                role="tab"
                class:active={filterKind === "images"}
                aria-selected={filterKind === "images"}
                onclick={() => (filterKind = "images")}
              >
                {t("artifact.filterImages")}
              </button>
            </div>
          {/if}
        </div>

        {#if filteredGroups.length === 0}
          <div class="wb-empty">
            <p>{t("artifact.noMatches")}</p>
          </div>
        {:else}
          <ul class="wb-list">
            {#each filteredGroups as group (group.key)}
              {@const latest = group.latest}
              {@const icon = fileIconKind(latest)}
              {@const isSelected = selectedArtifactId !== null && group.versions.some((v) => v.artifact.id === selectedArtifactId)}
              <li class="wb-item" class:selected={isSelected}>
                <div class="wb-item-row">
                  <button
                    type="button"
                    class="wb-item-main"
                    onclick={() => onSelectArtifact(latest.artifact.id)}
                  >
                    <span class="wb-item-icon" aria-hidden="true">
                      {#if icon === "image"}
                        <FileImage size={15} />
                      {:else if icon === "sheet"}
                        <FileSpreadsheet size={15} />
                      {:else if icon === "code"}
                        <FileCode2 size={15} />
                      {:else if icon === "doc"}
                        <FileText size={15} />
                      {:else}
                        <File size={15} />
                      {/if}
                    </span>
                    <span class="wb-item-meta">
                      <span class="wb-item-title-row">
                        <span class="wb-item-name" title={group.name}>{group.name}</span>
                        {#if group.versions.length > 1}
                          <span class="wb-ver-badge tabular">
                            {t("artifact.versionBadge", { version: latest.version })}
                          </span>
                        {/if}
                      </span>
                      <span class="wb-item-sub tabular">
                        {formatArtifactSize(latest.artifact.size_bytes)}
                        ·
                        {latest.source === "initial"
                          ? t("artifact.locateInitial")
                          : t("artifact.turnSource", { seq: latest.seq })}
                        {#if group.versions.length > 1}
                          · {t("artifact.versionCount", { count: group.versions.length })}
                        {/if}
                      </span>
                    </span>
                  </button>
                  <div class="wb-item-actions">
                    <button
                      type="button"
                      class="icon-btn sm-btn"
                      aria-label={t("artifact.locateMessage")}
                      title={t("artifact.locateMessage")}
                      onclick={() => onLocateMessage(latest.messageId)}
                    >
                      <Crosshair size={13} />
                    </button>
                    <button
                      type="button"
                      class="icon-btn sm-btn"
                      aria-label={t("artifact.download", { name: latest.artifact.name })}
                      title={t("artifact.downloadTitle")}
                      onclick={() => void downloadEntry(latest)}
                    >
                      <Download size={13} />
                    </button>
                  </div>
                </div>

                {#if group.versions.length > 1}
                  <div class="wb-item-versions">
                    {#each group.versions as ver (ver.artifact.id)}
                      <button
                        type="button"
                        class="ver-chip tabular"
                        class:active={selectedArtifactId === ver.artifact.id}
                        onclick={() => onSelectArtifact(ver.artifact.id)}
                      >
                        {t("artifact.versionBadge", { version: ver.version })}
                      </button>
                    {/each}
                    {#if isDiffableArtifact(latest.artifact)}
                      <button
                        type="button"
                        class="ver-chip diff-chip"
                        onclick={() => {
                          onSelectArtifact(latest.artifact.id);
                          onToggleDiff(true);
                        }}
                      >
                        <GitCompare size={11} />
                        <span>{t("artifact.compare")}</span>
                      </button>
                    {/if}
                  </div>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      {/if}
    </div>
  {/if}
</div>

<style>
  .workbench {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .wb-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .wb-bar-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    flex: 1;
  }

  .wb-back {
    flex-shrink: 0;
    gap: 4px;
    padding: 3px 7px;
    font-size: 11.5px;
  }

  .wb-title-block {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
    flex: 1;
  }

  .wb-filename {
    font-size: 12.5px;
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-primary);
  }

  .wb-title-block small {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .wb-version-picker select {
    height: 24px;
    padding: 0 22px 0 7px;
    font-size: 11.5px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .wb-bar-actions {
    display: flex;
    align-items: center;
    gap: 3px;
    flex-shrink: 0;
  }

  .wb-diff-btn {
    height: 24px;
    padding: 0 7px;
    gap: 4px;
    font-size: 11.5px;
  }

  .wb-diff-btn.active {
    background: var(--accent-soft, rgba(96, 165, 250, 0.16));
    color: var(--accent, var(--link-color));
    border-color: color-mix(in srgb, var(--accent, #60a5fa) 40%, transparent);
  }

  .sm-btn {
    width: 26px;
    height: 26px;
  }

  .wb-strip {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    overflow-x: auto;
    flex-shrink: 0;
  }

  .wb-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    max-width: 180px;
    padding: 3px 8px;
    border-radius: 6px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
    cursor: pointer;
    flex-shrink: 0;
  }

  .wb-chip:hover {
    background: var(--bg-surface);
    color: var(--text-primary);
    border-color: var(--border-subtle);
  }

  .wb-chip.active {
    background: var(--bg-surface);
    color: var(--text-primary);
    border-color: var(--border);
    font-weight: 550;
  }

  .wb-chip-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .wb-chip-ver {
    font-size: 10px;
    padding: 0 4px;
    border-radius: 4px;
    background: var(--bg-surface-2);
    color: var(--text-muted);
  }

  .wb-stage {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    background: var(--bg-surface);
  }

  .wb-plugin-host {
    flex: 1;
    min-height: 0;
    width: 100%;
    height: 100%;
    overflow: hidden;
  }

  .wb-state {
    margin: auto;
    padding: 20px;
    font-size: 12.5px;
    color: var(--text-muted);
    text-align: center;
  }

  .wb-state.error {
    color: var(--status-danger);
  }

  .wb-image-wrap {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }

  .wb-image-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .wb-image-meta {
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .wb-image-actions {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  .wb-image-stage {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 16px;
    background: var(--bg-canvas);
  }

  .wb-image-stage.actual {
    align-items: flex-start;
    justify-content: flex-start;
  }

  .wb-image-btn {
    padding: 0;
    border: 0;
    background: transparent;
    cursor: zoom-in;
    margin: auto;
  }

  .wb-image-stage.actual .wb-image-btn {
    cursor: zoom-out;
  }

  .wb-image-btn img {
    display: block;
    max-width: 100%;
    max-height: 100%;
    object-fit: contain;
    border-radius: 4px;
  }

  .wb-image-stage.actual .wb-image-btn img {
    max-width: none;
    max-height: none;
  }

  .wb-fallback {
    margin: auto;
    padding: 28px 20px;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    text-align: center;
    color: var(--text-primary);
  }

  .wb-fallback p {
    margin: 0;
    font-size: 12.5px;
  }

  /* Docked polaris-card */
  .wb-card-stage {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg-surface);
  }

  .wb-card-frame {
    flex: 1;
    width: 100%;
    border: 0;
    min-height: 0;
    background: transparent;
  }

  .wb-card-selection {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 10px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .selection-text {
    min-width: 0;
    flex: 1;
    font-size: 12px;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .selection-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .card-modal {
    margin: auto;
    width: min(94vw, 1120px);
    height: min(88vh, 840px);
    max-width: 94vw;
    max-height: 88vh;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: 10px;
    background: var(--bg-surface);
    color: var(--text-primary);
    overflow: hidden;
  }

  .card-modal[open] {
    display: flex;
    flex-direction: column;
  }

  .card-modal::backdrop {
    background: var(--overlay-backdrop-strong);
  }

  .card-modal-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .card-modal-frame {
    flex: 1;
    width: 100%;
    border: 0;
    min-height: 0;
  }

  /* List view */
  .wb-list-shell {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 10px 12px 24px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .docked-banner {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 8px;
    border-radius: 8px;
    border: 1px solid var(--border);
    background: var(--bg-surface);
  }

  .docked-banner-main {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 7px;
    border: 0;
    background: transparent;
    color: var(--text-primary);
    cursor: pointer;
    text-align: left;
    padding: 0;
    font-size: 12px;
  }

  .docked-banner-title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 550;
  }

  .docked-pill {
    font-size: 10px;
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--bg-surface-2);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .wb-list-controls {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .wb-search {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 0 8px;
    height: 30px;
    border-radius: 7px;
    border: 1px solid var(--border);
    background: var(--bg-surface);
    color: var(--text-muted);
  }

  .wb-search input {
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
    color: var(--text-primary);
    font-size: 12px;
    outline: none;
    padding: 0;
  }

  .wb-filter {
    padding: 2px;
  }

  .wb-filter button {
    flex: 1;
    padding: 3px 8px;
    font-size: 11.5px;
  }

  .wb-empty {
    margin: auto;
    padding: 28px 16px;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    color: var(--text-muted);
    font-size: 12.5px;
    text-align: center;
  }

  .wb-empty p {
    margin: 0;
  }

  .wb-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .wb-item {
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
    background: var(--bg-surface);
    padding: 7px 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .wb-item.selected {
    border-color: var(--accent, var(--border));
  }

  .wb-item-row {
    display: flex;
    align-items: flex-start;
    gap: 6px;
  }

  .wb-item-main {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: flex-start;
    gap: 8px;
    border: 0;
    background: transparent;
    padding: 0;
    text-align: left;
    color: var(--text-primary);
    cursor: pointer;
  }

  .wb-item-icon {
    color: var(--text-muted);
    margin-top: 2px;
    flex-shrink: 0;
  }

  .wb-item-meta {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    flex: 1;
  }

  .wb-item-title-row {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }

  .wb-item-name {
    font-size: 12.5px;
    font-weight: 560;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .wb-ver-badge {
    font-size: 10px;
    font-weight: 600;
    padding: 1px 5px;
    border-radius: 999px;
    background: var(--bg-surface-2);
    border: 1px solid var(--border);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .wb-item-sub {
    font-size: 11px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .wb-item-actions {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }

  .wb-item-versions {
    display: flex;
    align-items: center;
    gap: 4px;
    flex-wrap: wrap;
    padding-left: 23px;
  }

  .ver-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 7px;
    border-radius: 5px;
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    color: var(--text-muted);
    font-size: 11px;
    cursor: pointer;
  }

  .ver-chip:hover {
    color: var(--text-primary);
    border-color: var(--border);
  }

  .ver-chip.active {
    background: var(--bg-elevated);
    color: var(--text-primary);
    border-color: var(--border);
    font-weight: 600;
  }

  .ver-chip.diff-chip {
    color: var(--accent, var(--link-color));
  }

  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip: rect(0, 0, 0, 0);
    white-space: nowrap;
    border: 0;
  }
</style>
