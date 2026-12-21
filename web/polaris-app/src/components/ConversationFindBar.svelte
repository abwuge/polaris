<script lang="ts">
  import { tick } from "svelte";
  import { ChevronDown, ChevronUp, Search, Wrench, X } from "@lucide/svelte";
  import { protectComposition } from "../lib/composition";
  import type {
    ConversationSearchOccurrence,
    ConversationSearchScope,
  } from "../lib/conversation-tools";
  import { t } from "../lib/i18n";

  let {
    query = $bindable(""),
    includeTools = $bindable(true),
    scope = $bindable<ConversationSearchScope>("current"),
    hasMultipleChannels = false,
    activeIndex = 0,
    total = 0,
    activeMatch = null,
    onPrev,
    onNext,
    onClose,
  }: {
    query: string;
    includeTools: boolean;
    scope: ConversationSearchScope;
    hasMultipleChannels?: boolean;
    activeIndex: number;
    total: number;
    activeMatch: ConversationSearchOccurrence | null;
    onPrev: () => void;
    onNext: () => void;
    onClose: () => void;
  } = $props();

  let inputEl = $state<HTMLInputElement>();

  export function focusInput(selectAll = true): void {
    void tick().then(() => {
      if (!inputEl) return;
      inputEl.focus();
      if (selectAll) inputEl.select();
    });
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      if (event.shiftKey) onPrev();
      else onNext();
    }
  }

  const hasQuery = $derived(query.trim().length > 0);
  const counterLabel = $derived(
    !hasQuery ? "" : total > 0 ? `${activeIndex + 1} / ${total}` : "0 / 0",
  );
</script>

<div class="find-bar" role="search" aria-label={t("find.barLabel")}>
  <div class="find-input-wrap">
    <span class="find-icon" aria-hidden="true">
      <Search size={13} />
    </span>
    <input
      bind:this={inputEl}
      bind:value={query}
      use:protectComposition
      type="search"
      class="find-input"
      placeholder={t("find.placeholder")}
      aria-label={t("find.inputLabel")}
      autocomplete="off"
      spellcheck="false"
      onkeydown={handleKeydown}
    />
    {#if counterLabel}
      <span
        class="find-counter tabular"
        class:empty={total === 0}
        aria-live="polite"
      >
        {counterLabel}
      </span>
    {/if}
  </div>

  {#if activeMatch && (scope === "all" || activeMatch.isTool)}
    <span class="find-match-meta" title={activeMatch.snippet}>
      {#if scope === "all"}
        <span class="find-channel-pill">{activeMatch.channelLabel}</span>
      {/if}
      {#if activeMatch.isTool}
        <span class="find-tool-pill" title={t("find.inToolStep")}>
          <Wrench size={11} />
        </span>
      {/if}
    </span>
  {/if}

  <div class="find-controls">
    <div class="find-nav">
      <button
        type="button"
        class="icon-btn find-nav-btn"
        disabled={total === 0}
        aria-label={t("find.previous")}
        title={`${t("find.previous")} (Shift+Enter)`}
        onclick={onPrev}
      >
        <ChevronUp size={14} />
      </button>
      <button
        type="button"
        class="icon-btn find-nav-btn"
        disabled={total === 0}
        aria-label={t("find.next")}
        title={`${t("find.next")} (Enter)`}
        onclick={onNext}
      >
        <ChevronDown size={14} />
      </button>
    </div>

    <button
      type="button"
      class="find-chip-btn"
      class:active={includeTools}
      aria-pressed={includeTools}
      title={t("find.includeToolsHint")}
      onclick={() => (includeTools = !includeTools)}
    >
      <Wrench size={12} />
      <span class="find-chip-text">{t("find.includeTools")}</span>
    </button>

    {#if hasMultipleChannels}
      <div class="segmented find-scope" role="group" aria-label={t("find.scopeLabel")}>
        <button
          type="button"
          class:active={scope === "current"}
          aria-pressed={scope === "current"}
          onclick={() => (scope = "current")}
        >
          {t("find.scopeCurrent")}
        </button>
        <button
          type="button"
          class:active={scope === "all"}
          aria-pressed={scope === "all"}
          onclick={() => (scope = "all")}
        >
          {t("find.scopeAll")}
        </button>
      </div>
    {/if}

    <button
      type="button"
      class="icon-btn find-close-btn"
      aria-label={t("find.close")}
      title={`${t("find.close")} (Esc)`}
      onclick={onClose}
    >
      <X size={14} />
    </button>
  </div>
</div>

<style>
  .find-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
    padding: 7px 14px;
    background: var(--bg-rail);
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .find-input-wrap {
    flex: 1 1 200px;
    min-width: 160px;
    max-width: 360px;
    display: flex;
    align-items: center;
    gap: 6px;
    background: var(--bg-input);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    padding: 0 8px;
    height: 30px;
    transition: border-color 0.14s ease;
  }

  .find-input-wrap:focus-within {
    border-color: var(--accent-border);
  }

  .find-icon {
    display: inline-flex;
    align-items: center;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .find-input {
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
    color: var(--text-primary);
    font-size: 12.5px;
    padding: 0;
    height: 100%;
    outline: none;
  }

  .find-input::placeholder {
    color: var(--text-muted);
  }

  .find-input::-webkit-search-cancel-button {
    -webkit-appearance: none;
  }

  .find-counter {
    font-size: 11.5px;
    color: var(--text-secondary);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .find-counter.empty {
    color: var(--status-danger);
  }

  .find-match-meta {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 180px;
    min-width: 0;
  }

  .find-channel-pill {
    display: inline-block;
    max-width: 140px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11px;
    font-weight: 500;
    padding: 2px 7px;
    border-radius: var(--radius-pill);
    background: var(--link-soft);
    color: var(--link-color);
  }

  .find-tool-pill {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    border-radius: var(--radius-pill);
    background: var(--accent-soft);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .find-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin-left: auto;
  }

  .find-nav {
    display: inline-flex;
    align-items: center;
    gap: 2px;
  }

  .find-nav-btn,
  .find-close-btn {
    width: 26px;
    height: 26px;
    padding: 0;
  }

  .find-chip-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 26px;
    padding: 0 8px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border);
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
    cursor: pointer;
    transition: background 0.12s ease, border-color 0.12s ease, color 0.12s ease;
  }

  .find-chip-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .find-chip-btn.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--text-primary);
  }

  .find-scope {
    flex-shrink: 0;
  }

  .find-scope button {
    font-size: 11.5px;
    padding: 3px 8px;
  }

  @media (max-width: 640px) {
    .find-bar {
      padding: 6px 10px;
    }

    .find-input-wrap {
      max-width: none;
      flex-basis: 100%;
    }

    .find-controls {
      margin-left: 0;
      width: 100%;
      justify-content: flex-end;
    }

    .find-chip-text {
      display: none;
    }
  }
</style>
