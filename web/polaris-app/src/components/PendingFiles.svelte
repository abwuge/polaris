<script lang="ts">
  import { FileText, X } from "@lucide/svelte";
  import { decodedBase64Bytes } from "../lib/clipboard-images.svelte";
  import { t } from "../lib/i18n";
  import type { UserFileAttachment } from "../lib/protocol/generated";

  let {
    files,
    remove,
    disabled = false,
  }: {
    files: UserFileAttachment[];
    remove?: (index: number) => void;
    disabled?: boolean;
  } = $props();

  function formatSize(bytes: number): string {
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
    return `${bytes} B`;
  }
</script>

{#if files.length}
  <div class="pending-files" aria-label={t("files.pendingLabel")}>
    {#each files as file, index (`${file.name}:${index}`)}
      <div class="file-chip">
        <FileText size={13} class="file-icon" aria-hidden="true" />
        <span class="file-name" title={file.name}>{file.name}</span>
        <span class="file-size tabular">{formatSize(decodedBase64Bytes(file.data))}</span>
        {#if remove}
          <button
            type="button"
            class="remove-file"
            aria-label={t("files.remove", { name: file.name })}
            {disabled}
            onclick={() => remove?.(index)}
          >
            <X size={12} />
          </button>
        {/if}
      </div>
    {/each}
  </div>
{/if}

<style>
  .pending-files {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-top: 8px;
  }

  .file-chip {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 240px;
    padding: 4px 8px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border);
    color: var(--text-primary);
    font-size: 12px;
    line-height: 1.3;
  }

  .file-chip :global(.file-icon) {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .file-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }

  .file-size {
    color: var(--text-muted);
    font-size: 11px;
    flex-shrink: 0;
  }

  .remove-file {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    padding: 0;
    margin-right: -2px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--text-muted);
    cursor: pointer;
    flex-shrink: 0;
  }

  .remove-file:hover:not(:disabled) {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .remove-file:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
</style>
