<script lang="ts">
  import { BellRing, Sparkles, X } from "@lucide/svelte";
  import type { AutonomousItem } from "../lib/protocol/generated";
  import { t, taskStatusLabel } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";

  let { session }: { session: Session } = $props();

  const alert = $derived(session.autonomousAlert);
  const taskAlert = $derived(session.taskCompletionAlert);

  function kindLabel(kind: AutonomousItem["kind"] | undefined, alertKind: "arrival" | "catchup"): string {
    if (alertKind === "catchup") return t("autonomous.alert.catchupBadge");
    switch (kind) {
      case "ask":
        return t("autonomous.kind.ask");
      case "preview":
        return t("autonomous.kind.preview");
      case "done":
        return t("autonomous.kind.done");
      case "topic":
        return t("autonomous.kind.topic");
      default:
        return t("autonomous.title");
    }
  }
</script>

{#if alert || taskAlert}
  <div class="alert-stack">
    {#if taskAlert}
      <aside
        class="autonomous-alert-host"
        role="status"
        aria-live="polite"
        aria-label={t("taskNotify.alert.regionLabel")}
        data-alert-kind="task_completed"
        data-task-status={taskAlert.status}
        onpointerenter={() => session.pauseTaskCompletionAlert(true)}
        onpointerleave={() => session.pauseTaskCompletionAlert(false)}
      >
        <div
          class="autonomous-alert-card task-alert-card"
          class:is-succeeded={taskAlert.status === "succeeded"}
          class:is-failed={taskAlert.status === "failed"}
          class:is-halted={taskAlert.status === "aborted" || taskAlert.status === "halted"}
        >
          <div class="alert-top">
            <div class="alert-head-left">
              <span
                class="status-dot"
                class:succeeded={taskAlert.status === "succeeded"}
                class:failed={taskAlert.status === "failed"}
                class:halted={taskAlert.status === "aborted" || taskAlert.status === "halted"}
                aria-hidden="true"
              ></span>
              <span class="task-alert-status">
                {t("session.notice.taskStatus", { status: taskStatusLabel(taskAlert.status) })}
              </span>
            </div>
            <button
              type="button"
              class="icon-btn alert-close"
              aria-label={t("common.close")}
              title={t("common.close")}
              onclick={() => session.dismissTaskCompletionAlert()}
            >
              <X size={14} />
            </button>
          </div>

          <strong class="alert-title">{taskAlert.title}</strong>

          {#if taskAlert.taskId}
            <div class="alert-actions">
              <button
                type="button"
                class="sm primary"
                onclick={() => session.openCompletedTask(taskAlert.taskId)}
              >
                {t("taskNotify.alert.open")}
              </button>
            </div>
          {/if}
        </div>
      </aside>
    {/if}

    {#if alert}
      <aside
        class="autonomous-alert-host"
        role="status"
        aria-live="polite"
        aria-label={t("autonomous.alert.regionLabel")}
        data-alert-kind={alert.kind}
      >
        <div class="autonomous-alert-card" class:is-catchup={alert.kind === "catchup"}>
          <div class="alert-top">
            <div class="alert-head-left">
              <span class="alert-icon" aria-hidden="true">
                {#if alert.kind === "catchup"}
                  <BellRing size={14} />
                {:else}
                  <Sparkles size={14} />
                {/if}
              </span>
              <span class="alert-pill" class:catchup={alert.kind === "catchup"}>
                {kindLabel(alert.itemKind, alert.kind)}
              </span>
            </div>
            <button
              type="button"
              class="icon-btn alert-close"
              aria-label={t("common.close")}
              title={t("common.close")}
              onclick={() => session.dismissAutonomousAlert()}
            >
              <X size={14} />
            </button>
          </div>

          <strong class="alert-title">{alert.title}</strong>
          {#if alert.summary}
            <p class="alert-summary">{alert.summary}</p>
          {/if}

          <div class="alert-actions">
            <button
              type="button"
              class="sm ghost"
              onclick={() => session.dismissAutonomousAlert()}
            >
              {t("autonomous.alert.later")}
            </button>
            <button
              type="button"
              class="sm primary"
              onclick={() => session.openAutonomousItem(alert.itemId)}
            >
              {t("autonomous.alert.viewNow")}
            </button>
          </div>
        </div>
      </aside>
    {/if}
  </div>
{/if}

<style>
  .alert-stack {
    position: fixed;
    right: 18px;
    bottom: 18px;
    z-index: 55;
    width: min(360px, calc(100vw - 28px));
    display: flex;
    flex-direction: column;
    gap: 10px;
    pointer-events: none;
  }

  .autonomous-alert-host {
    width: 100%;
    pointer-events: none;
  }

  .autonomous-alert-card {
    pointer-events: auto;
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-glass);
    backdrop-filter: blur(14px);
    -webkit-backdrop-filter: blur(14px);
    border: 1px solid color-mix(in srgb, var(--link-color) 42%, var(--border));
    box-shadow: var(--shadow-lg);
    animation: autonomous-alert-in 0.2s cubic-bezier(0.22, 1, 0.36, 1);
  }

  .autonomous-alert-card.is-catchup {
    border-color: color-mix(in srgb, var(--status-director) 45%, var(--border));
  }

  .task-alert-card.is-succeeded {
    border-color: color-mix(in srgb, var(--status-success) 42%, var(--border));
  }

  .task-alert-card.is-failed {
    border-color: color-mix(in srgb, var(--status-danger) 45%, var(--border));
  }

  .task-alert-card.is-halted {
    border-color: color-mix(in srgb, var(--status-warn) 45%, var(--border));
  }

  .task-alert-status {
    font-size: 12px;
    font-weight: 600;
    color: var(--text-secondary);
  }

  @keyframes autonomous-alert-in {
    from {
      opacity: 0;
      transform: translateY(10px);
    }
    to {
      opacity: 1;
      transform: translateY(0);
    }
  }

  .alert-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .alert-head-left {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
  }

  .alert-icon {
    width: 24px;
    height: 24px;
    border-radius: 7px;
    display: inline-grid;
    place-items: center;
    background: var(--link-soft);
    color: var(--link-color);
    flex-shrink: 0;
  }

  .is-catchup .alert-icon {
    background: var(--status-director-soft);
    color: var(--status-director);
  }

  .alert-pill {
    font-size: 11px;
    font-weight: 600;
    padding: 2px 7px;
    border-radius: var(--radius-pill);
    background: var(--link-soft);
    color: var(--link-color);
  }

  .alert-pill.catchup {
    background: var(--status-director-soft);
    color: var(--status-director);
  }

  .alert-close {
    width: 24px;
    height: 24px;
  }

  .alert-title {
    font-size: 13px;
    font-weight: 630;
    color: var(--text-primary);
    line-height: 1.4;
    overflow-wrap: anywhere;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .alert-summary {
    margin: 0;
    font-size: 12px;
    color: var(--text-secondary);
    line-height: 1.48;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .alert-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 6px;
    margin-top: 2px;
  }

  @media (max-width: 640px) {
    .alert-stack {
      left: 12px;
      right: 12px;
      bottom: calc(12px + env(safe-area-inset-bottom, 0px));
      width: auto;
    }
  }
</style>
