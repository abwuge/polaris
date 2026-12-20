<script lang="ts">
  import { onMount } from "svelte";
  import DOMPurify from "dompurify";
  import { Check, Code2, Copy, Eye, Maximize2, X } from "@lucide/svelte";
  import { copyPlainText } from "../lib/conversation-link";
  import { t } from "../lib/i18n";

  let { code, pending = false }: { code: string; pending?: boolean } = $props();

  let theme = $state<"dark" | "light">("dark");
  let svgHtml = $state("");
  let renderFailed = $state(false);
  let showSource = $state(false);
  let expanded = $state(false);
  let copied = $state(false);
  let copiedTimer: number | null = null;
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

  $effect(() => {
    return () => {
      if (copiedTimer !== null) {
        window.clearTimeout(copiedTimer);
        copiedTimer = null;
      }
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
