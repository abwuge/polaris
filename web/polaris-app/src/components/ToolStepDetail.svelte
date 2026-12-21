<script lang="ts">
  import { getContext } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { Check, Copy, Link2, WrapText, X } from "@lucide/svelte";
  import type { ToolStepView } from "../lib/tool-steps";
  import {
    formatCommandTimeoutSummary,
    runExitLabel,
    parseDiffLines,
    toolKindLabel,
  } from "../lib/tool-steps";
  import {
    conversationTitleContext,
    followConversationLink,
    parseConversationTarget,
    resolveConversationLink,
    type ConversationTitleResolver,
  } from "../lib/conversation-link";
  import { formatShortTime } from "../lib/format";
  import { t } from "../lib/i18n";
  import EntityText from "./EntityText.svelte";

  const resolveConversationTitle = getContext<ConversationTitleResolver | undefined>(
    conversationTitleContext,
  );
  const desktop = typeof window !== "undefined" && Boolean(window.__POLARIS_BOOTSTRAP__);

  let {
    step,
    showHeader = false,
    stickToBottom = false,
    onclose,
  }: {
    step: ToolStepView;
    showHeader?: boolean;
    stickToBottom?: boolean;
    onclose?: () => void;
  } = $props();

  type CopyRegion =
    | "command"
    | "diff"
    | "stdout"
    | "stderr"
    | "tool-error"
    | "output"
    | "fallback";

  const copiedRegions = new SvelteSet<CopyRegion>();
  const copyTimers = new Map<CopyRegion, number>();

  let diffWrap = $state(true);
  let stdoutWrap = $state(true);
  let stderrWrap = $state(true);
  let outputWrap = $state(true);

  let stdoutViewport = $state<HTMLPreElement>();
  let stderrViewport = $state<HTMLPreElement>();

  const diffLines = $derived(step.tool?.diff ? parseDiffLines(step.tool.diff) : []);
  const hasDiffLineNumbers = $derived(
    diffLines.some((line) => line.oldLine != null || line.newLine != null),
  );
  const diffGutterDigits = $derived.by(() => {
    let max = 0;
    for (const line of diffLines) {
      if (line.oldLine && line.oldLine > max) max = line.oldLine;
      if (line.newLine && line.newLine > max) max = line.newLine;
    }
    return Math.max(2, String(max).length);
  });

  const targetConversation = $derived.by(() => {
    const parsed = parseConversationTarget(step.tool?.target);
    if (!parsed) return null;
    const link = resolveConversationLink(
      parsed.taskId,
      window.location,
      desktop,
      resolveConversationTitle,
    );
    if (!link) return null;
    return {
      ...parsed,
      ...link,
      tooltip: `${link.title} (${t("markdown.taskIdTooltip", { id: link.id })})`,
    };
  });

  $effect(() => {
    if (!stickToBottom) return;
    step.message.id;
    if (stdoutViewport) stdoutViewport.scrollTop = stdoutViewport.scrollHeight;
    if (stderrViewport) stderrViewport.scrollTop = stderrViewport.scrollHeight;
  });

  $effect(() => {
    return () => {
      for (const timer of copyTimers.values()) {
        window.clearTimeout(timer);
      }
      copyTimers.clear();
    };
  });

  async function copyRegion(region: CopyRegion, text: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
    copiedRegions.add(region);
    const prevTimer = copyTimers.get(region);
    if (prevTimer !== undefined) window.clearTimeout(prevTimer);
    const timer = window.setTimeout(() => {
      copiedRegions.delete(region);
      copyTimers.delete(region);
    }, 1200);
    copyTimers.set(region, timer);
  }
</script>

{#snippet wrapButton(wrapped: boolean, ontoggle: () => void, target: string)}
  <button
    type="button"
    class="detail-action-btn"
    class:active={wrapped}
    data-wrap-target={target}
    aria-pressed={wrapped}
    aria-label={t("tool.toggleWrap")}
    title={wrapped ? t("tool.wrapOn") : t("tool.wrapOff")}
    onclick={(event) => {
      event.stopPropagation();
      ontoggle();
    }}
  >
    <WrapText size={12.5} />
  </button>
{/snippet}

{#snippet copyButton(region: CopyRegion, text: string, copyLabel: string, copiedLabel: string)}
  {@const isCopied = copiedRegions.has(region)}
  <button
    type="button"
    class="copy-btn"
    class:copied={isCopied}
    data-copy-region={region}
    aria-label={isCopied ? copiedLabel : copyLabel}
    title={isCopied ? copiedLabel : copyLabel}
    onclick={(event) => {
      event.stopPropagation();
      void copyRegion(region, text);
    }}
  >
    {#if isCopied}
      <Check size={12.5} />
    {:else}
      <Copy size={12.5} />
    {/if}
  </button>
{/snippet}

<div class="step-detail">
  {#if showHeader}
    <div class="detail-head">
      <div class="detail-head-main">
        <span class="detail-intent" data-quote-content><EntityText text={step.intent} compact /></span>
        <span class="detail-meta tabular">
          {toolKindLabel(step.kind)} · {formatShortTime(step.message.timestamp)}{#if step.durationLabel} · {step.durationLabel}{/if}
        </span>
      </div>
      <div class="detail-head-right">
        {#if step.tool?.required}
          <span class="step-pill tone-info">{t("tool.requiredCheck")}</span>
        {/if}
        {#if step.tool?.exit_code !== undefined}
          <span class="step-pill tabular" class:tone-ok={!step.failed} class:tone-err={step.failed}>
            {runExitLabel(step.tool)}
          </span>
        {/if}
        {#if onclose}
          <button type="button" class="icon-close" title={t("tool.closeDetail")} aria-label={t("tool.closeDetail")} onclick={onclose}>
            <X size={13} />
          </button>
        {/if}
      </div>
    </div>
  {/if}

  {#if step.tool?.kind === "run"}
    <div class="code-box">
      {#if step.tool.command}
        <div class="code-bar">
          <div class="cmd-line" title={step.tool.command}>
            <span class="cmd-prompt">$</span>
            <code class="cmd-text" data-quote-content>{step.tool.command}</code>
          </div>
          {@render copyButton("command", step.tool.command, t("tool.copyCommand"), t("tool.copiedCommand"))}
        </div>
      {/if}

      {#if step.tool.timeout}
        <div class="timeout-notice">
          <strong>{formatCommandTimeoutSummary(step.tool.timeout)}</strong>
          {t("tool.timeoutSideEffectsHint")}
        </div>
      {/if}

      {#if step.tool.stdout || step.tool.stderr || step.tool.error}
        <div class="code-streams">
          {#if step.tool.stdout}
            <div class="stream-block" data-stream="stdout">
              <div class="stream-head">
                <span class="stream-label">stdout</span>
                <div class="stream-actions">
                  {@render wrapButton(stdoutWrap, () => (stdoutWrap = !stdoutWrap), "stdout")}
                  {@render copyButton("stdout", step.tool.stdout, t("tool.copyStdout"), t("tool.copiedStdout"))}
                </div>
              </div>
              <pre
                class="stream-out"
                class:is-nowrap={!stdoutWrap}
                data-quote-content
                bind:this={stdoutViewport}
              >{step.tool.stdout}</pre>
            </div>
          {/if}
          {#if step.tool.stderr}
            <div class="stream-err" data-stream="stderr">
              <div class="stream-err-head">
                <span class="stream-err-label">stderr</span>
                <div class="stream-actions">
                  {@render wrapButton(stderrWrap, () => (stderrWrap = !stderrWrap), "stderr")}
                  {@render copyButton("stderr", step.tool.stderr, t("tool.copyStderr"), t("tool.copiedStderr"))}
                </div>
              </div>
              <pre class:is-nowrap={!stderrWrap} data-quote-content bind:this={stderrViewport}>{step.tool.stderr}</pre>
            </div>
          {:else if step.tool.error}
            <div class="stream-err" data-stream="error">
              <div class="stream-err-head">
                <span class="stream-err-label">{t("tool.errorLabel")}</span>
                <div class="stream-actions">
                  {@render wrapButton(stderrWrap, () => (stderrWrap = !stderrWrap), "stderr")}
                  {@render copyButton("stderr", step.tool.error, t("tool.copyStderr"), t("tool.copiedStderr"))}
                </div>
              </div>
              <pre class:is-nowrap={!stderrWrap} data-quote-content bind:this={stderrViewport}>{step.tool.error}</pre>
            </div>
          {/if}
        </div>
      {:else if step.tool.timeout}
        <div class="code-empty">{t("tool.timeoutNoOutput")}</div>
      {:else}
        <div class="code-empty">{t("tool.noOutput")}</div>
      {/if}
    </div>
  {:else if step.tool}
    <div class="code-box">
      {#if step.tool.target || step.tool.lines_changed !== undefined || step.diffStats || step.tool.diff}
        <div class="code-bar">
          {#if targetConversation}
            <span class="target-path target-conv-wrap">
              {#if targetConversation.prefix}
                <span class="target-conv-prefix">{targetConversation.prefix}</span>
              {/if}
              <a
                class="conversation-link entity-chip entity-chip-conv entity-chip-compact target-conv-link"
                href={targetConversation.href}
                title={targetConversation.tooltip}
                data-conversation-id={targetConversation.id}
                onclick={(event) => followConversationLink(event, targetConversation.href)}
              >
                <Link2 size={11} aria-hidden="true" />
                <span>{targetConversation.title}</span>
              </a>
              {#if targetConversation.suffix}
                <span class="target-conv-suffix">{targetConversation.suffix}</span>
              {/if}
            </span>
          {:else}
            <span class="target-path" title={step.tool.target ?? ""}>
              {#if step.tool.target}
                <EntityText text={step.tool.target} compact />
              {:else}
                {toolKindLabel(step.kind)}
              {/if}
            </span>
          {/if}
          <div class="bar-right">
            {#if step.diffStats}
              <span class="diff-counts tabular">
                {#if step.diffStats.added > 0}
                  <span class="diff-count-add">+{step.diffStats.added}</span>
                {/if}
                {#if step.diffStats.removed > 0}
                  <span class="diff-count-del">-{step.diffStats.removed}</span>
                {/if}
              </span>
            {:else if step.tool.lines_changed !== undefined}
              <span class="step-pill tone-info tabular">{t("tool.linesChanged", { count: step.tool.lines_changed })}</span>
            {/if}
            {#if step.tool.diff}
              {@render wrapButton(diffWrap, () => (diffWrap = !diffWrap), "diff")}
              {@render copyButton("diff", step.tool.diff, t("tool.copyDiff"), t("tool.copiedDiff"))}
            {/if}
          </div>
        </div>
      {/if}
      {#if step.tool.error}
        <div class="code-streams">
          <div class="stream-err" data-stream="error">
            <div class="stream-err-head">
              <span class="stream-err-label">{t("tool.errorLabel")}</span>
              <div class="stream-actions">
                {@render wrapButton(stderrWrap, () => (stderrWrap = !stderrWrap), "stderr")}
                {@render copyButton("tool-error", step.tool.error, t("tool.copyStderr"), t("tool.copiedStderr"))}
              </div>
            </div>
            <pre class:is-nowrap={!stderrWrap} data-quote-content>{step.tool.error}</pre>
          </div>
        </div>
      {/if}
      {#if step.tool.diff}
        <div
          class="diff-view"
          class:is-nowrap={!diffWrap}
          class:has-gutter={hasDiffLineNumbers}
          style:--diff-ln-ch={diffGutterDigits}
          data-quote-content
        >
          <div class="diff-lines">
            {#each diffLines as line, idx (idx)}
              <div class="diff-line" data-kind={line.kind}>
                {#if hasDiffLineNumbers}
                  {#if line.kind === "hunk" || line.kind === "meta"}
                    <span class="diff-gutter diff-gutter-span" aria-hidden="true"></span>
                  {:else}
                    <span class="diff-gutter diff-ln-old tabular" aria-hidden="true">{line.oldLine ?? ""}</span>
                    <span class="diff-gutter diff-ln-new tabular" aria-hidden="true">{line.newLine ?? ""}</span>
                  {/if}
                {/if}
                <span class="diff-code">{line.text || " "}</span>
              </div>
            {/each}
          </div>
        </div>
      {:else if step.tool.output}
        <div class="code-streams">
          <div class="stream-block" data-stream="output">
            <div class="stream-head">
              <span class="stream-label">{t("tool.outputLabel")}</span>
              <div class="stream-actions">
                {@render wrapButton(outputWrap, () => (outputWrap = !outputWrap), "output")}
                {@render copyButton("output", step.tool.output, t("tool.copyOutput"), t("tool.copiedOutput"))}
              </div>
            </div>
            <pre class="stream-out" class:is-nowrap={!outputWrap} data-quote-content>{step.tool.output}</pre>
          </div>
        </div>
      {:else if !step.tool.error}
        <div class="code-empty">{t("tool.noOutput")}</div>
      {/if}
    </div>
  {:else}
    <div class="code-box">
      <div class="code-streams">
        <div class="stream-block" data-stream="fallback">
          <div class="stream-head">
            <span class="stream-label">{t("tool.outputLabel")}</span>
            <div class="stream-actions">
              {@render wrapButton(outputWrap, () => (outputWrap = !outputWrap), "output")}
              {@render copyButton("fallback", step.message.content, t("tool.copyOutput"), t("tool.copiedOutput"))}
            </div>
          </div>
          <pre class="stream-out" class:is-nowrap={!outputWrap} data-quote-content>{step.message.content}</pre>
        </div>
      </div>
    </div>
  {/if}
</div>

<style>
  .step-detail {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
  }

  .detail-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
    padding-bottom: 8px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .detail-head-main {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .detail-intent {
    font-size: 12.5px;
    font-weight: 550;
    color: var(--text-primary);
    line-height: 1.45;
    overflow-wrap: anywhere;
  }

  .detail-meta {
    font-size: 11px;
    color: var(--text-muted);
  }

  .detail-head-right {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .icon-close {
    width: 22px;
    height: 22px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--text-muted);
    display: grid;
    place-items: center;
    cursor: pointer;
    transition: background 0.14s ease, color 0.14s ease;
  }

  .icon-close:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .code-box {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-code);
    overflow: hidden;
    min-width: 0;
  }

  .code-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    min-width: 0;
  }

  .bar-right {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .cmd-line {
    display: flex;
    align-items: baseline;
    gap: 7px;
    min-width: 0;
    flex: 1;
  }

  .cmd-prompt {
    font-family: var(--font-mono);
    font-size: 12px;
    font-weight: 650;
    color: var(--status-running);
    flex-shrink: 0;
    user-select: none;
  }

  .cmd-text,
  .target-path {
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--text-primary);
    overflow-wrap: anywhere;
    white-space: pre-wrap;
    line-height: 1.48;
  }

  .target-conv-wrap {
    font-family: inherit;
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }

  .target-conv-prefix,
  .target-conv-suffix {
    color: var(--text-secondary);
    font-weight: 520;
  }

  .target-conv-link {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  .copy-btn,
  .detail-action-btn {
    display: inline-grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border: none;
    border-radius: 5px;
    padding: 0;
    background: transparent;
    color: var(--text-muted);
    cursor: pointer;
    flex-shrink: 0;
    transition: background 0.14s ease, color 0.14s ease;
  }

  .copy-btn:hover,
  .detail-action-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .detail-action-btn.active {
    color: var(--text-primary);
    background: color-mix(in srgb, var(--text-primary) 9%, transparent);
  }

  .copy-btn.copied,
  .copy-btn.copied:hover {
    color: var(--status-success);
  }

  .diff-counts {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    margin-right: 2px;
  }

  .diff-count-add {
    color: var(--status-success);
  }

  .diff-count-del {
    color: var(--status-danger);
  }

  .diff-view {
    max-height: 360px;
    overflow: auto;
    padding: 6px 0;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.54;
  }

  .diff-lines {
    width: 100%;
  }

  .diff-view.is-nowrap .diff-lines {
    min-width: 100%;
    width: max-content;
  }

  .diff-line {
    padding: 0 11px;
    color: var(--text-secondary);
  }

  .diff-code {
    display: block;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    min-width: 0;
  }

  .diff-view.is-nowrap .diff-code {
    white-space: pre;
    overflow-wrap: normal;
  }

  .diff-view.has-gutter .diff-line {
    display: grid;
    grid-template-columns:
      calc(var(--diff-ln-ch, 2) * 1ch + 14px)
      calc(var(--diff-ln-ch, 2) * 1ch + 14px)
      minmax(0, 1fr);
    padding: 0;
  }

  .diff-view.has-gutter .diff-code {
    padding: 0 11px;
  }

  .diff-gutter {
    user-select: none;
    -webkit-user-select: none;
    text-align: right;
    padding: 0 7px;
    font-size: 11px;
    color: var(--text-muted);
    opacity: 0.72;
    border-right: 1px solid color-mix(in srgb, var(--border-subtle) 65%, transparent);
    flex-shrink: 0;
  }

  .diff-gutter-span {
    grid-column: 1 / 3;
  }

  .diff-line[data-kind="hunk"] {
    margin: 2px 0;
    color: var(--status-running);
    background: color-mix(in srgb, var(--status-running) 8%, transparent);
    font-size: 11.5px;
  }

  .diff-view:not(.has-gutter) .diff-line[data-kind="hunk"] {
    padding: 2px 11px;
  }

  .diff-view.has-gutter .diff-line[data-kind="hunk"] .diff-code,
  .diff-view.has-gutter .diff-line[data-kind="hunk"] .diff-gutter {
    padding-top: 2px;
    padding-bottom: 2px;
  }

  .diff-line[data-kind="add"] {
    color: var(--status-success);
    background: color-mix(in srgb, var(--status-success) 11%, transparent);
  }

  .diff-line[data-kind="del"] {
    color: var(--status-danger);
    background: color-mix(in srgb, var(--status-danger) 11%, transparent);
  }

  .diff-line[data-kind="meta"] {
    color: var(--text-muted);
    font-style: italic;
  }

  .code-streams {
    padding: 7px 11px 9px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .stream-block {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }

  .stream-head,
  .stream-err-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 22px;
  }

  .stream-label {
    font-family: var(--font-mono);
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.02em;
    color: var(--text-muted);
    user-select: none;
  }

  .stream-actions {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }

  .stream-out {
    margin: 0;
    max-height: 280px;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.56;
    color: var(--text-secondary);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .stream-out.is-nowrap {
    white-space: pre;
    overflow-wrap: normal;
  }

  .stream-err {
    border-radius: 6px;
    padding: 5px 9px 7px;
    background: var(--status-danger-soft);
    border: 1px solid color-mix(in srgb, var(--status-danger) 24%, transparent);
    color: var(--status-danger);
  }

  .stream-err-head {
    margin-bottom: 2px;
  }

  .stream-err-label {
    font-family: var(--font-mono);
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.02em;
    opacity: 0.9;
    user-select: none;
  }

  .stream-err .copy-btn,
  .stream-err .detail-action-btn {
    color: color-mix(in srgb, var(--status-danger) 82%, transparent);
  }

  .stream-err .copy-btn:hover,
  .stream-err .detail-action-btn:hover {
    background: color-mix(in srgb, var(--status-danger) 14%, transparent);
    color: var(--status-danger);
  }

  .stream-err .detail-action-btn.active {
    background: color-mix(in srgb, var(--status-danger) 16%, transparent);
    color: var(--status-danger);
  }

  .stream-err .copy-btn.copied,
  .stream-err .copy-btn.copied:hover {
    color: var(--status-success);
  }

  .stream-err pre {
    margin: 0;
    max-height: 220px;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.52;
    color: var(--status-danger);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .stream-err pre.is-nowrap {
    white-space: pre;
    overflow-wrap: normal;
  }

  .code-empty {
    padding: 8px 11px;
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .timeout-notice {
    padding: 8px 11px;
    border-bottom: 1px solid var(--border-subtle);
    font-size: 12px;
    line-height: 1.45;
    color: var(--text-secondary);
  }

  .timeout-notice strong {
    display: block;
    color: var(--status-danger);
  }

  .step-pill {
    font-size: 11px;
    font-weight: 550;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    flex-shrink: 0;
  }

  .tone-ok {
    background: var(--status-success-soft);
    color: var(--status-success);
  }

  .tone-err {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .tone-info {
    background: var(--status-running-soft);
    color: var(--status-running);
  }
</style>
