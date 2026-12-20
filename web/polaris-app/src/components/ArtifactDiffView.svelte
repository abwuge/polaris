<script lang="ts">
  import { Check, Copy, WrapText, FoldVertical, UnfoldVertical, Braces } from "@lucide/svelte";
  import { SvelteSet } from "svelte/reactivity";
  import type { TaskArtifactEntry } from "../lib/artifact-workbench";
  import { isJsonArtifact } from "../lib/artifacts";
  import { t } from "../lib/i18n";
  import {
    buildDiffBlocks,
    computeLineDiff,
    formatUnifiedDiff,
    tryPrettyJsonPair,
  } from "../lib/text-diff";

  let {
    beforeEntry,
    afterEntry,
    beforeBytes,
    afterBytes,
    allVersions,
    onSelectBase,
  }: {
    beforeEntry: TaskArtifactEntry;
    afterEntry: TaskArtifactEntry;
    beforeBytes: Uint8Array;
    afterBytes: Uint8Array;
    allVersions: TaskArtifactEntry[];
    onSelectBase: (artifactId: string) => void;
  } = $props();

  const decoder = new TextDecoder("utf-8", { fatal: false });
  const isJson = $derived(isJsonArtifact(afterEntry.artifact));

  let formatJson = $state(true);
  let showAllLines = $state(false);
  let wordWrap = $state(false);
  let copied = $state(false);
  const expandedFolds = new SvelteSet<number>();

  const rawBefore = $derived(decoder.decode(beforeBytes));
  const rawAfter = $derived(decoder.decode(afterBytes));

  const prettyJsonPair = $derived(isJson ? tryPrettyJsonPair(rawBefore, rawAfter) : null);

  const effectiveBefore = $derived(
    isJson && formatJson && prettyJsonPair ? prettyJsonPair.before : rawBefore,
  );
  const effectiveAfter = $derived(
    isJson && formatJson && prettyJsonPair ? prettyJsonPair.after : rawAfter,
  );

  const diff = $derived(computeLineDiff(effectiveBefore, effectiveAfter));
  const blocks = $derived(
    showAllLines
      ? [{ type: "lines" as const, lines: diff.lines, startIndex: 0 }]
      : buildDiffBlocks(diff.lines, 3, expandedFolds),
  );

  const baseCandidates = $derived(
    allVersions.filter((item) => item.artifact.id !== afterEntry.artifact.id),
  );

  // Reset manual fold state when compared versions change
  let prevPairKey = "";
  $effect(() => {
    const key = `${beforeEntry.artifact.id}:${afterEntry.artifact.id}:${formatJson}`;
    if (key !== prevPairKey) {
      prevPairKey = key;
      expandedFolds.clear();
    }
  });

  function copyDiff() {
    if (!navigator.clipboard?.writeText) return;
    const text = formatUnifiedDiff(
      `${beforeEntry.artifact.name} (v${beforeEntry.version})`,
      `${afterEntry.artifact.name} (v${afterEntry.version})`,
      diff.lines,
    );
    void navigator.clipboard.writeText(text).then(() => {
      copied = true;
      window.setTimeout(() => {
        copied = false;
      }, 1400);
    });
  }
</script>

<div class="diff-shell" data-artifact-diff>
  <div class="diff-toolbar">
    <div class="diff-bar-left">
      <label class="base-picker">
        <span class="sr-only">{t("artifact.compareAgainst")}</span>
        <select
          aria-label={t("artifact.compareAgainst")}
          value={beforeEntry.artifact.id}
          onchange={(event) => onSelectBase((event.currentTarget as HTMLSelectElement).value)}
        >
          {#each baseCandidates as candidate (candidate.artifact.id)}
            <option value={candidate.artifact.id}>
              {t("artifact.versionBadge", { version: candidate.version })}
            </option>
          {/each}
        </select>
      </label>
      <span class="diff-arrow" aria-hidden="true">→</span>
      <span class="diff-target-pill tabular">
        {t("artifact.versionBadge", { version: afterEntry.version })}
      </span>
      <span class="diff-stats tabular" data-diff-stats>
        <span class="stat-add">+{diff.addedCount}</span>
        <span class="stat-del">−{diff.removedCount}</span>
      </span>
      {#if diff.truncated}
        <span class="diff-note">{t("artifact.diffTruncated", { limit: 6000 })}</span>
      {/if}
    </div>

    <div class="diff-bar-right">
      {#if isJson && prettyJsonPair}
        <button
          type="button"
          class="sm ghost diff-btn"
          class:active={formatJson}
          title={t("artifact.diffFormatJson")}
          aria-pressed={formatJson}
          onclick={() => (formatJson = !formatJson)}
        >
          <Braces size={13} />
          <span>JSON</span>
        </button>
      {/if}
      <button
        type="button"
        class="sm ghost diff-btn"
        class:active={showAllLines}
        title={showAllLines ? t("artifact.diffChangesOnly") : t("artifact.diffShowAll")}
        aria-label={showAllLines ? t("artifact.diffChangesOnly") : t("artifact.diffShowAll")}
        onclick={() => (showAllLines = !showAllLines)}
      >
        {#if showAllLines}
          <FoldVertical size={13} />
        {:else}
          <UnfoldVertical size={13} />
        {/if}
      </button>
      <button
        type="button"
        class="sm ghost diff-btn"
        class:active={wordWrap}
        title={t("artifact.diffWordWrap")}
        aria-label={t("artifact.diffWordWrap")}
        aria-pressed={wordWrap}
        onclick={() => (wordWrap = !wordWrap)}
      >
        <WrapText size={13} />
      </button>
      <button
        type="button"
        class="sm ghost diff-btn"
        title={copied ? t("artifact.diffCopied") : t("artifact.diffCopy")}
        aria-label={copied ? t("artifact.diffCopied") : t("artifact.diffCopy")}
        onclick={copyDiff}
      >
        {#if copied}
          <Check size={13} />
        {:else}
          <Copy size={13} />
        {/if}
      </button>
    </div>
  </div>

  {#if diff.identical}
    <div class="diff-identical" role="status">
      <p>{t("artifact.diffIdentical")}</p>
    </div>
  {:else}
    <div class="diff-scroll" class:wrapped={wordWrap}>
      <table class="diff-table">
        <tbody>
          {#each blocks as block (block.startIndex)}
            {#if block.type === "fold"}
              <tr class="diff-fold-row">
                <td colspan="4">
                  <button
                    type="button"
                    class="diff-fold-btn"
                    onclick={() => expandedFolds.add(block.startIndex)}
                  >
                    {t("artifact.diffExpandFold", { count: block.lines.length })}
                  </button>
                </td>
              </tr>
            {:else}
              {#each block.lines as line, offset (block.startIndex + offset)}
                <tr class={`diff-row diff-${line.kind}`}>
                  <td class="diff-ln tabular">{line.oldLine ?? ""}</td>
                  <td class="diff-ln tabular">{line.newLine ?? ""}</td>
                  <td class="diff-sign" aria-hidden="true">
                    {line.kind === "added" ? "+" : line.kind === "removed" ? "−" : ""}
                  </td>
                  <td class="diff-code">
                    {#if line.segments}
                      {#each line.segments as seg, sIdx (sIdx)}
                        {#if seg.kind === "insert"}
                          <mark class="seg-ins">{seg.text}</mark>
                        {:else if seg.kind === "delete"}
                          <mark class="seg-del">{seg.text}</mark>
                        {:else}
                          {seg.text}
                        {/if}
                      {/each}
                    {:else}
                      {line.text}
                    {/if}
                  </td>
                </tr>
              {/each}
            {/if}
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</div>

<style>
  .diff-shell {
    display: flex;
    flex-direction: column;
    width: 100%;
    height: 100%;
    min-height: 0;
    background: var(--bg-surface);
  }

  .diff-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-wrap: wrap;
    flex-shrink: 0;
  }

  .diff-bar-left,
  .diff-bar-right {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .base-picker select {
    height: 24px;
    padding: 0 22px 0 7px;
    font-size: 11.5px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .diff-arrow {
    color: var(--text-muted);
    font-size: 12px;
  }

  .diff-target-pill {
    font-size: 11.5px;
    font-weight: 600;
    padding: 2px 7px;
    border-radius: 6px;
    background: var(--bg-elevated);
    border: 1px solid var(--border);
    color: var(--text-primary);
  }

  .diff-stats {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 11.5px;
    font-weight: 600;
  }

  .stat-add {
    color: var(--status-ok, #22c55e);
  }

  .stat-del {
    color: var(--status-danger, #ef4444);
  }

  .diff-note {
    font-size: 11px;
    color: var(--text-muted);
  }

  .diff-btn {
    height: 24px;
    padding: 0 6px;
    font-size: 11.5px;
  }

  .diff-btn.active {
    background: var(--bg-surface);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .diff-identical {
    flex: 1;
    display: grid;
    place-items: center;
    padding: 24px;
    color: var(--text-muted);
    font-size: 13px;
  }

  .diff-scroll {
    flex: 1;
    min-height: 0;
    overflow: auto;
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    font-size: 12px;
    line-height: 1.55;
  }

  .diff-table {
    width: 100%;
    border-collapse: collapse;
  }

  .diff-ln {
    width: 1%;
    min-width: 34px;
    padding: 0 7px;
    text-align: right;
    color: var(--text-muted);
    user-select: none;
    border-right: 1px solid var(--border-subtle);
    vertical-align: top;
    font-size: 11px;
    opacity: 0.8;
  }

  .diff-sign {
    width: 18px;
    padding: 0 4px;
    text-align: center;
    user-select: none;
    vertical-align: top;
    font-weight: 650;
  }

  .diff-code {
    padding: 0 12px 0 4px;
    white-space: pre;
    color: var(--text-primary);
  }

  .diff-scroll.wrapped .diff-code {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .diff-added {
    background: color-mix(in srgb, #22c55e 14%, transparent);
  }

  .diff-added .diff-sign {
    color: #22c55e;
  }

  .diff-removed {
    background: color-mix(in srgb, #ef4444 14%, transparent);
  }

  .diff-removed .diff-sign {
    color: #ef4444;
  }

  .seg-ins {
    background: color-mix(in srgb, #22c55e 34%, transparent);
    color: inherit;
    border-radius: 2px;
    padding: 0 1px;
  }

  .seg-del {
    background: color-mix(in srgb, #ef4444 34%, transparent);
    color: inherit;
    border-radius: 2px;
    padding: 0 1px;
    text-decoration: line-through;
    text-decoration-color: color-mix(in srgb, currentColor 55%, transparent);
  }

  .diff-fold-row td {
    padding: 0;
    background: var(--bg-surface-2);
    border-top: 1px solid var(--border-subtle);
    border-bottom: 1px solid var(--border-subtle);
  }

  .diff-fold-btn {
    width: 100%;
    border: 0;
    background: transparent;
    color: var(--text-muted);
    font: inherit;
    font-size: 11.5px;
    padding: 4px 10px;
    cursor: pointer;
    text-align: left;
  }

  .diff-fold-btn:hover {
    color: var(--text-primary);
    background: var(--bg-elevated);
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
