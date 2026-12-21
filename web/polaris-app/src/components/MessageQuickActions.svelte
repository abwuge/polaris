<script lang="ts">
  import { Check, Copy, Pencil, Quote, SquarePlus } from "@lucide/svelte";
  import { t } from "../lib/i18n";

  let {
    text,
    busy = false,
    oncopy,
    onquote,
    onedit,
    onnewtask,
  }: {
    text: string;
    busy?: boolean;
    oncopy: (text: string) => Promise<boolean> | boolean | void;
    onquote: () => void;
    onedit?: () => void;
    onnewtask?: () => void;
  } = $props();

  let copied = $state(false);
  let copiedTimer: number | null = null;

  $effect(() => {
    return () => {
      if (copiedTimer !== null) {
        window.clearTimeout(copiedTimer);
        copiedTimer = null;
      }
    };
  });

  async function handleCopy(): Promise<void> {
    const result = await oncopy(text);
    if (result === false) return;
    copied = true;
    if (copiedTimer !== null) window.clearTimeout(copiedTimer);
    copiedTimer = window.setTimeout(() => {
      copied = false;
      copiedTimer = null;
    }, 1400);
  }
</script>

<div
  class="msg-quick-actions"
  class:is-copied={copied}
  role="toolbar"
  aria-label={t("chat.messageActions")}
>
  <button
    type="button"
    class="msg-quick-btn"
    class:is-copied={copied}
    aria-label={copied ? t("code.copied") : t("chat.copyMessage")}
    title={copied ? t("code.copied") : t("chat.copyMessage")}
    onclick={() => void handleCopy()}
  >
    {#if copied}
      <Check size={12} />
      <span>{t("code.copied")}</span>
    {:else}
      <Copy size={12} />
      <span>{t("chat.copy")}</span>
    {/if}
  </button>
  <button
    type="button"
    class="msg-quick-btn"
    disabled={busy}
    aria-label={t("chat.quoteReply")}
    title={t("chat.quoteReply")}
    onclick={onquote}
  >
    <Quote size={12} />
    <span>{t("chat.quote")}</span>
  </button>
  {#if onedit}
    <button
      type="button"
      class="msg-quick-btn"
      disabled={busy}
      aria-label={t("chat.editInComposer")}
      title={t("chat.editInComposer")}
      onclick={onedit}
    >
      <Pencil size={12} />
      <span>{t("chat.edit")}</span>
    </button>
  {/if}
  {#if onnewtask}
    <button
      type="button"
      class="msg-quick-btn"
      aria-label={t("chat.newTaskFromMessage")}
      title={t("chat.newTaskFromMessage")}
      onclick={onnewtask}
    >
      <SquarePlus size={12} />
      <span>{t("chat.newTaskShort")}</span>
    </button>
  {/if}
</div>

<style>
  .msg-quick-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin-top: 2px;
    opacity: 0;
    transition: opacity 0.14s ease;
    user-select: none;
    -webkit-user-select: none;
  }

  :global(.msg:hover) .msg-quick-actions,
  :global(.msg:focus-within) .msg-quick-actions,
  .msg-quick-actions.is-copied {
    opacity: 1;
  }

  @media (hover: none), (max-width: 720px) {
    .msg-quick-actions {
      opacity: 1;
    }
  }

  .msg-quick-btn {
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

  .msg-quick-btn:hover:not(:disabled),
  .msg-quick-btn:focus-visible:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .msg-quick-btn:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  .msg-quick-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .msg-quick-btn.is-copied {
    color: var(--status-success);
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 32%, transparent);
  }
</style>
