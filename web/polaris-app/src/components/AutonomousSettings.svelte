<script lang="ts">
  import { Bell, Eye, Layers, Orbit, PanelBottom, SlidersHorizontal, Sparkles, Webhook } from "@lucide/svelte";
  import type {
    AutonomousCollaborationMode,
    AutonomousLaunchpadStyle,
    AutonomousSettings,
    AutonomousSnapshot,
    BillingKind,
  } from "../lib/protocol/generated";
  import { formatDuration, formatTokens } from "../lib/format";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import { invalidWebhookUrl } from "../lib/runtime-settings";
  import InfoHint from "./InfoHint.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";

  let {
    config = $bindable(),
    snapshot = null,
    session,
  }: {
    config: AutonomousSettings;
    snapshot: AutonomousSnapshot | null;
    session: Session;
  } = $props();

  let requestingPermission = $state(false);
  const notificationStatus = $derived(session.notificationStatus);
  const webhookInvalid = $derived(invalidWebhookUrl(config.notification_webhook_url));

  const notificationStatusText = $derived.by(() => {
    switch (notificationStatus) {
      case "granted":
        return t("autonomous.settings.notifications.granted");
      case "denied":
        return t("autonomous.settings.notifications.denied");
      case "insecure":
        return t("autonomous.settings.notifications.insecure");
      case "unsupported":
        return t("autonomous.settings.notifications.unsupported");
      default:
        return t("autonomous.settings.notifications.default");
    }
  });

  async function enableBrowserNotifications(): Promise<void> {
    if (requestingPermission) return;
    requestingPermission = true;
    try {
      await session.requestNotificationPermission();
    } finally {
      requestingPermission = false;
    }
  }

  const modeOptions = $derived<Array<{ value: AutonomousCollaborationMode; label: string }>>([
    { value: "auto", label: t("autonomous.settings.mode.auto") },
    { value: "balanced", label: t("autonomous.settings.mode.balanced") },
    { value: "preview", label: t("autonomous.settings.mode.preview") },
  ]);

  const styleOptions = $derived<Array<{ value: AutonomousLaunchpadStyle; label: string }>>([
    { value: "orbit", label: t("autonomous.layout.orbit") },
    { value: "dock", label: t("autonomous.layout.dock") },
    { value: "tray", label: t("autonomous.layout.tray") },
  ]);

  function billingLabel(kind: BillingKind): string {
    switch (kind) {
      case "subscription":
        return t("autonomous.settings.billing.subscription");
      case "pay_as_you_go":
        return t("autonomous.settings.billing.pay_as_you_go");
      case "local":
        return t("autonomous.settings.billing.local");
      default:
        return t("autonomous.settings.billing.unknown");
    }
  }

  const factualStatus = $derived.by(() => {
    if (!snapshot) return "";
    const parts: string[] = [];

    const billingKinds = [
      ...new Set(snapshot.providers.map((p) => p.billing).filter((b) => b !== "unknown")),
    ];
    if (billingKinds.length > 0) {
      parts.push(billingKinds.map(billingLabel).join(" / "));
    } else if (snapshot.providers.length > 0) {
      parts.push(billingLabel("unknown"));
    }

    if (snapshot.today_autonomous_tokens > 0) {
      parts.push(
        t("autonomous.settings.tokensToday", {
          count: formatTokens(snapshot.today_autonomous_tokens),
        }),
      );
    }

    const host = snapshot.host;
    if (host) {
      const hostParts: string[] = [];
      if (host.battery_pct !== undefined) {
        const pct = t("autonomous.settings.telemetry.battery", {
          pct: Math.round(host.battery_pct),
        });
        hostParts.push(
          host.on_ac_power ? `${pct} ${t("autonomous.settings.telemetry.ac")}` : pct,
        );
      } else if (host.on_ac_power) {
        hostParts.push(t("autonomous.settings.telemetry.ac"));
      }
      if (host.cpu_load_1m !== undefined) {
        hostParts.push(
          t("autonomous.settings.telemetry.load", {
            load: host.cpu_load_1m.toFixed(1),
          }),
        );
      }
      if (host.user_idle_secs !== undefined && host.user_idle_secs >= 60) {
        hostParts.push(
          t("autonomous.settings.telemetry.idle", {
            duration: formatDuration(Math.floor(host.user_idle_secs)),
          }),
        );
      }
      if (hostParts.length > 0) parts.push(hostParts.join(" · "));
    }

    return parts.join(" · ");
  });
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>{t("autonomous.settings.title")}</h2>
  </div>

  <div class="setting-rows">
    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>{t("autonomous.settings.enabled")}</strong>
          <InfoHint
            text={t("autonomous.settings.enabledHint")}
            label={t("common.helpFor", { label: t("autonomous.settings.enabled") })}
          />
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" role="switch" bind:checked={config.enabled} />
      </span>
    </label>

    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>{t("autonomous.settings.hostTelemetry")}</strong>
          <InfoHint
            text={t("autonomous.settings.hostTelemetryHint")}
            label={t("common.helpFor", { label: t("autonomous.settings.hostTelemetry") })}
          />
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" role="switch" bind:checked={config.host_telemetry_enabled} />
      </span>
    </label>
  </div>

  <div class="field">
    <span class="field-label field-label-inline">
      <span>{t("autonomous.settings.collaborationMode")}</span>
      <InfoHint
        text={t("autonomous.settings.collaborationModeHint")}
        label={t("common.helpFor", { label: t("autonomous.settings.collaborationMode") })}
      />
    </span>
    <div
      class="style-segmented"
      role="radiogroup"
      aria-label={t("autonomous.settings.collaborationMode")}
    >
      {#each modeOptions as opt (opt.value)}
        <button
          type="button"
          role="radio"
          aria-checked={config.collaboration_mode === opt.value}
          class="segment-btn"
          class:active={config.collaboration_mode === opt.value}
          onclick={() => (config.collaboration_mode = opt.value)}
        >
          {#if opt.value === "auto"}
            <Sparkles size={14} />
          {:else if opt.value === "balanced"}
            <SlidersHorizontal size={14} />
          {:else}
            <Eye size={14} />
          {/if}
          <span>{opt.label}</span>
        </button>
      {/each}
    </div>
  </div>

  <div class="field">
    <span class="field-label">{t("autonomous.settings.launchpadStyle")}</span>
    <div
      class="style-segmented"
      role="radiogroup"
      aria-label={t("autonomous.settings.launchpadStyle")}
    >
      {#each styleOptions as opt (opt.value)}
        <button
          type="button"
          role="radio"
          aria-checked={config.launchpad_style === opt.value}
          class="segment-btn"
          class:active={config.launchpad_style === opt.value}
          onclick={() => (config.launchpad_style = opt.value)}
        >
          {#if opt.value === "orbit"}
            <Orbit size={14} />
          {:else if opt.value === "dock"}
            <PanelBottom size={14} />
          {:else}
            <Layers size={14} />
          {/if}
          <span>{opt.label}</span>
        </button>
      {/each}
    </div>
  </div>

  <OptionalNumber
    label={t("autonomous.settings.dailyBudget")}
    hint={t("autonomous.settings.dailyBudgetHint")}
    min={1}
    bind:value={config.daily_token_budget}
  />

  <div class="reachability-group">
    <div class="setting-row static-row">
      <div class="setting-info">
        <span class="setting-title">
          <Bell size={14} aria-hidden="true" />
          <strong>{t("autonomous.settings.notifications.label")}</strong>
          <InfoHint
            text={t("autonomous.settings.notifications.hint")}
            label={t("common.helpFor", { label: t("autonomous.settings.notifications.label") })}
          />
        </span>
        <span
          class="notif-status-text"
          class:is-granted={notificationStatus === "granted"}
          class:is-warn={notificationStatus === "denied" || notificationStatus === "insecure"}
          data-notification-status={notificationStatus}
        >
          {notificationStatusText}
        </span>
      </div>
      {#if notificationStatus === "default"}
        <button
          type="button"
          class="sm primary"
          disabled={requestingPermission}
          onclick={() => void enableBrowserNotifications()}
        >
          {t("autonomous.settings.notifications.enable")}
        </button>
      {/if}
    </div>

    <div class="webhook-field">
      <label class="field-label" for="autonomous-webhook-url">
        <Webhook size={13} aria-hidden="true" />
        <span>{t("autonomous.settings.webhook.label")}</span>
        <InfoHint
          text={t("autonomous.settings.webhook.hint")}
          label={t("common.helpFor", { label: t("autonomous.settings.webhook.label") })}
        />
      </label>
      <input
        id="autonomous-webhook-url"
        type="url"
        inputmode="url"
        autocomplete="off"
        spellcheck="false"
        placeholder={t("autonomous.settings.webhook.placeholder")}
        aria-invalid={webhookInvalid ? "true" : undefined}
        value={config.notification_webhook_url ?? ""}
        oninput={(event) => {
          const next = event.currentTarget.value.trim();
          config.notification_webhook_url = next ? next : null;
        }}
      />
      {#if webhookInvalid}
        <span class="webhook-error" role="alert">{t("autonomous.settings.webhook.invalid")}</span>
      {/if}
    </div>

    <label class="setting-row">
      <span class="setting-info">
        <span class="setting-title">
          <strong>{t("autonomous.settings.webhook.taskCompletion")}</strong>
          <InfoHint
            text={t("autonomous.settings.webhook.taskCompletionHint")}
            label={t("common.helpFor", { label: t("autonomous.settings.webhook.taskCompletion") })}
          />
        </span>
      </span>
      <span class="switch-row">
        <input
          type="checkbox"
          role="switch"
          aria-label={t("autonomous.settings.webhook.taskCompletion")}
          disabled={!config.notification_webhook_url?.trim() || webhookInvalid}
          bind:checked={config.task_completion_webhook}
        />
      </span>
    </label>
  </div>

  {#if factualStatus}
    <div class="status-line tabular" role="status">{factualStatus}</div>
  {/if}
</section>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .card-head {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .setting-rows {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
  }

  .setting-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 12px 14px;
    cursor: pointer;
  }

  .setting-row + .setting-row {
    border-top: 1px solid var(--border-subtle);
  }

  .setting-info {
    flex: 1 1 180px;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .setting-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .setting-info strong {
    font-size: 13px;
    font-weight: 600;
  }

  .field-label-inline {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .style-segmented {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 6px;
    padding: 4px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .segment-btn {
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-secondary);
    border-radius: var(--radius-sm);
    padding: 7px 10px;
    font-size: 12.5px;
    font-weight: 500;
    gap: 6px;
  }

  .segment-btn:hover {
    color: var(--text-primary);
    background: var(--bg-surface);
    border-color: transparent;
  }

  .segment-btn.active {
    background: var(--bg-surface);
    border-color: var(--border);
    color: var(--text-primary);
    font-weight: 600;
    box-shadow: var(--shadow-sm);
  }

  .reachability-group {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    display: flex;
    flex-direction: column;
  }

  .static-row {
    cursor: default;
  }

  .notif-status-text {
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .notif-status-text.is-granted {
    color: var(--status-success);
  }

  .notif-status-text.is-warn {
    color: var(--status-warn);
  }

  .webhook-field {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 12px 14px;
    border-top: 1px solid var(--border-subtle);
  }

  .webhook-field input[aria-invalid="true"] {
    border-color: var(--status-danger);
  }

  .webhook-error {
    font-size: 11.5px;
    color: var(--status-danger);
  }

  .status-line {
    font-size: 12px;
    color: var(--text-muted);
    padding-top: 2px;
  }

  @media (max-width: 520px) {
    .style-segmented {
      grid-template-columns: 1fr;
    }
  }
</style>
