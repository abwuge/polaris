<script lang="ts">
  import { Terminal, ChevronDown, Copy, Check, Reply } from "@lucide/svelte";
  import type { ChatMessage, ChatQuoteSource } from "../lib/protocol/generated";
  import { toolSummaryLine } from "../lib/chat";
  import { formatShortTime } from "../lib/format";

  let {
    messages,
    copiedId = "",
    busy = false,
    oncopy,
    onquote,
  }: {
    messages: ChatMessage[];
    copiedId?: string;
    busy?: boolean;
    oncopy: (id: string, text: string) => void;
    onquote: (button: HTMLButtonElement, source: ChatQuoteSource, text: string) => void;
  } = $props();

  const single = $derived(messages.length === 1 ? messages[0] : null);
  const latest = $derived(messages.at(-1)!);
</script>

<div class="tool-group-row">
  {#if single}
    <article
      class="msg is-tool single-tool"
      id={`chat-message-${single.id}`}
      tabindex="-1"
    >
      <details class="tool-card">
        <summary class="tool-card-head">
          <span class="tool-card-left">
            <span class="tool-badge"><Terminal size={12} /></span>
            <span class="tool-card-title" data-quote-content>
              {toolSummaryLine(single.content)}
            </span>
          </span>
          <span class="tool-card-right">
            <time class="tool-time tabular" datetime={single.timestamp}>
              {formatShortTime(single.timestamp)}
            </time>
            <span class="tool-card-chevron"><ChevronDown size={14} /></span>
          </span>
        </summary>
        <div class="tool-card-body">
          <div class="tool-step-actions">
            <button
              type="button"
              class="sm ghost"
              onclick={() => oncopy(single.id, single.content)}
            >
              {#if copiedId === single.id}
                <Check size={12} /> 已复制
              {:else}
                <Copy size={12} /> 复制
              {/if}
            </button>
            <button
              type="button"
              class="sm ghost"
              disabled={busy}
              onmousedown={(event) => event.preventDefault()}
              onclick={(event) =>
                onquote(
                  event.currentTarget,
                  { type: "message", message_id: single.id },
                  single.content,
                )}
            >
              <Reply size={12} /> 回复
            </button>
          </div>
          <pre data-quote-content>{single.content}</pre>
        </div>
      </details>
    </article>
  {:else}
    <details class="tool-card multi-tool">
      <summary class="tool-card-head">
        <span class="tool-card-left">
          <span class="tool-badge"><Terminal size={12} /></span>
          <span class="tool-count-pill tabular">{messages.length} 步</span>
          <span class="tool-card-title">{toolSummaryLine(latest.content)}</span>
        </span>
        <span class="tool-card-right">
          <time class="tool-time tabular" datetime={latest.timestamp}>
            {formatShortTime(latest.timestamp)}
          </time>
          <span class="tool-card-chevron"><ChevronDown size={14} /></span>
        </span>
      </summary>
      <div class="tool-steps-list">
        {#each messages as step, idx (step.id)}
          <article
            class="msg is-tool tool-step-item"
            id={`chat-message-${step.id}`}
            tabindex="-1"
          >
            <details class="tool-step-detail">
              <summary class="tool-step-head">
                <span class="tool-step-index tabular">{idx + 1}.</span>
                <span class="tool-card-title" data-quote-content>
                  {toolSummaryLine(step.content)}
                </span>
                <time class="tool-time tabular" datetime={step.timestamp}>
                  {formatShortTime(step.timestamp)}
                </time>
                <span class="tool-card-chevron"><ChevronDown size={13} /></span>
              </summary>
              <div class="tool-card-body">
                <div class="tool-step-actions">
                  <button
                    type="button"
                    class="sm ghost"
                    onclick={() => oncopy(step.id, step.content)}
                  >
                    {#if copiedId === step.id}
                      <Check size={12} /> 已复制
                    {:else}
                      <Copy size={12} /> 复制
                    {/if}
                  </button>
                  <button
                    type="button"
                    class="sm ghost"
                    disabled={busy}
                    onmousedown={(event) => event.preventDefault()}
                    onclick={(event) =>
                      onquote(
                        event.currentTarget,
                        { type: "message", message_id: step.id },
                        step.content,
                      )}
                  >
                    <Reply size={12} /> 回复
                  </button>
                </div>
                <pre data-quote-content>{step.content}</pre>
              </div>
            </details>
          </article>
        {/each}
      </div>
    </details>
  {/if}
</div>

<style>
  .tool-group-row {
    padding: 3px 24px 3px 70px;
    max-width: 930px;
  }

  .msg.is-tool {
    margin: 0;
    min-width: 0;
  }

  .tool-card {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    overflow: hidden;
  }

  .tool-card-head {
    list-style: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 7px 11px;
    cursor: pointer;
    user-select: none;
    color: var(--text-secondary);
    transition: background 0.14s ease, color 0.14s ease;
  }

  .tool-card-head::-webkit-details-marker,
  .tool-step-head::-webkit-details-marker {
    display: none;
  }

  .tool-card-head:hover,
  .tool-step-head:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .tool-card-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    flex: 1;
  }

  .tool-card-right {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .tool-badge {
    width: 20px;
    height: 20px;
    border-radius: 5px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--bg-surface-2);
    color: var(--text-muted);
  }

  .tool-count-pill {
    font-size: 11px;
    font-weight: 550;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .tool-card-title {
    font-family: var(--font-mono);
    font-size: 12px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    flex: 1;
    min-width: 0;
  }

  .tool-time {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .tool-card-chevron {
    display: flex;
    flex-shrink: 0;
    color: var(--text-muted);
    transition: transform 0.16s ease;
  }

  .tool-card[open] > .tool-card-head .tool-card-chevron,
  .tool-step-detail[open] > .tool-step-head .tool-card-chevron {
    transform: rotate(180deg);
  }

  .tool-steps-list {
    border-top: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
  }

  .tool-step-item + .tool-step-item {
    border-top: 1px solid var(--border-subtle);
  }

  .tool-step-head {
    list-style: none;
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 6px 11px;
    cursor: pointer;
    user-select: none;
    color: var(--text-secondary);
  }

  .tool-step-index {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .tool-card-body {
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-code);
    padding: 8px 12px 10px;
  }

  .tool-step-actions {
    display: flex;
    justify-content: flex-end;
    gap: 4px;
    margin-bottom: 6px;
  }

  .tool-card-body pre {
    max-height: 300px;
    overflow-y: auto;
    font-size: 12px;
    line-height: 1.58;
  }

  @media (max-width: 600px) {
    .tool-group-row {
      padding: 3px 12px 3px 12px;
    }
  }
</style>
