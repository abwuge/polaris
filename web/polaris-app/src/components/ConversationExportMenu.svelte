<script lang="ts">
  import { Check, Copy, Download } from "@lucide/svelte";
  import type {
    ConversationExportFormat,
    ConversationExportScope,
  } from "../lib/conversation-tools";
  import { t } from "../lib/i18n";

  let {
    hasTeam = false,
    currentMessageCount,
    currentToolCount,
    allMessageCount,
    allToolCount,
    onExport,
    onCopy,
    onClose,
  }: {
    hasTeam?: boolean;
    currentMessageCount: number;
    currentToolCount: number;
    allMessageCount: number;
    allToolCount: number;
    onExport: (opts: {
      format: ConversationExportFormat;
      scope: ConversationExportScope;
      includeTools: boolean;
    }) => void;
    onCopy: (opts: {
      format: ConversationExportFormat;
      scope: ConversationExportScope;
      includeTools: boolean;
    }) => Promise<boolean> | boolean;
    onClose: () => void;
  } = $props();

  let format = $state<ConversationExportFormat>("markdown");
  let scope = $state<ConversationExportScope>("current");
  let includeTools = $state(false);
  let copied = $state(false);
  let copyTimer = 0;

  const messageCount = $derived(
    scope === "all" && hasTeam ? allMessageCount : currentMessageCount,
  );
  const toolCount = $derived(
    scope === "all" && hasTeam ? allToolCount : currentToolCount,
  );

  function currentOptions() {
    return {
      format,
      scope: hasTeam ? scope : ("current" as ConversationExportScope),
      includeTools,
    };
  }

  async function handleCopy(): Promise<void> {
    const ok = await onCopy(currentOptions());
    if (!ok) return;
    copied = true;
    window.clearTimeout(copyTimer);
    copyTimer = window.setTimeout(() => {
      copied = false;
    }, 1400);
  }

  function handleDownload(): void {
    onExport(currentOptions());
    onClose();
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  class="export-popover"
  role="dialog"
  aria-label={t("export.title")}
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <div class="export-head">
    <span class="export-title">{t("export.title")}</span>
    <span class="export-stats tabular">
      {#if includeTools && toolCount > 0}
        {t("export.statsWithTools", { messages: messageCount, tools: toolCount })}
      {:else}
        {t("export.statsMessages", { messages: messageCount })}
      {/if}
    </span>
  </div>

  <div class="export-field">
    <span class="export-label">{t("export.formatLabel")}</span>
    <div class="segmented export-segmented" role="group" aria-label={t("export.formatLabel")}>
      <button
        type="button"
        class:active={format === "markdown"}
        aria-pressed={format === "markdown"}
        onclick={() => (format = "markdown")}
      >
        Markdown (.md)
      </button>
      <button
        type="button"
        class:active={format === "json"}
        aria-pressed={format === "json"}
        onclick={() => (format = "json")}
      >
        JSON (.json)
      </button>
    </div>
  </div>

  {#if hasTeam}
    <div class="export-field">
      <span class="export-label">{t("export.scopeLabel")}</span>
      <div class="segmented export-segmented" role="group" aria-label={t("export.scopeLabel")}>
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
    </div>
  {/if}

  <label class="export-checkbox">
    <input type="checkbox" bind:checked={includeTools} />
    <span>{t("export.includeTools")}</span>
  </label>

  <div class="export-actions">
    <button type="button" class="sm ghost export-action-btn" onclick={() => void handleCopy()}>
      {#if copied}
        <Check size={13} />
        <span>{t("common.copied")}</span>
      {:else}
        <Copy size={13} />
        <span>{t("export.copy")}</span>
      {/if}
    </button>
    <button type="button" class="sm primary export-action-btn" onclick={handleDownload}>
      <Download size={13} />
      <span>{format === "markdown" ? t("export.downloadMd") : t("export.downloadJson")}</span>
    </button>
  </div>
</div>

<style>
  .export-popover {
    position: absolute;
    top: calc(100% + 6px);
    right: 0;
    width: 268px;
    max-width: calc(100vw - 24px);
    padding: 12px;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-md);
    z-index: 40;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .export-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .export-title {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .export-stats {
    font-size: 11px;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .export-field {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .export-label {
    font-size: 11px;
    color: var(--text-muted);
  }

  .export-segmented {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .export-segmented button {
    font-size: 11.5px;
    padding: 4px 6px;
    justify-content: center;
  }

  .export-checkbox {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 12px;
    color: var(--text-secondary);
    cursor: pointer;
    user-select: none;
  }

  .export-checkbox input {
    margin: 0;
  }

  .export-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
    padding-top: 2px;
  }

  .export-action-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
</style>
