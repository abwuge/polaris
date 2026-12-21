<script module lang="ts">
  import type { Session } from "../lib/session.svelte";

  // Share only unsettled requests, so revisiting the same task while a page is
  // still in flight does not send it twice. Do not cache settled pages here.
  type UsageRequest = ReturnType<Session["request"]>;
  const inFlight = new WeakMap<NonNullable<Session["client"]>, Map<string, UsageRequest>>();

  function requestPage(session: Session, taskId: string, before: number | null): UsageRequest {
    const command = { type: "get_task_usage", task_id: taskId, before } as const;
    const client = session.client;
    if (!client) return session.request(command);
    let pending = inFlight.get(client);
    if (!pending) inFlight.set(client, pending = new Map());
    const key = JSON.stringify([taskId, before]);
    const existing = pending.get(key);
    if (existing) return existing;
    const request = session.request(command).finally(() => pending.delete(key));
    pending.set(key, request);
    return request;
  }
</script>

<script lang="ts">
  import { Check, ChevronDown, ChevronLeft, ChevronRight, ChevronsLeft, ChevronsRight, Copy } from "@lucide/svelte";
  import { onDestroy, untrack } from "svelte";
  import { SvelteMap } from "svelte/reactivity";
  import type { Event, ModelUsageReceipt } from "../lib/protocol/generated";
  import { formatTime } from "../lib/format";
  import { currentLocale, effortLabel, roleLabel, t } from "../lib/i18n";
  import {
    computeGroupCacheHitRate,
    computeTokenSharePct,
    copyTextWithFallback,
    formatUsageMarkdownTable,
    sortUsageGroups,
    summarizeUsageGroups,
    type UsageSortKey,
  } from "../lib/team-insights";

  let { session, active }: { session: Session; active: boolean } = $props();

  type Counts = { input: number; output: number; cached: number; unknown: number };
  type Receipt = Counts & { seq: number; timestamp: string };
  type Group = Counts & {
    key: string;
    model: string;
    role: string;
    effort?: string;
    connection?: string;
    callCount: number;
    latestSeq: number;
    receipts: Receipt[];
  };

  // TaskWorkspace is keyed by task selection. Keep receipts when its event
  // window slides or its inspector closes; discard them when leaving the task.
  const receipts = new SvelteMap<number, ModelUsageReceipt>();
  let disposed = false;
  let copiedTable = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  onDestroy(() => {
    disposed = true;
    if (copyTimer) clearTimeout(copyTimer);
  });

  let open = $state(false);
  let sortBy = $state<UsageSortKey>("recent");
  const pageSize = 20;
  let expanded = $state<string | null>(null);
  // null follows the newest activity. Anchor older pages to an actual
  // receipt so new events cannot shift the row currently under inspection.
  let anchor = $state<number | null>(null);
  function showPage(group: Group, start: number) {
    anchor = start > 0 ? group.receipts[start]?.seq ?? null : null;
  }
  let loading = $state(false);
  let failed = $state(false);
  let before: number | null = null;
  let disconnectedWindow = $state.raw<Event[] | null>(null);

  const total = $derived(session.progress.recorded_usage.metered_events);
  const missing = $derived(receipts.size < total);
  const integer = $derived(new Intl.NumberFormat(currentLocale()));
  const visible = $derived(active && (total > 0 || receipts.size > 0 || session.events.some(
    ({ task_id, kind }) => task_id === session.selected && kind.type === "role_activity" &&
      (kind.input_tokens > 0 || kind.output_tokens > 0)
  )));

  $effect(() => {
    // Reconnection keeps the previous event window until the subscription's
    // initial snapshot. The new tail may omit a full page above our cursor.
    if (!session.connected) {
      disconnectedWindow = untrack(() => session.events);
    } else if (disconnectedWindow && session.events !== disconnectedWindow) {
      // Retain immutable receipts and the reader's anchor across the gap.
      disconnectedWindow = null;
      before = null;
      loading = false;
      failed = false;
    }
  });

  let tail: Event | undefined;
  $effect(() => {
    // No per-event work until the first expansion. An in-order append
    // preserves earlier Event objects. Rescan replacements and late inserts.
    if (!tail && (!active || !open)) return;
    const taskId = session.selected;
    const events = session.events;
    const previous = events.at(-1) === tail ? undefined : tail;
    tail = events.at(-1);
    untrack(() => {
      for (let i = events.length - 1; i >= 0 && events[i] !== previous; i--) {
        const { task_id, seq, timestamp, kind } = events[i];
        if (task_id !== taskId || kind.type !== "role_activity") continue;
        const { role, model, model_binding, input_tokens, output_tokens, cached_input_tokens } = kind;
        if ((input_tokens > 0 || output_tokens > 0) && !receipts.has(seq)) {
          receipts.set(seq, { seq, timestamp, role, model, model_binding, input_tokens, output_tokens, cached_input_tokens });
        }
      }
    });
  });

  $effect(() => {
    if (active) return;
    open = false;
    expanded = null;
  });

  $effect(() => {
    if (!session.connected || disconnectedWindow || loading) return;
    if (!missing) {
      // A later gap needs a fresh scan from the newest receipts, not an old cursor.
      before = null;
      failed = false;
      return;
    }
    const taskId = session.selected;
    if (taskId && active && open && !failed) untrack(() => void loadPage(taskId));
  });

  async function loadPage(taskId: string): Promise<void> {
    const client = session.client;
    const cursor = before;
    const current = () => !disposed && session.selected === taskId && session.client === client;
    loading = true;
    try {
      const page = await requestPage(session, taskId, cursor);
      if (!current()) return;
      if (page.type !== "task_usage" || page.task_id !== taskId) {
        failed = true;
        return;
      }
      for (const receipt of page.receipts) {
        if (!receipts.has(receipt.seq)) receipts.set(receipt.seq, receipt);
      }
      const next = page.next_before;
      if (next !== null && (!page.receipts.length || (cursor !== null && next >= cursor))) {
        failed = true;
        return;
      }
      before = next;
      // The server reached the end but still cannot account for the total.
      // Leave the partial result visible and let retry start again at the head.
      if (next === null && receipts.size < total) failed = true;
    } catch {
      if (current()) failed = true;
    } finally {
      if (current()) loading = false;
    }
  }

  const groups = $derived.by(() => {
    const grouped = new Map<string, Group>();
    const ordered = [...receipts.values()].sort((a, b) => b.seq - a.seq);
    for (const { seq, timestamp, role, model, model_binding, input_tokens: input, output_tokens: output, cached_input_tokens } of ordered) {
      const profile = model_binding?.profile_id;
      const effort = model_binding?.reasoning_effort;
      const key = JSON.stringify([role, model, profile, effort]);
      let group = grouped.get(key);
      if (!group) {
        group = {
          key, model, role, effort,
          connection: session.providers.find((p) => p.profile.id === profile)?.profile.name,
          input: 0, output: 0, cached: 0, unknown: 0, callCount: 0, latestSeq: seq, receipts: [],
        };
        grouped.set(key, group);
      }
      const cached = Math.min(input, Math.max(0, cached_input_tokens ?? 0));
      const unknown = cached_input_tokens == null ? input : 0;
      group.input += input;
      group.output += output;
      group.cached += cached;
      group.unknown += unknown;
      group.callCount += 1;
      if (seq > group.latestSeq) group.latestSeq = seq;
      group.receipts.push({ input, output, cached, unknown, seq, timestamp });
    }
    return [...grouped.values()];
  });

  const summary = $derived(summarizeUsageGroups(groups));
  const sortedGroups = $derived(sortUsageGroups(groups, sortBy));

  const sortOptions = $derived<Array<{ key: UsageSortKey; label: string }>>([
    { key: "recent", label: t("activity.usageSortRecent") },
    { key: "tokens", label: t("activity.usageSortTokens") },
    { key: "cache_rate", label: t("activity.usageSortCache") },
    { key: "calls", label: t("activity.usageSortCalls") },
  ]);

  function groupAnnotation(group: Group): string {
    return [roleLabel(group.role), group.effort && effortLabel(group.effort), group.connection]
      .filter(Boolean)
      .join(" · ");
  }

  async function handleCopyUsageTable() {
    const rows = sortedGroups.map((group) => {
      const rate = computeGroupCacheHitRate(group);
      return {
        model: group.model,
        config: groupAnnotation(group),
        calls: integer.format(group.callCount),
        input: integer.format(group.input),
        output: integer.format(group.output),
        cached: group.input > group.unknown ? integer.format(group.cached) : "—",
        cacheRate: rate !== null ? `${rate}%` : "—",
      };
    });
    const table = formatUsageMarkdownTable(
      rows,
      {
        calls: integer.format(summary.totalCalls),
        input: integer.format(summary.totalInput),
        output: integer.format(summary.totalOutput),
        cached: summary.knownInput > 0 ? integer.format(summary.totalCached) : "—",
        cacheRate: summary.cacheHitRatePct !== null ? `${summary.cacheHitRatePct}%` : "—",
      },
      {
        model: t("activity.tableModel"),
        config: t("activity.tableConfig"),
        calls: t("activity.tableCalls"),
        input: t("activity.tableInput"),
        output: t("activity.tableOutput"),
        cached: t("activity.tableCached"),
        cacheRate: t("activity.tableCacheRate"),
        total: t("activity.tableTotal"),
      },
    );
    const ok = await copyTextWithFallback(table);
    if (!ok) return;
    copiedTable = true;
    if (copyTimer) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      copiedTable = false;
    }, 1800);
  }
</script>

{#snippet counts(row: Counts)}
  <span class="counts tabular">
    <span>{t("activity.usageLine", { input: integer.format(row.input), output: integer.format(row.output) })}</span>
    {#if row.input > row.unknown}
      <span>{t("ws.kpi.cached", { count: integer.format(row.cached) })}</span>
      <span>{t("ws.kpi.uncached", { count: integer.format(row.input - row.cached - row.unknown) })}</span>
    {/if}
    {#if row.unknown > 0}
      <span title={t("ws.kpi.cacheUnknownTitle")}>{t("ws.kpi.cacheUnknown", { count: integer.format(row.unknown) })}</span>
    {/if}
  </span>
{/snippet}

{#if visible}
  <details class="disclosure usage-details" bind:open>
    <summary>{open && missing
      ? t("activity.recentUsage", { count: integer.format(receipts.size), total: integer.format(total) })
      : t("activity.modelUsage")} <ChevronDown size={14} /></summary>
    {#if open}
      {#if missing && failed}
        <div class="usage-status">
          <span role="status">{t("activity.usageLoadError")}</span>
          <button type="button" class="sm ghost" onclick={() => (failed = false)}>{t("activity.usageRetry")}</button>
        </div>
      {:else if missing && loading}
        <p class="muted usage-status" role="status">{t("activity.usageLoading")}</p>
      {/if}

      {#if groups.length > 0}
        <div class="usage-overview">
          <div class="overview-top">
            <div class="overview-kpis tabular">
              <span>{t("activity.usageTotalIn", { count: integer.format(summary.totalInput) })}</span>
              <span>{t("activity.usageTotalOut", { count: integer.format(summary.totalOutput) })}</span>
              <span>{t("activity.usageCalls", { count: integer.format(summary.totalCalls) })}</span>
              {#if summary.cacheHitRatePct !== null}
                <span class="kpi-cache">{t("activity.usageCacheHit", { pct: summary.cacheHitRatePct })}</span>
              {/if}
            </div>
            <button
              type="button"
              class="copy-table-btn"
              class:copied={copiedTable}
              title={t("activity.copyUsageTableTitle")}
              aria-label={t("activity.copyUsageTableTitle")}
              onclick={() => void handleCopyUsageTable()}
            >
              {#if copiedTable}
                <Check size={12} />
                <span>{t("activity.copiedUsageTable")}</span>
              {:else}
                <Copy size={12} />
                <span>{t("activity.copyUsageTable")}</span>
              {/if}
            </button>
          </div>

          {#if summary.knownInput > 0 && summary.cacheHitRatePct !== null}
            <div
              class="cache-bar-wrap"
              aria-label={t("activity.usageCacheBarLabel", {
                pct: summary.cacheHitRatePct,
                cached: integer.format(summary.totalCached),
                uncached: integer.format(summary.totalUncached),
              })}
            >
              <div class="cache-bar" aria-hidden="true">
                <div class="cache-bar-hit" style={`width: ${summary.cachedPctOfKnown}%`}></div>
                <div class="cache-bar-miss" style={`width: ${summary.uncachedPctOfKnown}%`}></div>
              </div>
              <div class="cache-bar-legend tabular">
                <span class="legend-hit">{t("ws.kpi.cached", { count: integer.format(summary.totalCached) })}</span>
                <span class="legend-miss">{t("ws.kpi.uncached", { count: integer.format(summary.totalUncached) })}</span>
              </div>
            </div>
          {/if}

          {#if groups.length >= 2}
            <div class="sort-bar" role="group" aria-label={t("activity.usageSortLabel")}>
              {#each sortOptions as opt (opt.key)}
                <button
                  type="button"
                  class="sort-btn"
                  class:active={sortBy === opt.key}
                  aria-pressed={sortBy === opt.key}
                  onclick={() => (sortBy = opt.key)}
                >
                  {opt.label}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {/if}

      {#each sortedGroups as group (group.key)}
        {@const annotation = groupAnnotation(group)}
        {@const length = group.receipts.length}
        {@const groupCacheRate = computeGroupCacheHitRate(group)}
        {@const sharePct = computeTokenSharePct(group.input + group.output, summary.totalTokens)}
        <div class="usage-row">
          <div class="heading">
            <div class="heading-title">
              <strong>{group.model}</strong>
              {#if groupCacheRate !== null}
                <span class="cache-rate-badge tabular">
                  {t("activity.usageCacheHitShort", { pct: groupCacheRate })}
                </span>
              {/if}
            </div>
            {#if length > 1}
              {@const label = t("activity.receipts", { count: integer.format(length) })}
              <button type="button" class="sm ghost" aria-expanded={expanded === group.key}
                aria-label={[label, group.model, annotation].join(" · ")}
                onclick={() => {
                  anchor = null;
                  expanded = expanded === group.key ? null : group.key;
                }}>
                {label}
              </button>
            {:else}
              <time class="muted tabular" datetime={group.receipts[0].timestamp}>{formatTime(group.receipts[0].timestamp)}</time>
            {/if}
          </div>
          <span class="muted">{annotation}</span>
          {@render counts(group)}
          {#if groups.length >= 2 && summary.totalTokens > 0}
            <div class="share-track" title={t("activity.usageShareTitle", { pct: sharePct })}>
              <div class="share-fill" style={`width: ${sharePct}%`}></div>
            </div>
          {/if}
          {#if expanded === group.key && length > 1}
            {@const start = anchor === null ? 0 : Math.max(0, group.receipts.findIndex(r => r.seq === anchor))}
            {@const end = Math.min(length, start + pageSize)}
            {#if length > pageSize}
              <div class="receipt-pages">
                <button type="button" class="icon-btn" disabled={!start} onclick={() => showPage(group, 0)}
                  aria-label={t("activity.newestReceipts")} title={t("activity.newestReceipts")}>
                  <ChevronsLeft size={15} />
                </button>
                <button type="button" class="icon-btn" disabled={!start} onclick={() => showPage(group, start - pageSize)}
                  aria-label={t("activity.newerReceipts")} title={t("activity.newerReceipts")}>
                  <ChevronLeft size={15} />
                </button>
                <span class="muted tabular">{integer.format(start + 1)}–{integer.format(end)} / {integer.format(length)}</span>
                <button type="button" class="icon-btn" disabled={end === length} onclick={() => showPage(group, end)}
                  aria-label={t("activity.olderReceipts")} title={t("activity.olderReceipts")}>
                  <ChevronRight size={15} />
                </button>
                <button type="button" class="icon-btn" disabled={end === length}
                  onclick={() => showPage(group, Math.floor((length - 1) / pageSize) * pageSize)}
                  aria-label={t("activity.oldestReceipts")} title={t("activity.oldestReceipts")}>
                  <ChevronsRight size={15} />
                </button>
              </div>
            {/if}
            {#each group.receipts.slice(start, end) as receipt (receipt.seq)}
              <div class="receipt">
                <time class="muted tabular" datetime={receipt.timestamp}>{formatTime(receipt.timestamp)}</time>
                {@render counts(receipt)}
              </div>
            {/each}
          {/if}
        </div>
      {/each}
    {/if}
  </details>
{/if}

<style>
  .usage-details { flex-shrink: 0; font-size: 12px; }
  details[open] > summary :global(svg) { transform: rotate(180deg); }
  .usage-status { display: flex; align-items: center; flex-wrap: wrap; gap: 4px 8px; margin: 0; padding: 4px 12px 8px; }
  .usage-overview {
    display: flex;
    flex-direction: column;
    gap: 7px;
    padding: 8px 12px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface);
  }
  .overview-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }
  .overview-kpis {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 8px;
    font-size: 11px;
    color: var(--text-secondary);
    min-width: 0;
  }
  .kpi-cache {
    color: var(--status-success);
    font-weight: 600;
  }
  .copy-table-btn {
    padding: 3px 7px;
    font-size: 11px;
    gap: 4px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
  }
  .copy-table-btn:hover:not(:disabled) {
    background: var(--bg-elevated);
    border-color: var(--border);
    color: var(--text-primary);
  }
  .copy-table-btn.copied {
    color: var(--status-success);
    border-color: color-mix(in srgb, var(--status-success) 38%, transparent);
    background: var(--status-success-soft);
  }
  .cache-bar-wrap {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .cache-bar {
    display: flex;
    width: 100%;
    height: 6px;
    border-radius: var(--radius-pill);
    overflow: hidden;
    background: var(--bg-surface-2);
  }
  .cache-bar-hit {
    height: 100%;
    background: var(--status-success);
    transition: width 0.2s ease;
  }
  .cache-bar-miss {
    height: 100%;
    background: color-mix(in srgb, var(--text-muted) 35%, transparent);
    transition: width 0.2s ease;
  }
  .cache-bar-legend {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: 2px 8px;
    font-size: 10.5px;
    color: var(--text-muted);
  }
  .legend-hit {
    color: var(--status-success);
  }
  .sort-bar {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .sort-btn {
    padding: 2px 7px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--border-subtle);
    background: transparent;
    color: var(--text-muted);
    font-size: 10.5px;
    font-weight: 500;
  }
  .sort-btn:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
  }
  .sort-btn.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--text-primary);
    font-weight: 600;
  }
  .usage-row {
    display: grid;
    gap: 4px;
    padding: 8px 12px;
    border-top: 1px solid var(--border-subtle);
    overflow-wrap: anywhere;
  }
  .heading, .receipt-pages { display: flex; align-items: center; justify-content: space-between; }
  .heading { gap: 8px; flex-wrap: wrap; }
  .heading-title {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    min-width: 0;
  }
  .cache-rate-badge {
    display: inline-flex;
    align-items: center;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    font-size: 10px;
    font-weight: 600;
    color: var(--status-success);
    background: var(--status-success-soft);
    border: 1px solid color-mix(in srgb, var(--status-success) 30%, transparent);
  }
  .share-track {
    width: 100%;
    height: 3px;
    margin-top: 2px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    overflow: hidden;
  }
  .share-fill {
    height: 100%;
    border-radius: var(--radius-pill);
    background: color-mix(in srgb, var(--accent) 55%, transparent);
    transition: width 0.2s ease;
  }
  .receipt-pages { font-size: 11.5px; text-align: center; }
  .receipt-pages button { width: 26px; }
  .receipt-pages button:hover:not(:disabled) { background: var(--bg-elevated); }
  time, button { flex: none; }
  .counts { display: flex; flex-wrap: wrap; gap: 2px 10px; }
  .receipt { padding-inline-start: 10px; border-inline-start: 2px solid var(--border-subtle); }
</style>
