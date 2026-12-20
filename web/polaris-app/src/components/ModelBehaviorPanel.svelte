<script lang="ts">
  import { Check, ChevronDown, RefreshCw, RotateCcw } from "@lucide/svelte";
  import { untrack } from "svelte";
  import { roleLabel, t } from "../lib/i18n";
  import type {
    AppSettings,
    CalibrationRecommendation,
    CalibrationRevision,
    ExecutionKnobs,
    ExecutionKnobOverrides,
    ExecutionTransport,
    ProfileHealth,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import InfoHint from "./InfoHint.svelte";

  let {
    session,
    settings = $bindable(),
  }: {
    session: Session;
    settings: AppSettings;
  } = $props();

  let open = $state(false);
  let busyId = $state("");
  let actionError = $state("");

  const snapshot = $derived(session.behaviorProfiles);
  const profiles = $derived(snapshot?.profiles ?? []);
  const recommendations = $derived(snapshot?.recommendations ?? []);
  const revisions = $derived(snapshot?.revisions ?? []);
  const degradedCount = $derived(
    profiles.filter((p) => p.health === "degraded" || p.health === "watch").length,
  );
  const activeRevisions = $derived(revisions.filter((r) => r.status === "active"));

  $effect(() => {
    if (
      open &&
      session.connected &&
      !session.behaviorProfiles &&
      !session.behaviorProfilesLoading &&
      !session.behaviorProfilesError
    ) {
      untrack(() => {
        void session.loadBehaviorProfiles();
      });
    }
  });

  function healthDot(health: ProfileHealth): string {
    switch (health) {
      case "healthy":
        return "online";
      case "watch":
        return "warn";
      case "degraded":
        return "danger";
      default:
        return "muted";
    }
  }

  function revisionDot(status: CalibrationRevision["status"]): string {
    switch (status) {
      case "active":
        return "online";
      case "auto_rolled_back":
        return "danger";
      case "rolled_back":
        return "warn";
      default:
        return "muted";
    }
  }

  function transportLabel(transport: ExecutionTransport): string {
    return t(`tuning.behavior.transport.${transport}`);
  }

  function pct(rate: number): string {
    return `${Math.round(rate * 1000) / 10}%`;
  }

  function rateTone(rate: number, warn: number, danger: number): string {
    if (rate >= danger) return "danger";
    if (rate >= warn) return "warn";
    return "ok";
  }

  function knobDiffs(current: ExecutionKnobs, next: ExecutionKnobs): string[] {
    const diffs: string[] = [];
    if (current.format_repairs !== next.format_repairs) {
      diffs.push(`format_repairs ${current.format_repairs} → ${next.format_repairs}`);
    }
    if (current.replace_kib !== next.replace_kib) {
      diffs.push(`replace_kib ${current.replace_kib} → ${next.replace_kib} KiB`);
    }
    if (current.compact_at_pct !== next.compact_at_pct) {
      diffs.push(`compact_at_pct ${current.compact_at_pct}% → ${next.compact_at_pct}%`);
    }
    if (current.review_receipt_kib !== next.review_receipt_kib) {
      diffs.push(`review_receipt_kib ${current.review_receipt_kib} → ${next.review_receipt_kib} KiB`);
    }
    return diffs;
  }

  function formatOverrides(overrides: ExecutionKnobOverrides): string {
    const parts: string[] = [];
    if (overrides.format_repairs != null) parts.push(`repairs=${overrides.format_repairs}`);
    if (overrides.replace_kib != null) parts.push(`replace=${overrides.replace_kib}KiB`);
    if (overrides.compact_at_pct != null) parts.push(`compact=${overrides.compact_at_pct}%`);
    if (overrides.review_receipt_kib != null) parts.push(`qa=${overrides.review_receipt_kib}KiB`);
    return parts.join(" · ");
  }

  function scopeKey(scope: CalibrationRecommendation["scope"]): string {
    return `${scope.model}::${scope.role}::${scope.transport}`;
  }

  async function refresh(event: MouseEvent) {
    event.stopPropagation();
    actionError = "";
    await session.loadBehaviorProfiles();
  }

  async function applyRec(rec: CalibrationRecommendation) {
    if (busyId) return;
    busyId = rec.id;
    actionError = "";
    try {
      const rev = await session.applyProfileCalibration(
        rec.scope,
        rec.proposed_overrides,
        rec.summary,
      );
      if (rev) {
        const key = scopeKey(rec.scope);
        settings.execution_overrides = {
          ...settings.execution_overrides,
          [key]: structuredClone(rec.proposed_overrides),
        };
      }
    } catch (error) {
      actionError = error instanceof Error ? error.message : String(error);
    } finally {
      busyId = "";
    }
  }

  async function rollbackRev(rev: CalibrationRevision) {
    if (busyId) return;
    busyId = rev.id;
    actionError = "";
    try {
      const rolled = await session.rollbackProfileCalibration(rev.id);
      if (rolled) {
        const key = scopeKey(rev.scope);
        const next = { ...settings.execution_overrides };
        if (rolled.previous_overrides) {
          next[key] = structuredClone(rolled.previous_overrides);
        } else {
          delete next[key];
        }
        settings.execution_overrides = next;
      }
    } catch (error) {
      actionError = error instanceof Error ? error.message : String(error);
    } finally {
      busyId = "";
    }
  }
</script>

<details
  class="disclosure behavior-panel"
  data-behavior-profiles
  bind:open
>
  <summary>
    <span class="summary-main">
      <span>{t("tuning.behavior.title")}</span>
      {#if degradedCount > 0}
        <span class="dot {recommendations.length > 0 ? 'warn' : 'danger'}" aria-hidden="true"></span>
      {/if}
      {#if recommendations.length > 0}
        <span class="count-pill warn">{t("tuning.behavior.recCount", { count: recommendations.length })}</span>
      {:else if activeRevisions.length > 0}
        <span class="count-pill">{t("tuning.behavior.activeCount", { count: activeRevisions.length })}</span>
      {/if}
    </span>
    <span class="summary-actions">
      <InfoHint text={t("tuning.behavior.hint")} label={t("common.helpFor", { label: t("tuning.behavior.title") })} align="end" />
      <ChevronDown size={14} />
    </span>
  </summary>

  {#if open}
    <div class="disclosure-body behavior-body">
      <div class="behavior-toolbar">
        <span class="behavior-meta">
          {#if snapshot}
            {t("tuning.behavior.summary", { profiles: profiles.length, recs: recommendations.length })}
          {/if}
        </span>
        <button
          type="button"
          class="icon-btn"
          aria-label={t("tuning.behavior.refresh")}
          title={t("tuning.behavior.refresh")}
          disabled={session.behaviorProfilesLoading}
          onclick={refresh}
        >
          <RefreshCw size={13} class={session.behaviorProfilesLoading ? "spin" : ""} />
        </button>
      </div>

      {#if actionError || session.behaviorProfilesError}
        <p class="field-hint invalid">{actionError || session.behaviorProfilesError}</p>
      {/if}

      {#if profiles.length === 0}
        <p class="field-hint">
          {session.behaviorProfilesLoading ? t("common.loading") : t("tuning.behavior.empty")}
        </p>
      {:else}
        <div class="behavior-table-wrap">
          <table class="behavior-table">
            <thead>
              <tr>
                <th>{t("tuning.behavior.colScope")}</th>
                <th>{t("tuning.behavior.colFormat")}</th>
                <th>{t("tuning.behavior.colReplace")}</th>
                <th>{t("tuning.behavior.colQa")}</th>
                <th>{t("tuning.behavior.colKnobs")}</th>
              </tr>
            </thead>
            <tbody>
              {#each profiles as item (scopeKey(item.scope))}
                <tr>
                  <td>
                    <div class="scope-cell">
                      <span
                        class="dot {healthDot(item.health)}"
                        title={t(`tuning.behavior.health.${item.health}`)}
                        aria-label={t(`tuning.behavior.health.${item.health}`)}
                      ></span>
                      <div class="scope-text">
                        <span class="mono model-name">{item.scope.model}</span>
                        <span class="scope-sub">
                          {roleLabel(item.scope.role)} · {transportLabel(item.scope.transport)}
                          {#if item.active_override}
                            · {t("tuning.behavior.calibrated")}
                          {/if}
                        </span>
                      </div>
                    </div>
                  </td>
                  <td>
                    {#if item.metrics.turns > 0}
                      <div class="metric-cell" title={`${item.metrics.format_repairs}/${item.metrics.turns} (${t("tuning.behavior.repetitions", { count: item.metrics.repetitions })})`}>
                        <span class="metric-val {rateTone(item.metrics.format_failure_rate, 0.15, 0.25)}">
                          {pct(item.metrics.format_failure_rate)}
                        </span>
                        <span class="bar"><span class="fill {rateTone(item.metrics.format_failure_rate, 0.15, 0.25)}" style={`width:${Math.min(100, item.metrics.format_failure_rate * 100)}%`}></span></span>
                      </div>
                    {:else}
                      <span class="muted">—</span>
                    {/if}
                  </td>
                  <td>
                    {#if item.metrics.replace_calls > 0}
                      <div class="metric-cell" title={`${item.metrics.replace_conflicts}/${item.metrics.replace_calls}`}>
                        <span class="metric-val {rateTone(item.metrics.replace_conflict_rate, 0.25, 0.4)}">
                          {pct(item.metrics.replace_conflict_rate)}
                        </span>
                        <span class="bar"><span class="fill {rateTone(item.metrics.replace_conflict_rate, 0.25, 0.4)}" style={`width:${Math.min(100, item.metrics.replace_conflict_rate * 100)}%`}></span></span>
                      </div>
                    {:else}
                      <span class="muted">—</span>
                    {/if}
                  </td>
                  <td>
                    {#if item.metrics.qa_reviews > 0}
                      <div class="metric-cell" title={`${item.metrics.qa_reworks}/${item.metrics.qa_reviews}`}>
                        <span class="metric-val {rateTone(item.metrics.qa_rework_rate, 0.35, 0.5)}">
                          {pct(item.metrics.qa_rework_rate)}
                        </span>
                        <span class="bar"><span class="fill {rateTone(item.metrics.qa_rework_rate, 0.35, 0.5)}" style={`width:${Math.min(100, item.metrics.qa_rework_rate * 100)}%`}></span></span>
                      </div>
                    {:else}
                      <span class="muted">—</span>
                    {/if}
                  </td>
                  <td class="mono knobs-cell">
                    {item.effective_knobs.format_repairs} / {item.effective_knobs.replace_kib}K / {item.effective_knobs.compact_at_pct}% / {item.effective_knobs.review_receipt_kib}K
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      {#if recommendations.length > 0}
        <div class="behavior-section">
          <div class="section-head">{t("tuning.behavior.recommendations")}</div>
          <div class="rec-list">
            {#each recommendations as rec (rec.id)}
              <div class="rec-card" data-calibration-rec={rec.id}>
                <div class="rec-main">
                  <div class="rec-title">
                    <span class="mono">{rec.scope.model}</span>
                    <span class="scope-sub">{roleLabel(rec.scope.role)} · {transportLabel(rec.scope.transport)}</span>
                  </div>
                  <div class="rec-summary">{rec.summary}</div>
                  <div class="rec-diff mono">
                    {knobDiffs(rec.current_knobs, rec.proposed_knobs).join(" · ")}
                  </div>
                </div>
                <button
                  type="button"
                  class="sm primary"
                  disabled={!!busyId}
                  onclick={() => applyRec(rec)}
                >
                  <Check size={13} />
                  {t("tuning.behavior.apply")}
                </button>
              </div>
            {/each}
          </div>
        </div>
      {/if}

      {#if revisions.length > 0}
        <div class="behavior-section">
          <div class="section-head">{t("tuning.behavior.history")}</div>
          <div class="rev-list">
            {#each revisions.slice(0, 8) as rev (rev.id)}
              <div class="rev-row" data-calibration-rev={rev.id}>
                <span
                  class="dot {revisionDot(rev.status)}"
                  title={t(`tuning.behavior.status.${rev.status}`)}
                  aria-label={t(`tuning.behavior.status.${rev.status}`)}
                ></span>
                <div class="rev-info">
                  <div class="rev-head">
                    <span class="mono">v{rev.version}</span>
                    <span class="mono">{rev.scope.model}</span>
                    <span class="scope-sub">{roleLabel(rev.scope.role)} · {transportLabel(rev.scope.transport)}</span>
                    <span class="mono scope-sub">{formatOverrides(rev.applied_overrides)}</span>
                  </div>
                  {#if rev.rollback_reason}
                    <div class="rev-note invalid">{rev.rollback_reason}</div>
                  {/if}
                </div>
                {#if rev.status === "active"}
                  <button
                    type="button"
                    class="icon-btn"
                    aria-label={t("tuning.behavior.rollback")}
                    title={t("tuning.behavior.rollback")}
                    disabled={!!busyId}
                    onclick={() => rollbackRev(rev)}
                  >
                    <RotateCcw size={13} />
                  </button>
                {/if}
              </div>
            {/each}
          </div>
        </div>
      {/if}
    </div>
  {/if}
</details>

<style>
  .behavior-panel { margin-bottom: 10px; }
  .behavior-panel > summary {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .summary-main, .summary-actions {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .count-pill {
    font-size: 11px;
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--bg-subtle);
    color: var(--text-secondary);
  }
  .count-pill.warn {
    color: var(--status-warning);
    background: color-mix(in srgb, var(--status-warning) 14%, transparent);
  }
  .behavior-body {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .behavior-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .behavior-meta {
    font-size: 12px;
    color: var(--text-muted);
  }
  .behavior-table-wrap {
    overflow-x: auto;
  }
  .behavior-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12px;
  }
  .behavior-table th, .behavior-table td {
    text-align: left;
    padding: 6px 8px;
    border-bottom: 1px solid var(--border-subtle);
    vertical-align: middle;
  }
  .behavior-table th {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    white-space: nowrap;
  }
  .behavior-table tr:last-child td { border-bottom: none; }
  .scope-cell {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .scope-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .model-name {
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .scope-sub {
    font-size: 11px;
    color: var(--text-muted);
  }
  .metric-cell {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 56px;
  }
  .metric-val { font-variant-numeric: tabular-nums; font-size: 11.5px; }
  .metric-val.warn { color: var(--status-warning); }
  .metric-val.danger { color: var(--status-danger); }
  .bar {
    display: block;
    height: 3px;
    width: 52px;
    border-radius: 999px;
    background: var(--bg-subtle);
    overflow: hidden;
  }
  .fill {
    display: block;
    height: 100%;
    border-radius: 999px;
    background: var(--status-ok);
  }
  .fill.warn { background: var(--status-warning); }
  .fill.danger { background: var(--status-danger); }
  .knobs-cell {
    font-size: 11px;
    color: var(--text-secondary);
    white-space: nowrap;
  }
  .mono { font-family: var(--font-mono); }
  .muted { color: var(--text-muted); }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 999px;
    flex-shrink: 0;
    background: var(--text-muted);
  }
  .dot.online { background: var(--status-ok); }
  .dot.warn { background: var(--status-warning); }
  .dot.danger { background: var(--status-danger); }
  .behavior-section {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .section-head {
    font-size: 11.5px;
    font-weight: 600;
    color: var(--text-secondary);
  }
  .rec-list, .rev-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .rec-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 10px;
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-subtle);
  }
  .rec-main {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .rec-title {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 6px;
    font-size: 12px;
  }
  .rec-summary {
    font-size: 12px;
    color: var(--text-secondary);
  }
  .rec-diff {
    font-size: 11px;
    color: var(--text-muted);
  }
  .rev-row {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 8px;
    border-radius: var(--radius-sm);
    background: var(--bg-subtle);
  }
  .rev-info {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .rev-head {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 6px;
    font-size: 11.5px;
  }
  .rev-note {
    font-size: 11px;
  }
  .invalid { color: var(--status-danger); }
  :global(.spin) { animation: spin 0.9s linear infinite; }
  @keyframes spin { to { transform: rotate(360deg); } }
</style>
