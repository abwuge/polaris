<script lang="ts">
  import { tick } from "svelte";
  import {
    Braces,
    ChevronDown,
    ChevronUp,
    Search,
    WrapText,
    X,
  } from "@lucide/svelte";
  import type { ArtifactRef } from "../lib/protocol/generated";
  import {
    decodeArtifactText,
    formatArtifactSize,
    isJsonArtifact,
    tryPrettyJson,
  } from "../lib/artifacts";
  import { protectComposition } from "../lib/composition";
  import { t } from "../lib/i18n";
  import { normalizeLineEndings } from "../lib/text-diff";

  const MAX_DISPLAY_BYTES = 512 * 1024;
  const MAX_DISPLAY_LINES = 8000;
  const MAX_SEARCH_MATCHES = 5000;

  interface LineMatchSpan {
    start: number;
    end: number;
    matchIndex: number;
  }

  interface TextSegment {
    text: string;
    matchIndex: number | null;
  }

  let {
    artifact,
    bytes,
    formatJson = $bindable(true),
  }: {
    artifact: ArtifactRef;
    bytes: Uint8Array;
    formatJson?: boolean;
  } = $props();

  let wordWrap = $state(false);
  let findOpen = $state(false);
  let findQuery = $state("");
  let activeMatchIndex = $state(0);

  let findInput = $state<HTMLInputElement>();
  let scrollEl = $state<HTMLDivElement>();

  const truncatedByBytes = $derived(bytes.byteLength > MAX_DISPLAY_BYTES);
  const decodedRaw = $derived(
    decodeArtifactText(truncatedByBytes ? bytes.subarray(0, MAX_DISPLAY_BYTES) : bytes),
  );
  const isJson = $derived(isJsonArtifact(artifact));
  const prettyJson = $derived(isJson && !truncatedByBytes ? tryPrettyJson(decodedRaw) : null);

  const effectiveText = $derived(
    isJson && formatJson && prettyJson !== null ? prettyJson : decodedRaw,
  );

  const allLines = $derived.by(() => {
    const normalized = normalizeLineEndings(effectiveText);
    return normalized === "" ? [""] : normalized.split("\n");
  });

  const truncatedByLines = $derived(allLines.length > MAX_DISPLAY_LINES);
  const displayLines = $derived(
    truncatedByLines ? allLines.slice(0, MAX_DISPLAY_LINES) : allLines,
  );

  const searchResult = $derived.by(() => {
    const needle = findQuery.toLowerCase();
    const byLine = new Map<number, LineMatchSpan[]>();
    const flat: Array<{ lineIndex: number; matchIndex: number }> = [];
    if (!needle) {
      return { byLine, flat };
    }

    const needleLen = needle.length;
    let matchIndex = 0;

    for (let lineIndex = 0; lineIndex < displayLines.length; lineIndex++) {
      if (matchIndex >= MAX_SEARCH_MATCHES) break;
      const lower = displayLines[lineIndex].toLowerCase();
      let pos = 0;
      let lineSpans: LineMatchSpan[] | null = null;
      while (pos <= lower.length - needleLen && matchIndex < MAX_SEARCH_MATCHES) {
        const hit = lower.indexOf(needle, pos);
        if (hit === -1) break;
        if (!lineSpans) lineSpans = [];
        lineSpans.push({ start: hit, end: hit + needleLen, matchIndex });
        flat.push({ lineIndex, matchIndex });
        matchIndex += 1;
        pos = hit + needleLen;
      }
      if (lineSpans) byLine.set(lineIndex, lineSpans);
    }

    return { byLine, flat };
  });

  const totalMatches = $derived(searchResult.flat.length);
  const activeMatchLine = $derived(
    totalMatches > 0 ? (searchResult.flat[activeMatchIndex]?.lineIndex ?? -1) : -1,
  );
  const counterLabel = $derived(
    !findQuery ? "" : totalMatches > 0 ? `${activeMatchIndex + 1}/${totalMatches}` : "0/0",
  );

  // Reset search position when artifact changes
  let prevArtifactId = "";
  $effect(() => {
    const id = artifact.id;
    if (id !== prevArtifactId) {
      prevArtifactId = id;
      activeMatchIndex = 0;
    }
  });

  // Reset active match index when query or displayed text changes
  let prevSearchKey = "";
  $effect(() => {
    const key = `${artifact.id}:${formatJson}:${findQuery}`;
    if (key !== prevSearchKey) {
      prevSearchKey = key;
      activeMatchIndex = 0;
    }
  });

  // Scroll the active match into view whenever selection or results update
  $effect(() => {
    if (totalMatches === 0) return;
    const idx = activeMatchIndex;
    void tick().then(() => {
      const target = scrollEl?.querySelector<HTMLElement>(`mark[data-source-match="${idx}"]`);
      target?.scrollIntoView({ block: "nearest", inline: "nearest" });
    });
  });

  function openFind() {
    findOpen = true;
    void tick().then(() => {
      findInput?.focus();
      findInput?.select();
    });
  }

  function closeFind() {
    findQuery = "";
    activeMatchIndex = 0;
    findOpen = false;
  }

  function stepMatch(delta: number) {
    if (totalMatches === 0) return;
    activeMatchIndex = (activeMatchIndex + delta + totalMatches) % totalMatches;
  }

  function handleFindKeydown(event: KeyboardEvent) {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeFind();
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      stepMatch(event.shiftKey ? -1 : 1);
    }
  }

  function handleShellKeydown(event: KeyboardEvent) {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "f") {
      event.preventDefault();
      openFind();
    }
  }

  function splitLineSegments(line: string, spans: LineMatchSpan[] | undefined): TextSegment[] {
    if (!spans || spans.length === 0) {
      return [{ text: line, matchIndex: null }];
    }
    const out: TextSegment[] = [];
    let cursor = 0;
    for (const span of spans) {
      if (span.start > cursor) {
        out.push({ text: line.slice(cursor, span.start), matchIndex: null });
      }
      out.push({ text: line.slice(span.start, span.end), matchIndex: span.matchIndex });
      cursor = span.end;
    }
    if (cursor < line.length) {
      out.push({ text: line.slice(cursor), matchIndex: null });
    }
    return out;
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  class="source-shell"
  data-artifact-source
  role="region"
  aria-label={artifact.name}
  onkeydown={handleShellKeydown}
>
  <div class="source-toolbar">
    <div class="source-bar-left">
      <span class="source-meta tabular" data-source-line-count>
        {t("artifact.sourceLineCount", { count: allLines.length })}
      </span>
      {#if truncatedByBytes}
        <span class="source-note" data-source-truncated>
          {t("artifact.sourceTruncatedSize", { limit: formatArtifactSize(MAX_DISPLAY_BYTES) })}
        </span>
      {:else if truncatedByLines}
        <span class="source-note" data-source-truncated>
          {t("artifact.sourceTruncatedLines", { limit: MAX_DISPLAY_LINES, total: allLines.length })}
        </span>
      {/if}
    </div>

    <div class="source-bar-right">
      {#if isJson && prettyJson !== null}
        <button
          type="button"
          class="sm ghost source-btn"
          class:active={formatJson}
          aria-pressed={formatJson}
          title={formatJson ? t("artifact.sourceRawJson") : t("artifact.sourceFormatJson")}
          data-source-json-toggle
          onclick={() => (formatJson = !formatJson)}
        >
          <Braces size={13} />
          <span>{formatJson ? t("artifact.sourceFormatJson") : t("artifact.sourceRawJson")}</span>
        </button>
      {/if}
      <button
        type="button"
        class="sm ghost source-btn"
        class:active={wordWrap}
        aria-pressed={wordWrap}
        aria-label={t("artifact.diffWordWrap")}
        title={t("artifact.diffWordWrap")}
        data-source-wrap-toggle
        onclick={() => (wordWrap = !wordWrap)}
      >
        <WrapText size={13} />
      </button>
      <button
        type="button"
        class="sm ghost source-btn"
        class:active={findOpen}
        aria-pressed={findOpen}
        aria-label={t("artifact.sourceFind")}
        title={t("artifact.sourceFind")}
        data-source-find-toggle
        onclick={() => (findOpen ? closeFind() : openFind())}
      >
        <Search size={13} />
      </button>
    </div>
  </div>

  {#if findOpen}
    <div class="source-find-bar" role="search" aria-label={t("artifact.sourceFind")} data-source-find-bar>
      <div class="source-find-input-wrap">
        <Search size={12} />
        <input
          bind:this={findInput}
          bind:value={findQuery}
          use:protectComposition
          type="search"
          class="source-find-input"
          placeholder={t("artifact.sourceFindPlaceholder")}
          aria-label={t("artifact.sourceFindPlaceholder")}
          autocomplete="off"
          spellcheck="false"
          onkeydown={handleFindKeydown}
        />
        {#if counterLabel}
          <span
            class="source-find-count tabular"
            class:empty={totalMatches === 0}
            aria-live="polite"
            data-source-find-count
          >
            {counterLabel}
          </span>
        {/if}
      </div>
      <div class="source-find-actions">
        <button
          type="button"
          class="icon-btn source-find-btn"
          disabled={totalMatches === 0}
          aria-label={t("artifact.sourceFindPrev")}
          title={`${t("artifact.sourceFindPrev")} (Shift+Enter)`}
          onclick={() => stepMatch(-1)}
        >
          <ChevronUp size={14} />
        </button>
        <button
          type="button"
          class="icon-btn source-find-btn"
          disabled={totalMatches === 0}
          aria-label={t("artifact.sourceFindNext")}
          title={`${t("artifact.sourceFindNext")} (Enter)`}
          onclick={() => stepMatch(1)}
        >
          <ChevronDown size={14} />
        </button>
        <button
          type="button"
          class="icon-btn source-find-btn"
          aria-label={t("artifact.sourceFindClose")}
          title={`${t("artifact.sourceFindClose")} (Esc)`}
          onclick={closeFind}
        >
          <X size={14} />
        </button>
      </div>
    </div>
  {/if}

  <div class="source-scroll" class:wrapped={wordWrap} bind:this={scrollEl}>
    <table class="source-table">
      <tbody>
        {#each displayLines as line, lineIndex (lineIndex)}
          {@const spans = searchResult.byLine.get(lineIndex)}
          <tr class="source-row" class:active-line={lineIndex === activeMatchLine}>
            <td class="source-ln tabular" aria-hidden="true">{lineIndex + 1}</td>
            <td class="source-code">
              {#if spans}
                {#each splitLineSegments(line, spans) as seg, segIdx (segIdx)}
                  {#if seg.matchIndex !== null}
                    <mark
                      class="src-hit"
                      class:active={seg.matchIndex === activeMatchIndex}
                      data-source-match={seg.matchIndex}
                    >{seg.text}</mark>
                  {:else}
                    {seg.text}
                  {/if}
                {/each}
              {:else}
                {line || " "}
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</div>

<style>
  .source-shell {
    display: flex;
    flex-direction: column;
    width: 100%;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-surface);
  }

  .source-toolbar {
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

  .source-bar-left,
  .source-bar-right {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    min-width: 0;
  }

  .source-meta {
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .source-note {
    font-size: 11px;
    padding: 1px 6px;
    border-radius: 5px;
    background: var(--bg-elevated);
    border: 1px solid var(--border);
    color: var(--text-secondary);
  }

  .source-btn {
    height: 24px;
    padding: 0 7px;
    gap: 4px;
    font-size: 11.5px;
  }

  .source-btn.active {
    background: var(--bg-surface);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .source-find-bar {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    flex-wrap: wrap;
    flex-shrink: 0;
  }

  .source-find-input-wrap {
    flex: 1 1 160px;
    min-width: 120px;
    display: flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 8px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--bg-input, var(--bg-surface));
    color: var(--text-muted);
  }

  .source-find-input-wrap:focus-within {
    border-color: var(--text-secondary);
  }

  .source-find-input {
    flex: 1;
    min-width: 0;
    border: 0;
    background: transparent;
    color: var(--text-primary);
    font-size: 12px;
    padding: 0;
    height: 100%;
    outline: none;
  }

  .source-find-input::-webkit-search-cancel-button {
    -webkit-appearance: none;
  }

  .source-find-count {
    font-size: 11px;
    color: var(--text-secondary);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .source-find-count.empty {
    color: var(--status-danger);
  }

  .source-find-actions {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }

  .source-find-btn {
    width: 24px;
    height: 24px;
    padding: 0;
  }

  .source-scroll {
    flex: 1;
    min-height: 0;
    overflow: auto;
    font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    font-size: 12px;
    line-height: 1.55;
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .source-table {
    width: 100%;
    border-collapse: collapse;
  }

  .source-row.active-line {
    background: var(--bg-surface-2);
  }

  .source-ln {
    width: 1%;
    min-width: 38px;
    padding: 0 10px 0 8px;
    text-align: right;
    color: var(--text-muted);
    user-select: none;
    border-right: 1px solid var(--border-subtle);
    vertical-align: top;
    font-size: 11px;
    opacity: 0.78;
    background: var(--bg-surface);
  }

  .source-row.active-line .source-ln {
    background: var(--bg-surface-2);
    color: var(--text-primary);
    opacity: 1;
  }

  .source-code {
    padding: 0 12px;
    white-space: pre;
    vertical-align: top;
    tab-size: 2;
  }

  .source-scroll.wrapped .source-code {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .src-hit {
    background: color-mix(in srgb, var(--text-primary) 16%, transparent);
    color: inherit;
    border-radius: 2px;
    padding: 0 1px;
  }

  .src-hit.active {
    background: var(--text-primary);
    color: var(--bg-surface);
    outline: 1px solid var(--text-primary);
  }
</style>
