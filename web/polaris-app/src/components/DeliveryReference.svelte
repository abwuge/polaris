<script lang="ts">
  import { untrack } from "svelte";
  import { BrainCircuit, X } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import type { DeliveryReview } from "../lib/protocol/generated";
  import { t, type MessageKey } from "../lib/i18n";

  let { session, taskId, receipt, busy, onselect }: {
    session: Session;
    taskId: string;
    receipt: number | undefined;
    busy: boolean;
    onselect: () => void;
  } = $props();

  // Deliberately local to this conversation and receipt, not the saved draft.
  let note = $state.raw<DeliveryReview | null>(null);
  let choice = $state<"none" | "attached" | "expired">("none");
  const attached = $derived(choice === "attached");
  let loading = $state(false);
  let error = $state<MessageKey>();
  let requestId = 0;
  const panelId = $props.id();

  export function selection(): string | undefined {
    return attached ? note?.token : undefined;
  }

  // Never silently downgrade a draft that the reader chose to send with evidence.
  export function requiresChoice(): boolean {
    return choice === "expired" || (attached && receipt === undefined);
  }

  export function finishSubmission(accepted: boolean): void {
    ++requestId;
    loading = false;
    note = null;
    error = undefined;
    choice = accepted ? "none" : "expired";
    if (!accepted) void load();
  }

  function invalidate(): void {
    note = null;
    if (attached) choice = "expired";
  }

  async function load(token?: string): Promise<void> {
    if (receipt === undefined) return;
    const request = ++requestId;
    const engaged = Boolean(token || attached || note?.text || loading);
    loading = Boolean(token);
    error = undefined;
    try {
      const result = await session.request({
        type: "get_delivery_review", task_id: taskId, ...(token ? { token } : {}),
      });
      if (request !== requestId) return;
      const next = result.type === "delivery_review" && result.task_id === taskId ? result.review : null;
      if (!next?.token || (token && (token !== next.token || !next.text?.trim()))) {
        invalidate();
        if (engaged) error = "composer.reviewExpired";
      } else if (token) {
        // Only a correlated request made by the reader may disclose text.
        note = next;
      } else if (next.token !== note?.token) {
        invalidate();
        note = { token: next.token, component: next.component };
        if (engaged) error = "composer.reviewExpired";
      }
    } catch {
      if (request !== requestId) return;
      invalidate();
      if (engaged) error = "composer.reviewError";
    } finally {
      if (request === requestId) loading = false;
    }
  }

  // Subsequent edits can corroborate the same note. A new request or
  // disabled memory instead removes the record, never the user's draft.
  $effect(() => {
    const eligible = receipt !== undefined;
    untrack(() => {
      if (eligible) void load();
      else {
        invalidate();
        loading = false;
        error = undefined;
      }
    });
    return () => { ++requestId; };
  });

  // Usage writes also emit memory_changed. Don't poll or refetch hidden text.
  $effect(() => {
    session.memoryRevision;
    untrack(() => {
      if (loading || note?.text || attached) void load();
    });
  });

  function collapse(): void {
    if (loading) {
      // A removed reference must not reopen when its pending text arrives.
      ++requestId;
      loading = false;
    }
    if (note) note = { token: note.token, component: note.component };
  }
</script>

{#if note || error || choice === "expired"}
  <div class="delivery-reference">
    {#if note}
      <div class="reference-bar">
        <button type="button" class="sm ghost" disabled={busy || loading}
          aria-expanded={Boolean(note.text)} aria-controls={note.text ? panelId : undefined}
          onclick={() => note?.text ? collapse() : void load(note?.token)}>
          <BrainCircuit size={14} />
          {loading ? t("common.loading") : t(attached ? "composer.attachedReference" : "composer.review")}
        </button>
        {#if attached}
          <button type="button" class="icon-btn" disabled={busy}
            aria-label={t("composer.removeReference")} title={t("composer.removeReference")}
            onclick={() => { choice = "none"; collapse(); }}>
            <X size={14} />
          </button>
        {/if}
      </div>
      {#if note.text}
        <div class="reference-panel" id={panelId}>
          <strong title={note.component}>{note.component}</strong>
          <blockquote>{note.text}</blockquote>
          <div class="reference-actions">
            <span>{t("composer.reviewHint")}</span>
            {#if !attached}
              <button type="button" class="sm" disabled={busy}
                onclick={() => { choice = "attached"; collapse(); onselect(); }}>
                {t("composer.attachReference")}
              </button>
            {/if}
          </div>
        </div>
      {/if}
    {/if}
    {#if choice === "expired"}
      <div class="reference-bar">
        <span role="status">{t("composer.reviewInterrupted")}</span>
        <button type="button" class="sm ghost" disabled={busy}
          onclick={() => { choice = "none"; error = undefined; collapse(); }}>
          {t("composer.removeReference")}
        </button>
      </div>
    {:else if error}
      <span role="status">{t(error)}</span>
    {/if}
  </div>
{/if}

<style>
  .delivery-reference {
    color: var(--text-secondary);
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .reference-bar, .reference-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    flex-wrap: wrap;
  }
  .reference-bar button {
    color: inherit;
    min-height: 28px;
  }
  .reference-panel {
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
  }
  strong {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  blockquote {
    margin: 6px 0;
    padding-inline-start: 8px;
    border-inline-start: 2px solid var(--border-strong);
    white-space: pre-wrap;
    color: var(--text-primary);
    max-height: min(7em, 16vh);
    overflow: auto;
  }
  .reference-actions span {
    flex: 1 1 200px;
  }
</style>
