<script lang="ts">
  import { AlertCircle, RefreshCw } from "@lucide/svelte";
  import { i18n, t, tDynamic } from "../lib/i18n";
  import {
    detailedPercent,
    formatResetCountdown,
    groupQuotaTone,
    quotaTone,
  } from "../lib/agent-usage";
  import type { Session } from "../lib/session.svelte";
  import InfoHint from "./InfoHint.svelte";

  let {
    session,
    providerId,
    onReauth,
  }: {
    session: Session;
    providerId: string;
    onReauth?: () => void;
  } = $props();

  const usage = $derived(session.agentUsage[providerId]);
  const groups = $derived(usage?.groups ?? []);
  const loading = $derived(usage?.status === "loading");
  const failed = $derived(usage?.status === "failed");
  const initialLoading = $derived(loading && groups.length === 0);

  const resetFormatter = $derived(
    new Intl.DateTimeFormat(i18n.locale, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    }),
  );
  const updatedFormatter = $derived(
    new Intl.DateTimeFormat(i18n.locale, {
      hour: "2-digit",
      minute: "2-digit",
    }),
  );

  const updatedLabel = $derived(
    usage?.updatedAt ? updatedFormatter.format(new Date(usage.updatedAt)) : "",
  );

  $effect(() => {
    const id = providerId;
    void session.refreshAgentUsageIfStale(id);
  });
</script>

<section class="usage-panel" aria-busy={loading}>
  <div class="usage-head">
    <div class="usage-title-wrap">
      <h3>{t("usage.title")}</h3>
      <InfoHint
        text={t("usage.hint")}
        label={t("common.helpFor", { label: t("usage.title") })}
      />
    </div>
    <div class="usage-actions">
      {#if updatedLabel}
        <span
          class="usage-updated tabular"
          title={t("usage.updatedAt", { time: updatedLabel })}
        >
          {updatedLabel}
        </span>
      {/if}
      <button
        type="button"
        class="icon-btn usage-refresh-btn"
        aria-label={t("usage.refreshLabel")}
        title={t("usage.refreshLabel")}
        disabled={loading}
        onclick={() => void session.refreshAgentUsage(providerId)}
      >
        <span class="refresh-glyph" class:spinning={loading} aria-hidden="true">
          <RefreshCw size={13} />
        </span>
      </button>
    </div>
  </div>

  {#if failed}
    <div class="usage-error" role="alert">
      <div class="usage-error-msg">
        <AlertCircle size={15} aria-hidden="true" />
        <span>{tDynamic(usage?.error || t("usage.error.loadFailed"))}</span>
      </div>
      <div class="row-gap">
        <button
          type="button"
          class="sm"
          disabled={loading}
          onclick={() => void session.refreshAgentUsage(providerId)}
        >
          {t("common.retry")}
        </button>
        {#if onReauth}
          <button type="button" class="sm primary" onclick={onReauth}>
            {t("account.reauthorize")}
          </button>
        {/if}
      </div>
    </div>
  {:else if initialLoading}
    <div class="quota-grid" aria-hidden="true">
      {#each [0, 1] as slot (slot)}
        <div class="quota-group-card skeleton-card">
          <div class="skeleton-line short"></div>
          <div class="skeleton-bar"></div>
          <div class="skeleton-line"></div>
          <div class="skeleton-bar"></div>
        </div>
      {/each}
    </div>
  {:else if groups.length === 0}
    <p class="field-hint" role="status">{t("usage.empty")}</p>
  {:else}
    <div class="quota-grid">
      {#each groups as group (group.name)}
        {@const groupTone = groupQuotaTone(group)}
        <section class="quota-group-card">
          <div class="group-head">
            <div class="group-title">
              <span class="quota-dot tone-{groupTone}" aria-hidden="true"></span>
              <h4>{group.name}</h4>
            </div>
            {#if group.models?.length}
              <InfoHint
                text={group.models.join(", ")}
                label={t("usage.modelsFor", { group: group.name })}
                align="end"
              />
            {/if}
          </div>

          <div class="bucket-list">
            {#each group.buckets as bucket (bucket.name)}
              {@const remaining = bucket.remaining_fraction}
              {@const tone = quotaTone(remaining)}
              {@const pctText = detailedPercent(remaining, i18n.locale)}
              {@const countdown = formatResetCountdown(bucket.reset_time, session.usageNow)}
              <div class="bucket">
                <div class="row-between tabular">
                  <span class="bucket-name">{bucket.name}</span>
                  <strong class="bucket-pct tone-{tone}">{pctText}</strong>
                </div>
                {#if remaining !== null}
                  <div
                    class="quota-meter"
                    role="meter"
                    aria-label={`${group.name} ${bucket.name}`}
                    aria-valuemin={0}
                    aria-valuemax={1}
                    aria-valuenow={remaining}
                    aria-valuetext={pctText}
                  >
                    <span
                      class="quota-meter-fill tone-{tone}"
                      style:width={`${Math.max(0, Math.min(100, remaining * 100))}%`}
                    ></span>
                  </div>
                {/if}
                {#if bucket.reset_time}
                  <div class="bucket-reset tabular">
                    {#if countdown}
                      <span class="reset-countdown">{countdown}</span>
                      <span class="reset-sep" aria-hidden="true">·</span>
                    {/if}
                    <time datetime={bucket.reset_time}>
                      {t("usage.resetsAt", {
                        time: resetFormatter.format(new Date(bucket.reset_time)),
                      })}
                    </time>
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        </section>
      {/each}
    </div>
  {/if}
</section>

<style>
  .usage-panel {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-top: 12px;
    border-top: 1px solid var(--border-subtle);
    min-width: 0;
  }

  .usage-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .usage-title-wrap {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }

  .usage-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .usage-updated {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
  }

  .usage-refresh-btn {
    width: 26px;
    height: 26px;
  }

  .refresh-glyph {
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  .refresh-glyph.spinning {
    animation: usage-spin 0.9s linear infinite;
  }

  @keyframes usage-spin {
    to {
      transform: rotate(360deg);
    }
  }

  .usage-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-danger-soft);
    border: 1px solid color-mix(in srgb, var(--status-danger) 35%, transparent);
    color: var(--status-danger);
    font-size: 12.5px;
  }

  .usage-error-msg {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .quota-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px;
  }

  .quota-group-card {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    min-width: 0;
  }

  .group-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-width: 0;
  }

  .group-title {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
  }

  .group-title h4 {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .quota-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex-shrink: 0;
    background: var(--text-muted);
  }

  .quota-dot.tone-ok {
    background: var(--status-success);
  }

  .quota-dot.tone-warn {
    background: var(--status-warn);
  }

  .quota-dot.tone-danger {
    background: var(--status-danger);
  }

  .bucket-list {
    display: flex;
    flex-direction: column;
    gap: 9px;
  }

  .bucket {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 12px;
    min-width: 0;
  }

  .bucket-name {
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .bucket-pct {
    font-family: var(--font-mono);
    font-size: 12px;
    font-weight: 600;
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .bucket-pct.tone-ok {
    color: var(--status-success);
  }

  .bucket-pct.tone-warn {
    color: var(--status-warn);
  }

  .bucket-pct.tone-danger {
    color: var(--status-danger);
  }

  .quota-meter {
    width: 100%;
    height: 5px;
    border-radius: 999px;
    background: var(--border);
    overflow: hidden;
  }

  .quota-meter-fill {
    display: block;
    height: 100%;
    border-radius: 999px;
    background: var(--text-muted);
    transition: width 0.2s ease;
  }

  .quota-meter-fill.tone-ok {
    background: var(--status-success);
  }

  .quota-meter-fill.tone-warn {
    background: var(--status-warn);
  }

  .quota-meter-fill.tone-danger {
    background: var(--status-danger);
  }

  .bucket-reset {
    display: flex;
    align-items: center;
    gap: 5px;
    flex-wrap: wrap;
    font-size: 11px;
    color: var(--text-muted);
  }

  .reset-countdown {
    font-family: var(--font-mono);
    color: var(--text-secondary);
  }

  .reset-sep {
    opacity: 0.55;
  }

  .skeleton-card {
    gap: 8px;
  }

  .skeleton-line,
  .skeleton-bar {
    border-radius: 4px;
    background: var(--bg-elevated);
    animation: usage-pulse 1.4s ease-in-out infinite;
  }

  .skeleton-line {
    height: 11px;
    width: 68%;
  }

  .skeleton-line.short {
    width: 44%;
  }

  .skeleton-bar {
    height: 5px;
    width: 100%;
    border-radius: 999px;
  }

  @keyframes usage-pulse {
    0%,
    100% {
      opacity: 0.55;
    }
    50% {
      opacity: 0.95;
    }
  }

  @media (max-width: 640px) {
    .quota-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
