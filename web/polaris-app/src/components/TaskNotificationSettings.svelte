<script lang="ts">
  import { Bell, CheckCircle2, AlertCircle, Volume2, VolumeX } from "@lucide/svelte";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import type {
    TaskNotificationPolicy,
    TaskNotificationTone,
  } from "../lib/task-notifications.svelte";
  import InfoHint from "./InfoHint.svelte";

  let { session }: { session: Session } = $props();

  const prefs = $derived(session.taskNotifications);
  const isDesktop = $derived(
    typeof window !== "undefined" && Boolean(window.__POLARIS_BOOTSTRAP__),
  );
  const notificationStatus = $derived(session.notificationStatus);
  let requestingPermission = $state(false);

  const policyOptions: { value: TaskNotificationPolicy; label: string }[] = $derived([
    { value: "smart", label: t("taskNotify.policy.smart") },
    { value: "always", label: t("taskNotify.policy.always") },
  ]);

  const toneOptions: { value: TaskNotificationTone; label: string }[] = $derived([
    { value: "chime", label: t("taskNotify.tone.chime") },
    { value: "chord", label: t("taskNotify.tone.chord") },
    { value: "subtle", label: t("taskNotify.tone.subtle") },
    { value: "off", label: t("taskNotify.tone.off") },
  ]);

  function selectTone(tone: TaskNotificationTone): void {
    prefs.setTone(tone);
    if (tone !== "off") {
      prefs.play("succeeded", tone);
    }
  }

  async function enableBrowserNotifications(): Promise<void> {
    if (requestingPermission) return;
    requestingPermission = true;
    try {
      await session.requestNotificationPermission();
    } finally {
      requestingPermission = false;
    }
  }
</script>

<section class="surface-card settings-card" aria-label={t("taskNotify.title")}>
  <div class="card-head">
    <h2 class="head-title">
      <Bell size={14} aria-hidden="true" />
      <span>{t("taskNotify.title")}</span>
      <InfoHint
        text={t("taskNotify.hint")}
        label={t("common.helpFor", { label: t("taskNotify.title") })}
      />
    </h2>
  </div>

  <div class="notify-rows">
    <label class="notify-row">
      <span class="row-label">
        <strong>{t("taskNotify.enabled")}</strong>
      </span>
      <span class="row-controls">
        {#if !isDesktop && notificationStatus === "default"}
          <button
            type="button"
            class="sm"
            disabled={requestingPermission}
            onclick={(event) => {
              event.preventDefault();
              void enableBrowserNotifications();
            }}
          >
            {t("autonomous.settings.notifications.enable")}
          </button>
        {/if}
        <span class="switch-row">
          <input
            type="checkbox"
            role="switch"
            aria-label={t("taskNotify.enabled")}
            checked={prefs.enabled}
            onchange={(event) => prefs.setEnabled(event.currentTarget.checked)}
          />
        </span>
      </span>
    </label>

    {#if prefs.enabled}
      <div class="notify-row static-row">
        <span class="row-label">
          <strong>{t("taskNotify.policy")}</strong>
          <InfoHint
            text={t("taskNotify.policyHint")}
            label={t("common.helpFor", { label: t("taskNotify.policy") })}
          />
        </span>
        <div
          class="segmented"
          role="radiogroup"
          aria-label={t("taskNotify.policy")}
        >
          {#each policyOptions as opt (opt.value)}
            <button
              type="button"
              role="radio"
              aria-checked={prefs.policy === opt.value}
              class:active={prefs.policy === opt.value}
              onclick={() => prefs.setPolicy(opt.value)}
            >
              {opt.label}
            </button>
          {/each}
        </div>
      </div>

      <div class="notify-row static-row sound-row">
        <span class="row-label">
          {#if prefs.tone === "off"}
            <VolumeX size={13} aria-hidden="true" />
          {:else}
            <Volume2 size={13} aria-hidden="true" />
          {/if}
          <strong>{t("taskNotify.sound")}</strong>
        </span>
        <div
          class="segmented"
          role="radiogroup"
          aria-label={t("taskNotify.sound")}
        >
          {#each toneOptions as opt (opt.value)}
            <button
              type="button"
              role="radio"
              aria-checked={prefs.tone === opt.value}
              class:active={prefs.tone === opt.value}
              onclick={() => selectTone(opt.value)}
            >
              {opt.label}
            </button>
          {/each}
        </div>
      </div>

      {#if prefs.tone !== "off"}
        <div class="notify-row static-row">
          <label class="row-label" for="task-notify-volume">
            <strong>{t("taskNotify.volume")}</strong>
          </label>
          <div class="volume-controls">
            <input
              id="task-notify-volume"
              type="range"
              min="10"
              max="100"
              step="5"
              aria-label={t("taskNotify.volume")}
              value={Math.round(prefs.volume * 100)}
              oninput={(event) => prefs.setVolume(Number(event.currentTarget.value) / 100)}
            />
            <span class="vol-pct tabular">{Math.round(prefs.volume * 100)}%</span>
            <button
              type="button"
              class="icon-btn"
              aria-label={t("taskNotify.testSuccess")}
              title={t("taskNotify.testSuccess")}
              onclick={() => prefs.play("succeeded")}
            >
              <CheckCircle2 size={14} />
            </button>
            <button
              type="button"
              class="icon-btn"
              aria-label={t("taskNotify.testFailure")}
              title={t("taskNotify.testFailure")}
              onclick={() => prefs.play("failed")}
            >
              <AlertCircle size={14} />
            </button>
          </div>
        </div>
      {/if}

      {#if isDesktop}
        <label class="notify-row">
          <span class="row-label">
            <strong>{t("taskNotify.dockBounce")}</strong>
            <InfoHint
              text={t("taskNotify.dockBounceHint")}
              label={t("common.helpFor", { label: t("taskNotify.dockBounce") })}
            />
          </span>
          <span class="switch-row">
            <input
              type="checkbox"
              role="switch"
              aria-label={t("taskNotify.dockBounce")}
              checked={prefs.dockBounce}
              onchange={(event) => prefs.setDockBounce(event.currentTarget.checked)}
            />
          </span>
        </label>
      {/if}
    {/if}
  </div>
</section>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .head-title {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }

  .notify-rows {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
  }

  .notify-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 10px 16px;
    padding: 11px 14px;
    cursor: pointer;
  }

  .notify-row.static-row {
    cursor: default;
  }

  .notify-row + .notify-row {
    border-top: 1px solid var(--border-subtle);
  }

  .row-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    color: var(--text-primary);
  }

  .row-label strong {
    font-size: 13px;
    font-weight: 600;
  }

  .row-controls {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }

  .volume-controls {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .volume-controls input[type="range"] {
    width: 116px;
  }

  .vol-pct {
    min-width: 34px;
    text-align: right;
    font-size: 12px;
    color: var(--text-secondary);
  }
</style>
