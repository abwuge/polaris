<script lang="ts">
  import type { AgentNode, Event, EventKind } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { memberLabel } from "../lib/chat";
  import { i18n, t } from "../lib/i18n";
  import EntityText from "./EntityText.svelte";
  import InfoHint from "./InfoHint.svelte";

  let { session, reviewer }: { session: Session; reviewer: AgentNode } = $props();

  type Entry<T extends EventKind["type"]> = Pick<Event, "seq" | "timestamp"> & {
    kind: Extract<EventKind, { type: T }>;
  };

  type CheckBadge = {
    label: string;
    state: "pass" | "fail" | "neutral";
  };

  type EvidenceGroups = {
    files: string[];
    details: string[];
    legacyEventCount: number;
    summaryCount: number;
  };

  function parseCheckBadge(entry: string): CheckBadge {
    const match = entry.match(/(?:退出码[：:]\s*|exit(?:\s+code)?[:\s]+)(-?\d+)/i);
    if (!match) return { label: entry, state: "neutral" };
    return { label: entry, state: Number(match[1]) === 0 ? "pass" : "fail" };
  }

  function partitionEvidence(entries: string[]): EvidenceGroups {
    const files: string[] = [];
    const details: string[] = [];
    let legacyEventCount = 0;
    for (const raw of entries) {
      const item = raw.trim();
      if (!item) continue;
      if (/^事件\s*#\d+$/.test(item)) {
        legacyEventCount += 1;
      } else if (/^(added|modified|deleted|removed|renamed|changed):/i.test(item)) {
        files.push(item);
      } else {
        details.push(item);
      }
    }
    const summaryCount = files.length + details.length + (legacyEventCount > 0 ? 1 : 0);
    return { files, details, legacyEventCount, summaryCount };
  }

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
  </header>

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

  {#each history.reviews as { seq, timestamp: date, kind: review }, index (seq)}
    {@const checkBadges = review.checks.map(parseCheckBadge)}
    {@const evidenceGroups = partitionEvidence(review.evidence)}
    <details open={index === 0}>
      <summary>
        {t("qa.round", { round: history.reviews.length - index })}<strong class:passed={review.passed}>{review.passed ? t("qa.passed") : t("qa.rejected")}</strong>
        · {t("qa.subject")}<span class="review-subject" title={review.subject}>{memberLabel(session.agents, review.subject)}</span>
        {@render timestamp(date)}
      </summary>
      <div class="body">
        <h4>{review.passed ? t("qa.passReason") : t("qa.rejectReason")}</h4>
        <p class="reason"><EntityText text={review.reason.trim() || t("qa.noReason")} compact /></p>

        {#if checkBadges.length || evidenceGroups.files.length}
          <div class="badge-row" aria-label={t("qa.checks")}>
            {#each checkBadges as badge}
              <span class="chip" class:pass={badge.state === "pass"} class:fail={badge.state === "fail"}>
                {#if badge.state === "pass"}<span aria-hidden="true">✓</span>{:else if badge.state === "fail"}<span aria-hidden="true">✕</span>{/if}
                <code>{badge.label}</code>
              </span>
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
  summary {
    padding: 10px 14px;
    cursor: pointer;
  }
  details[open] summary { border-bottom: 1px solid var(--border-subtle); }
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
