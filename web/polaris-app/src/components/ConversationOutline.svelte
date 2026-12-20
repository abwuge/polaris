<script lang="ts">
  import {
    CheckCircle2,
    MessageSquare,
    Paperclip,
    Terminal,
    X,
  } from "@lucide/svelte";
  import type { ConversationOutlineNode } from "../lib/conversation-tools";
  import { formatShortTime } from "../lib/format";
  import { t } from "../lib/i18n";

  let {
    nodes,
    activeDomId = null,
    onJump,
    onClose,
  }: {
    nodes: ConversationOutlineNode[];
    activeDomId?: string | null;
    onJump: (domId: string) => void;
    onClose: () => void;
  } = $props();

  let showTools = $state(true);

  const hasToolNodes = $derived(nodes.some((n) => n.kind === "tools"));
  const visibleNodes = $derived(
    showTools ? nodes : nodes.filter((n) => n.kind !== "tools"),
  );
  const turnCount = $derived(nodes.filter((n) => n.kind === "user").length);
</script>

<aside class="outline-rail" aria-label={t("outline.title")}>
  <div class="outline-head">
    <div class="outline-head-main">
      <span class="outline-title">{t("outline.title")}</span>
      {#if turnCount > 0}
        <span class="outline-count tabular">{t("outline.turnCount", { count: turnCount })}</span>
      {/if}
    </div>
    <div class="outline-head-actions">
      {#if hasToolNodes}
        <button
          type="button"
          class="outline-filter-btn"
          class:active={showTools}
          aria-pressed={showTools}
          title={t("outline.toggleTools")}
          onclick={() => (showTools = !showTools)}
        >
          <Terminal size={12} />
        </button>
      {/if}
      <button
        type="button"
        class="icon-btn outline-close-btn"
        aria-label={t("outline.close")}
        title={t("outline.close")}
        onclick={onClose}
      >
        <X size={14} />
      </button>
    </div>
  </div>

  <nav class="outline-list" aria-label={t("outline.listLabel")}>
    {#if visibleNodes.length === 0}
      <p class="outline-empty">{t("outline.empty")}</p>
    {:else}
      {#each visibleNodes as node (node.id)}
        {@const isActive = activeDomId === node.domId}
        <button
          type="button"
          class="outline-item"
          class:is-user={node.kind === "user"}
          class:is-tools={node.kind === "tools"}
          class:is-delivery={node.kind === "delivery"}
          class:is-reply={node.kind === "reply"}
          class:is-active={isActive}
          aria-current={isActive ? "location" : undefined}
          title={node.title}
          onclick={() => onJump(node.domId)}
        >
          <span class="outline-marker" aria-hidden="true">
            {#if node.kind === "user"}
              <span class="outline-turn-num tabular">{node.turnNumber}</span>
            {:else if node.kind === "tools"}
              <Terminal size={11} />
            {:else if node.kind === "delivery"}
              <CheckCircle2 size={12} />
            {:else}
              <MessageSquare size={11} />
            {/if}
          </span>
          <span class="outline-body">
            <span class="outline-item-title">{node.title}</span>
            <span class="outline-item-meta">
              {#if node.kind === "tools" && node.stepCount}
                <span>{t("outline.stepsMeta", { count: node.stepCount })}</span>
                {#if node.hasError}
                  <span class="outline-err-dot" aria-label={t("tool.failed")}></span>
                {/if}
              {:else if node.kind === "delivery"}
                <span>{t("outline.deliveryNode")}</span>
              {:else if node.sender && node.kind !== "user"}
                <span>{node.sender}</span>
              {/if}
              {#if node.artifactCount}
                <span class="outline-artifact-chip tabular">
                  <Paperclip size={10} />
                  {node.artifactCount}
                </span>
              {/if}
              {#if node.timestamp}
                <time class="tabular" datetime={node.timestamp}>{formatShortTime(node.timestamp)}</time>
              {/if}
            </span>
          </span>
        </button>
      {/each}
    {/if}
  </nav>
</aside>

<style>
  .outline-rail {
    width: 232px;
    flex-shrink: 0;
    border-left: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    display: flex;
    flex-direction: column;
    min-height: 0;
  }

  .outline-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 9px 10px 8px 12px;
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .outline-head-main {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }

  .outline-title {
    font-size: 12px;
    font-weight: 600;
    color: var(--text-primary);
    white-space: nowrap;
  }

  .outline-count {
    font-size: 11px;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .outline-head-actions {
    display: flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }

  .outline-filter-btn {
    width: 24px;
    height: 24px;
    padding: 0;
    border-radius: var(--radius-xs);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
  }

  .outline-filter-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .outline-filter-btn.active {
    background: var(--accent-soft);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .outline-close-btn {
    width: 24px;
    height: 24px;
    padding: 0;
  }

  .outline-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .outline-empty {
    margin: 16px 8px;
    font-size: 12px;
    color: var(--text-muted);
    text-align: center;
  }

  .outline-item {
    position: relative;
    display: flex;
    align-items: flex-start;
    gap: 8px;
    width: 100%;
    text-align: left;
    padding: 6px 8px;
    border: 1px solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    cursor: pointer;
    transition: background 0.12s ease, border-color 0.12s ease;
  }

  .outline-item:hover {
    background: var(--bg-surface-2);
    border-color: var(--border-subtle);
  }

  .outline-item.is-active {
    background: var(--accent-soft);
    border-color: var(--border);
  }

  .outline-item.is-tools,
  .outline-item.is-reply {
    padding-left: 16px;
    color: var(--text-secondary);
  }

  .outline-item.is-delivery {
    padding-left: 12px;
  }

  .outline-marker {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    width: 18px;
    height: 18px;
    margin-top: 1px;
    color: var(--text-muted);
  }

  .outline-turn-num {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 18px;
    height: 18px;
    padding: 0 4px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border);
    color: var(--text-secondary);
    font-size: 10.5px;
    font-weight: 600;
  }

  .outline-item.is-active .outline-turn-num {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }

  .outline-item.is-delivery .outline-marker {
    color: var(--status-success);
  }

  .outline-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .outline-item-title {
    font-size: 12px;
    line-height: 1.35;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    word-break: break-word;
  }

  .outline-item.is-user .outline-item-title {
    font-weight: 500;
  }

  .outline-item-meta {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 10.5px;
    color: var(--text-muted);
  }

  .outline-err-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--status-danger);
    display: inline-block;
  }

  .outline-artifact-chip {
    display: inline-flex;
    align-items: center;
    gap: 2px;
  }

  @media (max-width: 960px) {
    .outline-rail {
      position: absolute;
      top: 8px;
      right: 8px;
      bottom: 8px;
      width: min(260px, calc(100% - 16px));
      border: 1px solid var(--border);
      border-radius: var(--radius-md);
      box-shadow: var(--shadow-md);
      z-index: 25;
    }
  }
</style>
