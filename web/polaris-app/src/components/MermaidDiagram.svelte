<script lang="ts">
  import { onMount } from "svelte";
  import DOMPurify from "dompurify";
  import { Code2, Eye, Maximize2, X } from "@lucide/svelte";
  import { t } from "../lib/i18n";

  let { code, pending = false }: { code: string; pending?: boolean } = $props();

  let theme = $state<"dark" | "light">("dark");
  let svgHtml = $state("");
  let renderFailed = $state(false);
  let showSource = $state(false);
  let expanded = $state(false);
  let modal = $state<HTMLDialogElement>();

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

  function sanitizeMermaidSvg(raw: string): string {
    // Strip external @import font requests so diagrams remain 100% offline.
    const offline = raw.replace(/@import\s+url\([^)]*\)\s*;?/gi, "");
    return DOMPurify.sanitize(offline, {
      USE_PROFILES: { svg: true, svgFilters: true },
      ADD_TAGS: ["style"],
      ADD_ATTR: ["style", "viewBox", "preserveAspectRatio"],
      FORBID_TAGS: ["script", "foreignObject", "iframe", "object", "embed"],
    });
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
      renderFailed = false;
      return;
    }

    let cancelled = false;
    renderFailed = false;

    void import("beautiful-mermaid")
      .then((mod) => mod.renderMermaid(source, themeOptions(currentTheme)))
      .then((svg) => {
        if (cancelled) return;
        const clean = sanitizeMermaidSvg(svg);
        if (clean.includes("<svg")) {
          svgHtml = clean;
          renderFailed = false;
        } else {
          svgHtml = "";
          renderFailed = true;
        }
      })
      .catch(() => {
        if (cancelled) return;
        svgHtml = "";
        renderFailed = true;
      });

    return () => {
      cancelled = true;
    };
  });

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
  <div class="mermaid-pending" data-rich-block="mermaid-pending" role="status">
    <span class="status-dot running" aria-hidden="true"></span>
    <span>{t("rich.diagramLoading")}</span>
  </div>
{:else if renderFailed || showSource || !svgHtml}
  <div class="mermaid-block is-source" data-rich-block="mermaid">
    {#if svgHtml}
      <div class="mermaid-actions">
        <button
          type="button"
          class="icon-btn sm-action"
          aria-label={t("rich.showDiagram")}
          title={t("rich.showDiagram")}
          onclick={() => (showSource = false)}
        >
          <Eye size={13} />
        </button>
      </div>
    {/if}
    <pre><code>{code}</code></pre>
  </div>
{:else}
  <figure class="mermaid-block hover-host" data-rich-block="mermaid">
    <div class="mermaid-actions hover-actions">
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
    onclose={() => {
      expanded = false;
    }}
  >
    <div class="modal-head">
      <strong>{t("rich.diagramPreview")}</strong>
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
    <div class="modal-canvas">{@html svgHtml}</div>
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

  .mermaid-block.is-source pre {
    margin: 0;
    border: 0;
    border-radius: 0;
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

  .sm-action {
    width: 26px;
    height: 26px;
  }

  .mermaid-modal {
    padding: 0;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    background: var(--bg-surface);
    color: var(--text-primary);
    width: min(92vw, 1100px);
    max-height: 88vh;
    box-shadow: var(--shadow-lg);
    overflow: hidden;
  }

  .mermaid-modal::backdrop {
    background: rgba(0, 0, 0, 0.56);
    backdrop-filter: blur(4px);
  }

  .modal-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 10px 14px;
    border-bottom: 1px solid var(--border);
    font-size: 13px;
  }

  .modal-canvas {
    padding: 20px;
    overflow: auto;
    max-height: calc(88vh - 52px);
    display: flex;
    justify-content: center;
  }

  .modal-canvas :global(svg) {
    max-width: 100%;
    height: auto;
  }
</style>
