<script lang="ts">
  import { getContext } from "svelte";
  import {
    ArrowUpRight,
    ChevronDown,
    ChevronRight,
    Maximize2,
    PanelRightOpen,
    X,
  } from "@lucide/svelte";
  import {
    artifactWorkbenchContext,
    type TaskArtifactWorkbenchController,
  } from "../lib/artifact-workbench";
  import { activeTheme } from "../lib/active-theme.svelte";
  import { t } from "../lib/i18n";
  import {
    parsePreviewBridgeMessage,
    type PreviewSelection,
  } from "../lib/preview-choice-bridge";
  import {
    parseCardResizeMessage,
    prepareInlineCardDocument,
  } from "../lib/rich-markdown";

  let {
    html,
    title = "",
    pending = false,
    onSelectChoice,
  }: {
    html: string;
    title?: string;
    pending?: boolean;
    onSelectChoice?: (choice: string, detail?: string) => void;
  } = $props();

  const workbench = getContext<TaskArtifactWorkbenchController | undefined>(
    artifactWorkbenchContext,
  );

  let collapsed = $state(false);
  let expanded = $state(false);
  let frameHeight = $state(240);
  let selected = $state<PreviewSelection | null>(null);
  let inlineFrame = $state<HTMLIFrameElement>();
  let modalFrame = $state<HTMLIFrameElement>();
  let modal = $state<HTMLDialogElement>();

  const cardId =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : Math.random().toString(36).slice(2);
  const bridgeToken = cardId;

  const canDock = $derived(Boolean(workbench?.canSplitPanel()));
  const docked = $derived(Boolean(workbench?.isDockedCard(cardId)));

  const srcdoc = $derived(
    pending || !html.trim()
      ? ""
      : prepareInlineCardDocument(html, { token: bridgeToken, theme: activeTheme.current }),
  );

  function dockToPanel() {
    if (!workbench || !html.trim()) return;
    workbench.dockCard({
      id: cardId,
      title: title || t("rich.interactiveCard"),
      html,
      onSelectChoice,
    });
  }

  function undockFromPanel() {
    workbench?.undockCard(cardId);
  }

  $effect(() => {
    if (pending || !srcdoc) return;
    const onMessage = (event: MessageEvent) => {
      const fromInline = Boolean(
        inlineFrame?.contentWindow && event.source === inlineFrame.contentWindow,
      );
      const fromModal = Boolean(
        modalFrame?.contentWindow && event.source === modalFrame.contentWindow,
      );
      if (!fromInline && !fromModal) return;

      if (fromInline) {
        const resized = parseCardResizeMessage(event.data, bridgeToken);
        if (resized) {
          frameHeight = resized.height;
          return;
        }
      }

      const bridge = parsePreviewBridgeMessage(event.data, bridgeToken);
      if (!bridge) return;
      if (bridge.kind === "clear") {
        selected = null;
        return;
      }
      if (bridge.selection.source === "iframe_initial") {
        // Do not show an unsolicited selection footer on initial load.
        return;
      }
      selected = bridge.selection;
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  });

  function applySelection() {
    if (!selected || !onSelectChoice) return;
    onSelectChoice(selected.choice, selected.detail);
    if (expanded) closeModal();
  }

  function openModal() {
    expanded = true;
    queueMicrotask(() => {
      if (modal && !modal.open) modal.showModal();
    });
  }

  function closeModal() {
    expanded = false;
    if (modal?.open) modal.close();
  }
</script>

{#if pending}
  <div class="card-pending" data-rich-block="card-pending" aria-live="polite" aria-busy="true">
    <span class="status-dot running" aria-hidden="true"></span>
    <span>{title || t("rich.cardLoading")}</span>
  </div>
{:else if srcdoc}
  <section
    class="inline-card hover-host"
    data-rich-block="card"
    aria-label={title || t("rich.interactiveCard")}
  >
    <header class="card-head">
      <button
        type="button"
        class="card-toggle"
        aria-expanded={!collapsed}
        aria-label={collapsed ? t("rich.expandCard") : t("rich.collapseCard")}
        onclick={() => (collapsed = !collapsed)}
      >
        {#if collapsed}
          <ChevronRight size={14} />
        {:else}
          <ChevronDown size={14} />
        {/if}
        <span class="card-title">{title || t("rich.interactiveCard")}</span>
      </button>
      <div class="card-head-actions hover-actions">
        {#if canDock && !docked}
          <button
            type="button"
            class="icon-btn sm-action"
            aria-label={t("rich.dockCard")}
            title={t("rich.dockCard")}
            onclick={dockToPanel}
          >
            <PanelRightOpen size={13} />
          </button>
        {/if}
        <button
          type="button"
          class="icon-btn sm-action"
          aria-label={t("rich.expandCardModal")}
          title={t("rich.expandCardModal")}
          onclick={openModal}
        >
          <Maximize2 size={13} />
        </button>
      </div>
    </header>

    {#if docked}
      <div class="card-docked-notice" data-card-docked>
        <span>{t("rich.cardDocked")}</span>
        <div class="card-docked-actions">
          <button type="button" class="sm ghost" onclick={dockToPanel}>
            {t("rich.focusDocked")}
          </button>
          <button type="button" class="sm ghost" onclick={undockFromPanel}>
            {t("rich.returnInline")}
          </button>
        </div>
      </div>
    {:else if !collapsed}
      <iframe
        bind:this={inlineFrame}
        class="card-frame"
        style={`height: ${frameHeight}px`}
        sandbox="allow-scripts"
        referrerpolicy="no-referrer"
        title={title || t("rich.interactiveCard")}
        {srcdoc}
      ></iframe>

      {#if selected && onSelectChoice}
        <footer class="card-selection-bar" data-card-selection>
          <span class="selection-text" title={selected.choice}>
            {selected.choice}
          </span>
          <div class="selection-actions">
            <button
              type="button"
              class="sm primary"
              onclick={applySelection}
            >
              <span>{t("rich.useSelection")}</span>
              <ArrowUpRight size={12} />
            </button>
            <button
              type="button"
              class="icon-btn sm-action"
              aria-label={t("autonomous.preview.clearSelection")}
              title={t("autonomous.preview.clearSelection")}
              onclick={() => (selected = null)}
            >
              <X size={13} />
            </button>
          </div>
        </footer>
      {/if}
    {/if}
  </section>
{/if}

{#if expanded && srcdoc}
  <dialog
    bind:this={modal}
    class="card-modal"
    aria-label={title || t("rich.interactiveCard")}
    onclick={(event) => {
      if (event.target === modal) closeModal();
    }}
    onclose={() => {
      expanded = false;
    }}
  >
    <div class="card-modal-head">
      <strong>{title || t("rich.interactiveCard")}</strong>
      <button
        type="button"
        class="icon-btn"
        aria-label={t("common.close")}
        title={t("common.close")}
        onclick={closeModal}
      >
        <X size={16} />
      </button>
    </div>
    <iframe
      bind:this={modalFrame}
      class="card-modal-frame"
      sandbox="allow-scripts"
      referrerpolicy="no-referrer"
      title={title || t("rich.interactiveCard")}
      {srcdoc}
    ></iframe>
    {#if selected && onSelectChoice}
      <footer class="card-selection-bar">
        <span class="selection-text" title={selected.choice}>
          {selected.choice}
        </span>
        <div class="selection-actions">
          <button type="button" class="sm primary" onclick={applySelection}>
            <span>{t("rich.useSelection")}</span>
            <ArrowUpRight size={12} />
          </button>
        </div>
      </footer>
    {/if}
  </dialog>
{/if}

<style>
  .card-pending {
    margin: 0.7em 0;
    padding: 10px 13px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px dashed var(--border);
    color: var(--text-muted);
    font-size: 12px;
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }

  .inline-card {
    margin: 0.75em 0;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    overflow: hidden;
  }

  .card-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 8px 6px 10px;
    background: var(--bg-surface-2);
    border-bottom: 1px solid var(--border-subtle);
  }

  .card-toggle {
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
    padding: 2px 4px;
    justify-content: flex-start;
    color: var(--text-secondary);
    font-size: 12px;
    font-weight: 550;
  }

  .card-toggle:hover {
    background: transparent;
    color: var(--text-primary);
  }

  .card-title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .card-head-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  .sm-action {
    width: 26px;
    height: 26px;
  }

  .card-frame {
    display: block;
    width: 100%;
    border: 0;
    background: transparent;
    transition: height 0.14s ease;
  }

  .card-docked-notice {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 9px 12px;
    font-size: 12px;
    color: var(--text-muted);
    background: var(--bg-surface);
  }

  .card-docked-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .card-selection-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 7px 10px;
    background: var(--bg-surface-2);
    border-top: 1px solid var(--border);
  }

  .selection-text {
    font-size: 12px;
    font-weight: 550;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .selection-actions {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex-shrink: 0;
  }

  .card-modal {
    padding: 0;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    background: var(--bg-surface);
    color: var(--text-primary);
    width: min(94vw, 1080px);
    height: min(88vh, 840px);
    box-shadow: var(--shadow-lg);
    overflow: hidden;
    flex-direction: column;
  }

  .card-modal[open] {
    display: flex;
  }

  .card-modal::backdrop {
    background: rgba(0, 0, 0, 0.56);
    backdrop-filter: blur(4px);
  }

  .card-modal-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 10px 14px;
    border-bottom: 1px solid var(--border);
    font-size: 13px;
    flex-shrink: 0;
  }

  .card-modal-frame {
    flex: 1;
    width: 100%;
    border: 0;
    background: transparent;
  }
</style>
