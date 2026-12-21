<script lang="ts">
  import { getContext } from "svelte";
  import { Check, Copy, Link2, X } from "@lucide/svelte";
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

  let copied = $state(false);
  let copyTimer = 0;
  let stdoutViewport = $state<HTMLPreElement>();
  let stderrViewport = $state<HTMLPreElement>();

  const diffLines = $derived(step.tool?.diff ? parseDiffLines(step.tool.diff) : []);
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

  async function copyText(text: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
    copied = true;
    window.clearTimeout(copyTimer);
    copyTimer = window.setTimeout(() => {
      copied = false;
    }, 1200);
  }
</script>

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
          <button
            type="button"
            class="copy-btn"
            class:copied
            aria-label={copied ? t("tool.copiedCommand") : t("tool.copyCommand")}
            title={copied ? t("common.copied") : t("tool.copyCommand")}
            onclick={(event) => {
              event.stopPropagation();
              if (step.tool?.command) void copyText(step.tool.command);
            }}
          >
            {#if copied}
              <Check size={13} />
            {:else}
              <Copy size={13} />
            {/if}
          </button>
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
            <pre class="stream-out" data-quote-content bind:this={stdoutViewport}>{step.tool.stdout}</pre>
          {/if}
          {#if step.tool.stderr}
            <div class="stream-err">
              <div class="stream-err-label">stderr</div>
              <pre data-quote-content bind:this={stderrViewport}>{step.tool.stderr}</pre>
            </div>
          {:else if step.tool.error}
            <div class="stream-err">
              <pre data-quote-content bind:this={stderrViewport}>{step.tool.error}</pre>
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
      {#if step.tool.target || step.tool.lines_changed !== undefined || step.diffStats}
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
              <button
                type="button"
                class="copy-btn"
                class:copied
                aria-label={copied ? t("tool.copiedDiff") : t("tool.copyDiff")}
                title={copied ? t("common.copied") : t("tool.copyDiff")}
                onclick={(event) => {
                  event.stopPropagation();
                  if (step.tool?.diff) void copyText(step.tool.diff);
                }}
              >
                {#if copied}
                  <Check size={13} />
                {:else}
                  <Copy size={13} />
                {/if}
              </button>
            {/if}
          </div>
        </div>
      {/if}
      {#if step.tool.error}
        <div class="code-streams">
          <div class="stream-err">
            <pre data-quote-content>{step.tool.error}</pre>
          </div>
        </div>
      {/if}
      {#if step.tool.diff}
        <div class="diff-view" data-quote-content>
          {#each diffLines as line, idx (idx)}
            <div class="diff-line" data-kind={line.kind}>{line.text || " "}</div>
          {/each}
        </div>
      {:else if step.tool.output}
        <div class="code-streams">
          <pre class="stream-out" data-quote-content>{step.tool.output}</pre>
        </div>
      {:else if !step.tool.error}
        <div class="code-empty">{t("tool.noOutput")}</div>
      {/if}
    </div>
  {:else}
    <div class="code-box">
      <div class="code-streams">
        <pre class="stream-out" data-quote-content>{step.message.content}</pre>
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
    gap: 6px;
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

  .copy-btn {
    display: inline-grid;
    place-items: center;
    width: 24px;
    height: 24px;
    border: none;
    border-radius: 6px;
    padding: 0;
    background: transparent;
    color: var(--text-muted);
    cursor: pointer;
    flex-shrink: 0;
    transition: background 0.14s ease, color 0.14s ease;
  }

  .copy-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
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

  .diff-line {
    padding: 0 11px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    color: var(--text-secondary);
  }

  .diff-line[data-kind="hunk"] {
    padding: 2px 11px;
    margin: 2px 0;
    color: var(--status-running);
    background: color-mix(in srgb, var(--status-running) 8%, transparent);
    font-size: 11.5px;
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
    padding: 9px 11px;
    display: flex;
    flex-direction: column;
    gap: 8px;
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

  .stream-err {
    border-radius: 6px;
    padding: 7px 9px;
    background: var(--status-danger-soft);
    border: 1px solid color-mix(in srgb, var(--status-danger) 24%, transparent);
    color: var(--status-danger);
  }

  .stream-err-label {
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.02em;
    margin-bottom: 3px;
    opacity: 0.9;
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
