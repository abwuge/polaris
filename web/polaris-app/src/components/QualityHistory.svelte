<script lang="ts">
  import { Check, ChevronsDownUp, ChevronsUpDown, Copy } from "@lucide/svelte";
  import { onDestroy } from "svelte";
  import { SvelteMap } from "svelte/reactivity";
  import type { AgentNode, Event, EventKind } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { memberLabel } from "../lib/chat";
  import { i18n, t } from "../lib/i18n";
  import {
    copyTextWithFallback,
    filterQualityReviews,
    formatQualityReviewMarkdown,
    parseCheckBadge,
    partitionEvidence,
    summarizeQualityReviews,
    type EvidenceGroups,
    type QualityFilter,
  } from "../lib/team-insights";
  import EntityText from "./EntityText.svelte";
  import InfoHint from "./InfoHint.svelte";

  let { session, reviewer }: { session: Session; reviewer: AgentNode } = $props();

  type Entry<T extends EventKind["type"]> = Pick<Event, "seq" | "timestamp"> & {
    kind: Extract<EventKind, { type: T }>;
  };

  let verdictFilter = $state<QualityFilter>("all");
  const manualOpen = new SvelteMap<number, boolean>();
  let copiedReportSeq = $state<number | null>(null);
  let copiedCheckKey = $state<string | null>(null);
  let reportTimer: ReturnType<typeof setTimeout> | null = null;
  let checkTimer: ReturnType<typeof setTimeout> | null = null;

  onDestroy(() => {
    if (reportTimer) clearTimeout(reportTimer);
    if (checkTimer) clearTimeout(checkTimer);
  });

  // Activities have no subject or review ID. Keep them in a separate log rather
  // than attributing adjacent calls to a round (the same gate can serve many agents).
  const history = $derived.by(() => {
    const reviews: Entry<"quality_review">[] = [];
    const activities: Entry<"role_activity">[] = [];
    for (const { agent_id, seq, timestamp, kind } of session.events) {
      if (agent_id !== reviewer.id) continue;
      if (kind.type === "quality_review") reviews.push({ seq, timestamp, kind });
      if (kind.type === "role_activity" && kind.role === "quality_gate") {
        activities.push({ seq, timestamp, kind });
      }
    }
    return { reviews: reviews.reverse(), activities: activities.reverse() };
  });

  const latest = $derived(history.reviews[0]);
  const activity = $derived(history.activities[0]);
  const newerCall = $derived(activity && (!latest || activity.seq > latest.seq));
  const active = $derived(reviewer.status === "running" && session.status === "running");
  const reviewing = $derived(active && (newerCall ? activity.kind.status === "running" : !latest));
  const waiting = $derived(
    session.status === "running" && (reviewer.status === "waiting" ||
      (active && !newerCall && latest?.kind.passed === false)),
  );
  const activityLabels = $derived({
    running: t("qa.activity.running"),
    completed: t("qa.activity.completed"),
    failed: t("qa.activity.failed"),
  });

  const reviewSummary = $derived(summarizeQualityReviews(history.reviews));
  const roundNumbers = $derived.by(() => {
    const map = new Map<number, number>();
    const total = history.reviews.length;
    history.reviews.forEach((entry, index) => {
      map.set(entry.seq, total - index);
    });
    return map;
  });

  const filteredReviews = $derived(filterQualityReviews(history.reviews, verdictFilter));
  const showControls = $derived(reviewSummary.total >= 2);
  const allVisibleOpen = $derived(
    filteredReviews.length > 0 && filteredReviews.every((entry) => isReviewOpen(entry.seq)),
  );

  function isReviewOpen(seq: number): boolean {
    if (manualOpen.has(seq)) return manualOpen.get(seq)!;
    return latest?.seq === seq;
  }

  function toggleReview(seq: number) {
    manualOpen.set(seq, !isReviewOpen(seq));
  }

  function toggleAllVisible() {
    const next = !allVisibleOpen;
    for (const entry of filteredReviews) {
      manualOpen.set(entry.seq, next);
    }
  }

  async function handleCopyReport(
    seq: number,
    round: number,
    date: string,
    review: Extract<EventKind, { type: "quality_review" }>,
    evidenceGroups: EvidenceGroups,
  ) {
    const markdown = formatQualityReviewMarkdown({
      round,
      passed: review.passed,
      subjectName: memberLabel(session.agents, review.subject),
      subjectId: review.subject,
      timestamp: new Date(date).toLocaleString(i18n.locale, { hour12: false }),
      reason: review.reason,
      checks: review.checks,
      criteria: review.criteria,
      files: evidenceGroups.files,
      details: evidenceGroups.details,
      legacyEventCount: evidenceGroups.legacyEventCount,
      labels: {
        roundPrefix: t("qa.round", { round }),
        verdict: review.passed ? t("qa.passed") : t("qa.rejected"),
        subject: t("qa.subject"),
        time: t("qa.markdownTime"),
        reasonHeading: review.passed ? t("qa.passReason") : t("qa.rejectReason"),
        noReason: t("qa.noReason"),
        checksHeading: t("qa.checks"),
        criteriaHeading: t("qa.criteria"),
        changedFilesHeading: t("qa.changedFiles"),
        traceHeading: t("qa.traceSummary"),
        legacyEventTrace:
          evidenceGroups.legacyEventCount > 0
            ? t("qa.legacyEventTrace", { count: evidenceGroups.legacyEventCount })
            : undefined,
      },
    });
    const ok = await copyTextWithFallback(markdown);
    if (!ok) return;
    copiedReportSeq = seq;
    if (reportTimer) clearTimeout(reportTimer);
    reportTimer = setTimeout(() => {
      if (copiedReportSeq === seq) copiedReportSeq = null;
    }, 1800);
  }

  async function handleCopyCheck(key: string, command: string) {
    const ok = await copyTextWithFallback(command);
    if (!ok) return;
    copiedCheckKey = key;
    if (checkTimer) clearTimeout(checkTimer);
    checkTimer = setTimeout(() => {
      if (copiedCheckKey === key) copiedCheckKey = null;
    }, 1500);
  }
</script>

{#snippet timestamp(value: string)}
  <time datetime={value} title={value}>{new Date(value).toLocaleString(i18n.locale, { hour12: false })}</time>
{/snippet}

{#snippet items(label: string, values: string[], commands = false)}
  {#if values.length}
    <h4>{label}</h4>
    <ul>
      {#each values as value}
        <li>{#if commands}<code>{value}</code>{:else}<EntityText text={value} compact />{/if}</li>
      {/each}
    </ul>
  {/if}
{/snippet}

<section class="history" aria-label={t("qa.title")}>
  <header>
    <h3>{t("qa.title")}</h3>
    {#if reviewing}
      <span role="status">{t("qa.running")}</span>
    {:else if waiting}
      <span role="status">{t("qa.waitingReReview")}</span>
    {/if}
    {#if reviewSummary.total > 0}
      <div class="qa-stats">
        <span class="qa-stat tabular">{t("qa.summaryTotal", { count: reviewSummary.total })}</span>
        {#if reviewSummary.passed > 0}
          <span class="qa-stat pass tabular">{t("qa.summaryPassed", { count: reviewSummary.passed })}</span>
        {/if}
        {#if reviewSummary.rejected > 0}
          <span class="qa-stat fail tabular">{t("qa.summaryRejected", { count: reviewSummary.rejected })}</span>
        {/if}
      </div>
    {/if}
  </header>

  {#if showControls}
    <div class="qa-toolbar">
      <div class="qa-filters" role="group" aria-label={t("qa.filterLabel")}>
        <button
          type="button"
          class="qa-filter-btn"
          class:active={verdictFilter === "all"}
          aria-pressed={verdictFilter === "all"}
          onclick={() => (verdictFilter = "all")}
        >
          {t("qa.filterAll", { count: reviewSummary.total })}
        </button>
        <button
          type="button"
          class="qa-filter-btn fail"
          class:active={verdictFilter === "rejected"}
          aria-pressed={verdictFilter === "rejected"}
          onclick={() => (verdictFilter = "rejected")}
        >
          {t("qa.filterRejected", { count: reviewSummary.rejected })}
        </button>
        <button
          type="button"
          class="qa-filter-btn pass"
          class:active={verdictFilter === "passed"}
          aria-pressed={verdictFilter === "passed"}
          onclick={() => (verdictFilter = "passed")}
        >
          {t("qa.filterPassed", { count: reviewSummary.passed })}
        </button>
      </div>

      {#if filteredReviews.length >= 2}
        <button
          type="button"
          class="sm ghost qa-bulk-btn"
          onclick={toggleAllVisible}
        >
          {#if allVisibleOpen}
            <ChevronsDownUp size={12} />
            <span>{t("qa.collapseAll")}</span>
          {:else}
            <ChevronsUpDown size={12} />
            <span>{t("qa.expandAll")}</span>
          {/if}
        </button>
      {/if}
    </div>
  {/if}

  {#if !latest && (activity || reviewer.result.trim()) && !reviewing}
    <div class="note">
      <span>{t("qa.summaryOnly")}</span>
      <InfoHint
        text={t("qa.summaryOnlyHint")}
        label={t("qa.missingVerdictLabel")}
      />
    </div>
  {:else if !latest && !reviewing && !waiting}
    <div class="note">
      <span>{t("qa.missingRecords")}</span>
    </div>
  {:else if latest && newerCall && !reviewing}
    <div class="note">
      <span>{t("qa.latestNoVerdict")}</span>
      <InfoHint
        text={t("qa.latestNoVerdictHint")}
        label={t("qa.latestActivityLabel")}
      />
    </div>
  {/if}
  {#if !latest && reviewer.result.trim()}
    <h4>{t("qa.memberResultSummary")}</h4>
    <p><EntityText text={reviewer.result} compact /></p>
  {/if}

  {#if reviewSummary.total > 0 && filteredReviews.length === 0}
    <div class="filter-empty-note">{t("qa.filterEmpty")}</div>
  {/if}

  {#each filteredReviews as { seq, timestamp: date, kind: review } (seq)}
    {@const round = roundNumbers.get(seq) ?? 1}
    {@const checkBadges = review.checks.map(parseCheckBadge)}
    {@const evidenceGroups = partitionEvidence(review.evidence)}
    {@const isCopied = copiedReportSeq === seq}
    <details open={isReviewOpen(seq)}>
      <summary
        onclick={(e) => {
          e.preventDefault();
          toggleReview(seq);
        }}
      >
        <span class="summary-main">
          {t("qa.round", { round })}<strong class:passed={review.passed}>{review.passed ? t("qa.passed") : t("qa.rejected")}</strong>
          · {t("qa.subject")}<span class="review-subject" title={review.subject}>{memberLabel(session.agents, review.subject)}</span>
          {@render timestamp(date)}
        </span>
        <button
          type="button"
          class="copy-report-btn"
          class:copied={isCopied}
          title={t("qa.copyReportTitle", { round })}
          aria-label={t("qa.copyReportTitle", { round })}
          onclick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            void handleCopyReport(seq, round, date, review, evidenceGroups);
          }}
        >
          {#if isCopied}
            <Check size={12} />
            <span>{t("qa.copiedReport")}</span>
          {:else}
            <Copy size={12} />
            <span>{t("qa.copyReport")}</span>
          {/if}
        </button>
      </summary>
      <div class="body">
        <h4>{review.passed ? t("qa.passReason") : t("qa.rejectReason")}</h4>
        <p class="reason"><EntityText text={review.reason.trim() || t("qa.noReason")} compact /></p>

        {#if checkBadges.length || evidenceGroups.files.length}
          <div class="badge-row" aria-label={t("qa.checks")}>
            {#each checkBadges as badge, badgeIndex}
              {@const checkKey = `${seq}:${badgeIndex}`}
              {@const checkCopied = copiedCheckKey === checkKey}
              <button
                type="button"
                class="chip check-chip"
                class:pass={badge.state === "pass"}
                class:fail={badge.state === "fail"}
                class:copied={checkCopied}
                aria-label={checkCopied
                  ? t("qa.copiedCheck")
                  : t("qa.copyCheckTitle", { check: badge.command })}
                title={checkCopied
                  ? t("qa.copiedCheck")
                  : t("qa.copyCheckTitle", { check: badge.command })}
                onclick={() => void handleCopyCheck(checkKey, badge.command)}
              >
                {#if badge.state === "pass"}<span aria-hidden="true">✓</span>{:else if badge.state === "fail"}<span aria-hidden="true">✕</span>{/if}
                <code>{badge.label}</code>
                <span class="chip-copy-icon" aria-hidden="true">
                  {#if checkCopied}
                    <Check size={11} />
                  {:else}
                    <Copy size={11} />
                  {/if}
                </span>
              </button>
            {/each}
            {#if evidenceGroups.files.length}
              <span class="chip meta">{t("qa.changedFilesChip", { count: evidenceGroups.files.length })}</span>
            {/if}
          </div>
        {/if}

        {@render items(t("qa.criteria"), review.criteria)}

        {#if evidenceGroups.summaryCount > 0}
          <details class="evidence-fold">
            <summary>{t("qa.technicalEvidence", { count: evidenceGroups.summaryCount })}</summary>
            <div class="evidence-body">
              {@render items(t("qa.changedFiles"), evidenceGroups.files, true)}
              {#if evidenceGroups.details.length || evidenceGroups.legacyEventCount > 0}
                <h4>{t("qa.traceSummary")}</h4>
                <ul>
                  {#each evidenceGroups.details as detail}
                    <li>{detail}</li>
                  {/each}
                  {#if evidenceGroups.legacyEventCount > 0}
                    <li class="muted-item">{t("qa.legacyEventTrace", { count: evidenceGroups.legacyEventCount })}</li>
                  {/if}
                </ul>
              {/if}
            </div>
          </details>
        {/if}
      </div>
    </details>
  {/each}

  {#if activity}
    <details open={!latest || !!newerCall}>
      <summary>{t("qa.process", { count: history.activities.length })}</summary>
      <div class="body">
        <div class="activity-caveat">
          <span>{t("qa.noVerdictYet")}</span>
          <InfoHint
            text={t("qa.processHint")}
            label={t("qa.processLabel")}
          />
        </div>
        {#each history.activities as { seq, timestamp: date, kind } (seq)}
          <h4>{activityLabels[kind.status]} · {kind.model} {@render timestamp(date)}</h4>
          <p>{kind.summary || t("qa.noSummary")}</p>
        {/each}
      </div>
    </details>
  {/if}
</section>

<style>
  .history {
    flex: none;
    margin: 0 clamp(12px, 3%, 24px) 14px;
    max-width: 900px;
    overflow-wrap: anywhere;
    font-size: 13px;
    line-height: 1.6;
    color: var(--text-secondary);
  }
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 12px;
  }
  .qa-stats {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    margin-left: auto;
  }
  .qa-stat {
    display: inline-flex;
    align-items: center;
    padding: 1px 8px;
    border-radius: var(--radius-pill);
    font-size: 11px;
    font-weight: 550;
    color: var(--text-secondary);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }
  .qa-stat.pass {
    color: var(--status-success);
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 30%, transparent);
  }
  .qa-stat.fail {
    color: var(--status-danger);
    background: var(--status-danger-soft);
    border-color: color-mix(in srgb, var(--status-danger) 30%, transparent);
  }
  .qa-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-top: 8px;
  }
  .qa-filters {
    display: inline-flex;
    flex-wrap: wrap;
    gap: 5px;
  }
  .qa-filter-btn {
    padding: 3px 9px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--border);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: 11.5px;
    font-weight: 500;
  }
  .qa-filter-btn:hover:not(:disabled) {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }
  .qa-filter-btn.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--text-primary);
    font-weight: 600;
  }
  .qa-filter-btn.pass.active {
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 40%, transparent);
    color: var(--status-success);
  }
  .qa-filter-btn.fail.active {
    background: var(--status-danger-soft);
    border-color: color-mix(in srgb, var(--status-danger) 40%, transparent);
    color: var(--status-danger);
  }
  .qa-bulk-btn {
    padding: 3px 8px;
    font-size: 11.5px;
    border: 1px solid var(--border-subtle);
  }
  .filter-empty-note {
    margin: 9px 0;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    border: 1px dashed var(--border);
    color: var(--text-muted);
    font-size: 12.5px;
    text-align: center;
  }
  h3, h4, summary { color: var(--text-primary); font-weight: 600; }
  h3 { font-size: 15px; margin: 0; }
  h4 { font-size: 12px; margin: 10px 0 2px; }
  p, li { margin: 0; white-space: pre-wrap; }
  .reason { color: var(--text-primary); }
  ul { margin: 0; padding-left: 18px; }
  code { white-space: pre-wrap; font-size: 12px; }
  details {
    margin: 9px 0;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
  }
  .badge-row {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin: 10px 0 4px;
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 8px;
    border-radius: var(--radius-sm, 6px);
    border: 1px solid var(--border);
    background: var(--bg-elevated, var(--bg-surface));
    font-size: 11.5px;
    color: var(--text-secondary);
    white-space: normal;
    text-align: left;
  }
  .check-chip {
    cursor: pointer;
    font-weight: 450;
  }
  .check-chip:hover:not(:disabled) {
    border-color: var(--border-strong);
  }
  .check-chip.copied {
    border-color: color-mix(in srgb, var(--status-success) 50%, transparent);
  }
  .chip-copy-icon {
    display: inline-flex;
    align-items: center;
    opacity: 0.65;
    flex-shrink: 0;
  }
  .check-chip:hover .chip-copy-icon,
  .check-chip.copied .chip-copy-icon {
    opacity: 1;
  }
  .chip code { font-size: 11.5px; }
  .chip.pass {
    border-color: color-mix(in srgb, var(--status-success) 35%, transparent);
    background: color-mix(in srgb, var(--status-success) 10%, transparent);
    color: var(--status-success);
  }
  .chip.fail {
    border-color: color-mix(in srgb, var(--status-danger) 35%, transparent);
    background: color-mix(in srgb, var(--status-danger) 10%, transparent);
    color: var(--status-danger);
  }
  .chip.meta {
    color: var(--text-primary);
    font-weight: 500;
  }
  .evidence-fold {
    margin: 10px 0 2px;
    background: transparent;
    border: 1px dashed var(--border);
  }
  .evidence-fold > summary {
    padding: 7px 10px;
    font-size: 12px;
    font-weight: 500;
    color: var(--text-muted);
    display: block;
  }
  .evidence-fold[open] > summary {
    border-bottom: 1px dashed var(--border-subtle);
  }
  .evidence-body {
    padding: 4px 12px 10px;
  }
  .muted-item {
    color: var(--text-muted);
  }
  .note {
    margin: 9px 0;
    padding: 8px 12px;
    display: flex;
    align-items: center;
    gap: 6px;
    background: var(--status-warn-soft);
    border: 1px solid color-mix(in srgb, var(--status-warn) 30%, transparent);
    border-radius: var(--radius-md);
    color: var(--status-warn);
    font-size: 12.5px;
    font-weight: 500;
  }
  .history > details > summary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 6px 10px;
    padding: 10px 14px;
    cursor: pointer;
    list-style: none;
  }
  .history > details > summary::-webkit-details-marker {
    display: none;
  }
  .summary-main {
    min-width: 0;
    flex: 1;
  }
  .copy-report-btn {
    flex-shrink: 0;
    padding: 3px 8px;
    font-size: 11px;
    gap: 4px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
  }
  .copy-report-btn:hover:not(:disabled) {
    background: var(--bg-elevated);
    border-color: var(--border);
    color: var(--text-primary);
  }
  .copy-report-btn.copied {
    color: var(--status-success);
    border-color: color-mix(in srgb, var(--status-success) 38%, transparent);
    background: var(--status-success-soft);
  }
  details[open] > summary { border-bottom: 1px solid var(--border-subtle); }
  .body { padding: 2px 14px 14px; }
  .activity-caveat {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin-top: 10px;
    padding: 2px 8px;
    border-radius: var(--radius-pill);
    background: var(--status-warn-soft);
    color: var(--status-warn);
    font-size: 11.5px;
    font-weight: 550;
  }
  strong { color: var(--status-danger); }
  strong.passed { color: var(--status-success); }
  time {
    display: inline-block;
    font-size: 12px;
    font-weight: 400;
    color: var(--text-muted);
  }
</style>
