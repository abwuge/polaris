<script lang="ts">
  import { onMount } from "svelte";
  import {
    Check,
    Code2,
    Copy,
    Download,
    Eye,
    Maximize2,
    Minus,
    Plus,
    X,
  } from "@lucide/svelte";
  import { copyPlainText } from "../lib/conversation-link";
  import { t } from "../lib/i18n";
  import { nextMermaidScopeId, sanitizeMermaidSvg } from "../lib/mermaid-sanitize";

  const MIN_ZOOM = 0.25;
  const MAX_ZOOM = 4;
  const ZOOM_STEP = 0.25;

  let { code, pending = false }: { code: string; pending?: boolean } = $props();

  const scopeBase = nextMermaidScopeId();
  let theme = $state<"dark" | "light">("dark");
  let svgHtml = $state("");
  let modalSvgHtml = $state("");
  let renderFailed = $state(false);
  let showSource = $state(false);
  let expanded = $state(false);
  let copied = $state(false);
  let copiedTimer: number | null = null;
  let modal = $state<HTMLDialogElement>();
  let modalCanvas = $state<HTMLDivElement>();

  let zoom = $state(1);
  let panX = $state(0);
  let panY = $state(0);
  let dragging = $state(false);
  let activePointerId: number | null = null;
  let dragStartX = 0;
  let dragStartY = 0;
  let dragOriginPanX = 0;
  let dragOriginPanY = 0;

  const zoomPercent = $derived(Math.round(zoom * 100));

  function detectTheme(): "dark" | "light" {
    if (typeof document === "undefined") return "dark";
    return document.documentElement.dataset.theme === "light" ? "light" : "dark";
  }

  function themeOptions(mode: "dark" | "light") {
    if (mode === "light") {
      return {
        bg: "#ffffff",
        fg: "#141416",
        line: "#686b76",
        accent: "#2563eb",
        muted: "#686b76",
        surface: "#f5f6f8",
        border: "#cbd5e1",
        font: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", sans-serif',
        padding: 24,
        transparent: true,
      };
    }
    return {
      bg: "#1b1b1e",
      fg: "#f4f4f5",
      line: "#8c8c94",
      accent: "#60a5fa",
      muted: "#a1a1aa",
      surface: "#232327",
      border: "#3f3f46",
      font: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", sans-serif',
      padding: 24,
      transparent: true,
    };
  }

  onMount(() => {
    theme = detectTheme();
    const observer = new MutationObserver(() => {
      const next = detectTheme();
      if (next !== theme) theme = next;
    });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    return () => observer.disconnect();
  });

  $effect(() => {
    const source = code.trim();
    const currentTheme = theme;
    if (pending || !source) {
      svgHtml = "";
      modalSvgHtml = "";
      renderFailed = false;
      return;
    }

    let cancelled = false;
    renderFailed = false;

    void import("beautiful-mermaid")
      .then((mod) => mod.renderMermaid(source, themeOptions(currentTheme)))
      .then((svg) => {
        if (cancelled) return;
        const cleanInline = sanitizeMermaidSvg(svg, `${scopeBase}-inline`);
        if (cleanInline.includes("<svg")) {
          svgHtml = cleanInline;
          modalSvgHtml = sanitizeMermaidSvg(svg, `${scopeBase}-modal`);
          renderFailed = false;
        } else {
          svgHtml = "";
          modalSvgHtml = "";
          renderFailed = true;
        }
      })
      .catch(() => {
        if (cancelled) return;
        svgHtml = "";
        modalSvgHtml = "";
        renderFailed = true;
      });

    return () => {
      cancelled = true;
    };
  });

  $effect(() => {
    return () => {
      if (copiedTimer !== null) {
        window.clearTimeout(copiedTimer);
        copiedTimer = null;
      }
    };
  });

  function clampZoom(value: number): number {
    const clamped = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, value));
    return Math.round(clamped * 100) / 100;
  }

  function resetView() {
    zoom = 1;
    panX = 0;
    panY = 0;
    dragging = false;
    activePointerId = null;
  }

  function zoomIn() {
    zoom = clampZoom(Math.round((zoom + ZOOM_STEP) * 100) / 100);
  }

  function zoomOut() {
    zoom = clampZoom(Math.round((zoom - ZOOM_STEP) * 100) / 100);
  }

  function openModal() {
    resetView();
    expanded = true;
    queueMicrotask(() => {
      if (modal && !modal.open) modal.showModal();
    });
  }

  function closeModal() {
    expanded = false;
    resetView();
    if (modal?.open) modal.close();
  }

  function handleModalWheel(event: WheelEvent) {
    event.preventDefault();
    if (event.deltaY === 0) return;
    const prevZoom = zoom;
    const factor = event.ctrlKey
      ? Math.exp(-event.deltaY * 0.01)
      : event.deltaY < 0
        ? 1.12
        : 1 / 1.12;
    const nextZoom = clampZoom(prevZoom * factor);
    if (nextZoom === prevZoom) return;

    if (modalCanvas) {
      const rect = modalCanvas.getBoundingClientRect();
      const offsetX = event.clientX - (rect.left + rect.width / 2);
      const offsetY = event.clientY - (rect.top + rect.height / 2);
      const ratio = nextZoom / prevZoom;
      panX = offsetX - (offsetX - panX) * ratio;
      panY = offsetY - (offsetY - panY) * ratio;
    }
    zoom = nextZoom;
  }

  function handlePointerDown(event: PointerEvent) {
    if (event.button !== 0) return;
    event.preventDefault();
    dragging = true;
    activePointerId = event.pointerId;
    dragStartX = event.clientX;
    dragStartY = event.clientY;
    dragOriginPanX = panX;
    dragOriginPanY = panY;
    try {
      (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    } catch {
      // Ignore synthetic events without active pointer capture support.
    }
  }

  function handlePointerMove(event: PointerEvent) {
    if (!dragging) return;
    if (activePointerId !== null && event.pointerId !== activePointerId) return;
    panX = dragOriginPanX + (event.clientX - dragStartX);
    panY = dragOriginPanY + (event.clientY - dragStartY);
  }

  function endPointerDrag(event: PointerEvent) {
    if (!dragging) return;
    if (activePointerId !== null && event.pointerId !== activePointerId) return;
    dragging = false;
    try {
      (event.currentTarget as HTMLElement).releasePointerCapture(event.pointerId);
    } catch {
      // Ignore when pointer capture was not acquired.
    }
    activePointerId = null;
  }

  function isEditableTarget(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    const tag = target.tagName;
    return (
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      target.isContentEditable
    );
  }

  function handleModalKeyDown(event: KeyboardEvent) {
    if (isEditableTarget(event.target)) return;
    if (event.metaKey || event.altKey) return;

    if (event.key === "Escape") {
      event.preventDefault();
      closeModal();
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
      resetView();
    }
  }

  function buildStandaloneSvg(rawSvg: string, mode: "dark" | "light"): string | null {
    if (!rawSvg.trim()) return null;
    const parser = new DOMParser();
    const doc = parser.parseFromString(rawSvg, "image/svg+xml");
    const root = doc.documentElement;
    if (!root || root.tagName.toLowerCase() !== "svg") return null;

    const svgNs = "http://www.w3.org/2000/svg";
    root.setAttribute("xmlns", svgNs);

    const bg = themeOptions(mode).bg;
    const existingStyle = root.getAttribute("style") ?? "";
    const cleanedStyle = existingStyle
      .split(";")
      .map((item) => item.trim())
      .filter((item) => item && !/^background(?:-color)?\s*:/i.test(item));
    cleanedStyle.push(`background-color: ${bg}`);
    root.setAttribute("style", cleanedStyle.join("; "));

    const bgRect = doc.createElementNS(svgNs, "rect");
    bgRect.setAttribute("data-polaris-bg", "true");
    bgRect.setAttribute("fill", bg);

    const vb = (root.getAttribute("viewBox") ?? "").trim().split(/[\s,]+/);
    if (vb.length === 4 && vb.every((part) => Number.isFinite(Number(part)))) {
      bgRect.setAttribute("x", vb[0]);
      bgRect.setAttribute("y", vb[1]);
      bgRect.setAttribute("width", vb[2]);
      bgRect.setAttribute("height", vb[3]);
    } else {
      bgRect.setAttribute("x", "0");
      bgRect.setAttribute("y", "0");
      bgRect.setAttribute("width", "100%");
      bgRect.setAttribute("height", "100%");
    }

    let insertBefore: ChildNode | null = root.firstChild;
    while (insertBefore) {
      if (insertBefore.nodeType === Node.TEXT_NODE && !insertBefore.textContent?.trim()) {
        insertBefore = insertBefore.nextSibling;
        continue;
      }
      if (
        insertBefore.nodeType === Node.ELEMENT_NODE &&
        ["style", "defs", "title", "desc", "metadata"].includes(
          (insertBefore as Element).localName.toLowerCase(),
        )
      ) {
        insertBefore = insertBefore.nextSibling;
        continue;
      }
      break;
    }
    root.insertBefore(bgRect, insertBefore);

    const serialized = new XMLSerializer().serializeToString(root);
    return `<?xml version="1.0" encoding="UTF-8"?>\n${serialized}`;
  }

  function downloadSvg() {
    const standalone = buildStandaloneSvg(modalSvgHtml || svgHtml, theme);
    if (!standalone) return;
    const blob = new Blob([standalone], { type: "image/svg+xml;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = "polaris-diagram.svg";
    document.body.append(link);
    link.click();
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function copySource() {
    try {
      await copyPlainText(code.replace(/\r?\n$/, ""));
      copied = true;
      if (copiedTimer !== null) window.clearTimeout(copiedTimer);
      copiedTimer = window.setTimeout(() => {
        copied = false;
        copiedTimer = null;
      }, 1400);
    } catch {
      // Ignore clipboard errors in restricted environments.
    }
  }
</script>

{#if pending}
  <div class="mermaid-pending" data-rich-block="mermaid-pending" aria-live="polite" aria-busy="true">
    <span class="status-dot running" aria-hidden="true"></span>
    <span>{t("rich.diagramLoading")}</span>
  </div>
{:else if renderFailed || showSource || !svgHtml}
  <div class="mermaid-block is-source" data-rich-block="mermaid">
    <div class="mermaid-source-header">
      <span class="mermaid-source-lang">mermaid</span>
      <div class="mermaid-source-actions">
        <button
          type="button"
          class="mermaid-source-btn"
          class:is-copied={copied}
          aria-label={copied ? t("code.copied") : t("rich.copySource")}
          title={copied ? t("code.copied") : t("rich.copySource")}
          onclick={() => void copySource()}
        >
          {#if copied}
            <Check size={12} />
            <span>{t("code.copied")}</span>
          {:else}
            <Copy size={12} />
            <span>{t("code.copy")}</span>
          {/if}
        </button>
        {#if svgHtml}
          <button
            type="button"
            class="mermaid-source-btn"
            aria-label={t("rich.showDiagram")}
            title={t("rich.showDiagram")}
            onclick={() => (showSource = false)}
          >
            <Eye size={12} />
            <span>{t("rich.showDiagram")}</span>
          </button>
        {/if}
      </div>
    </div>
    <pre><code>{code}</code></pre>
  </div>
{:else}
  <figure class="mermaid-block hover-host" data-rich-block="mermaid">
    <div class="mermaid-actions hover-actions" class:is-copied={copied}>
      <button
        type="button"
        class="icon-btn sm-action"
        class:is-copied={copied}
        aria-label={copied ? t("code.copied") : t("rich.copySource")}
        title={copied ? t("code.copied") : t("rich.copySource")}
        onclick={() => void copySource()}
      >
        {#if copied}
          <Check size={13} />
        {:else}
          <Copy size={13} />
        {/if}
      </button>
      <button
        type="button"
        class="icon-btn sm-action"
        aria-label={t("rich.viewSource")}
        title={t("rich.viewSource")}
        onclick={() => (showSource = true)}
      >
        <Code2 size={13} />
      </button>
      <button
        type="button"
        class="icon-btn sm-action"
        aria-label={t("rich.expandDiagram")}
        title={t("rich.expandDiagram")}
        onclick={openModal}
      >
        <Maximize2 size={13} />
      </button>
    </div>
    <div class="mermaid-canvas">{@html svgHtml}</div>
  </figure>
{/if}

{#if expanded && svgHtml}
  <dialog
    bind:this={modal}
    class="mermaid-modal"
    aria-label={t("rich.diagramPreview")}
    onclick={(event) => {
      if (event.target === modal) closeModal();
    }}
    onkeydown={handleModalKeyDown}
    onclose={() => {
      expanded = false;
      resetView();
    }}
  >
    <div class="modal-head">
      <strong>{t("rich.diagramPreview")}</strong>
      <div class="modal-toolbar">
        <div class="modal-zoom-group">
          <button
            type="button"
            class="icon-btn modal-tool-btn"
            data-mermaid-action="zoom-out"
            aria-label={t("rich.zoomOut")}
            title={t("rich.zoomOut")}
            disabled={zoom <= MIN_ZOOM}
            onclick={zoomOut}
          >
            <Minus size={14} />
          </button>
          <button
            type="button"
            class="modal-zoom-reset"
            data-mermaid-action="zoom-reset"
            aria-label={t("rich.resetZoom")}
            title={t("rich.resetZoom")}
            onclick={resetView}
          >
            {zoomPercent}%
          </button>
          <button
            type="button"
            class="icon-btn modal-tool-btn"
            data-mermaid-action="zoom-in"
            aria-label={t("rich.zoomIn")}
            title={t("rich.zoomIn")}
            disabled={zoom >= MAX_ZOOM}
            onclick={zoomIn}
          >
            <Plus size={14} />
          </button>
        </div>

        <span class="modal-divider" aria-hidden="true"></span>

        <button
          type="button"
          class="modal-action-btn"
          class:is-copied={copied}
          data-mermaid-action="copy-source"
          aria-label={copied ? t("code.copied") : t("rich.copySource")}
          title={copied ? t("code.copied") : t("rich.copySource")}
          onclick={() => void copySource()}
        >
          {#if copied}
            <Check size={13} />
            <span>{t("code.copied")}</span>
          {:else}
            <Copy size={13} />
            <span>{t("code.copy")}</span>
          {/if}
        </button>

        <button
          type="button"
          class="modal-action-btn"
          data-mermaid-action="download-svg"
          aria-label={t("rich.downloadSvg")}
          title={t("rich.downloadSvg")}
          onclick={downloadSvg}
        >
          <Download size={13} />
          <span>SVG</span>
        </button>

        <span class="modal-divider" aria-hidden="true"></span>

        <button
          type="button"
          class="icon-btn modal-tool-btn"
          aria-label={t("common.close")}
          title={t("common.close")}
          onclick={closeModal}
        >
          <X size={16} />
        </button>
      </div>
    </div>
    <div
      bind:this={modalCanvas}
      class="modal-canvas"
      class:is-dragging={dragging}
      role="application"
      aria-label={t("rich.diagramPreview")}
      data-mermaid-zoom={String(zoomPercent)}
      data-mermaid-pan={`${Math.round(panX)},${Math.round(panY)}`}
      onwheel={handleModalWheel}
      onpointerdown={handlePointerDown}
      onpointermove={handlePointerMove}
      onpointerup={endPointerDrag}
      onpointercancel={endPointerDrag}
    >
      <div
        class="modal-stage"
        style={`transform: translate(${panX}px, ${panY}px) scale(${zoom});`}
      >
        {@html modalSvgHtml || svgHtml}
      </div>
    </div>
  </dialog>
{/if}

<style>
  .mermaid-pending {
    margin: 0.7em 0;
    padding: 10px 13px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px dashed var(--border);
    color: var(--text-muted);
    font-size: 12px;
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }

  .mermaid-block {
    position: relative;
    margin: 0.75em 0;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    overflow: hidden;
  }

  .mermaid-block.is-source {
    background: var(--bg-code);
  }

  .mermaid-block.is-source pre {
    margin: 0;
    border: 0;
    border-radius: 0;
    background: transparent;
  }

  .mermaid-source-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 8px 5px 12px;
    background: color-mix(in srgb, var(--bg-surface-2) 72%, var(--bg-code));
    border-bottom: 1px solid var(--border-subtle);
    user-select: none;
    -webkit-user-select: none;
  }

  .mermaid-source-lang {
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 550;
    color: var(--text-muted);
  }

  .mermaid-source-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .mermaid-source-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 7px;
    border-radius: 5px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font-size: 11px;
    font-weight: 520;
    line-height: 1;
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }

  .mermaid-source-btn:hover,
  .mermaid-source-btn:focus-visible {
    background: var(--bg-surface);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .mermaid-source-btn:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  .mermaid-source-btn.is-copied {
    color: var(--status-success);
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 35%, transparent);
  }

  .mermaid-canvas {
    padding: 14px 16px;
    overflow-x: auto;
    display: flex;
    justify-content: center;
  }

  .mermaid-canvas :global(svg) {
    max-width: 100%;
    height: auto;
    display: block;
  }

  .mermaid-actions {
    position: absolute;
    top: 8px;
    right: 8px;
    z-index: 2;
    display: inline-flex;
    gap: 4px;
    padding: 2px;
    border-radius: var(--radius-sm);
    background: var(--bg-glass);
    border: 1px solid var(--border-subtle);
    backdrop-filter: blur(8px);
  }

  .mermaid-actions.is-copied {
    opacity: 1;
  }

  .sm-action {
    width: 26px;
    height: 26px;
  }

  .sm-action.is-copied {
    color: var(--status-success);
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 35%, transparent);
  }

  .mermaid-modal {
    padding: 0;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    background: var(--bg-surface);
    color: var(--text-primary);
    width: min(92vw, 1120px);
    height: min(86vh, 760px);
    max-height: 88vh;
    box-shadow: var(--shadow-lg);
    overflow: hidden;
  }

  .mermaid-modal[open] {
    display: flex;
    flex-direction: column;
  }

  .mermaid-modal::backdrop {
    background: rgba(0, 0, 0, 0.56);
    backdrop-filter: blur(4px);
  }

  .modal-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 12px 8px 14px;
    border-bottom: 1px solid var(--border);
    font-size: 13px;
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .modal-toolbar {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .modal-zoom-group {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 2px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .modal-tool-btn {
    width: 26px;
    height: 26px;
  }

  .modal-tool-btn:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }

  .modal-zoom-reset {
    min-width: 48px;
    height: 24px;
    padding: 0 6px;
    border: 0;
    border-radius: 5px;
    background: transparent;
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-weight: 560;
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease;
  }

  .modal-zoom-reset:hover,
  .modal-zoom-reset:focus-visible {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .modal-zoom-reset:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  .modal-action-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 28px;
    padding: 0 9px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: 11.5px;
    font-weight: 540;
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }

  .modal-action-btn:hover,
  .modal-action-btn:focus-visible {
    background: var(--bg-elevated);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .modal-action-btn:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  .modal-action-btn.is-copied {
    color: var(--status-success);
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 35%, transparent);
  }

  .modal-divider {
    width: 1px;
    height: 16px;
    background: var(--border);
    margin: 0 2px;
  }

  .modal-canvas {
    position: relative;
    flex: 1;
    min-height: 0;
    padding: 20px;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: grab;
    touch-action: none;
    background: var(--bg-surface);
  }

  .modal-canvas.is-dragging {
    cursor: grabbing;
    user-select: none;
    -webkit-user-select: none;
  }

  .modal-stage {
    transform-origin: center center;
    will-change: transform;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  .modal-stage :global(svg) {
    max-width: 100%;
    height: auto;
    display: block;
    pointer-events: none;
  }
</style>
