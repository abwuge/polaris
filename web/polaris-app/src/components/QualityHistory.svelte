<script lang="ts">
  import type { AgentNode, Event, EventKind } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { memberLabel } from "../lib/chat";

  let { session, reviewer }: { session: Session; reviewer: AgentNode } = $props();

  type Entry<T extends EventKind["type"]> = Pick<Event, "seq" | "timestamp"> & {
    kind: Extract<EventKind, { type: T }>;
  };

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
  const activityLabels = { running: "开始调用", completed: "调用完成", failed: "调用失败" };
</script>

{#snippet timestamp(value: string)}
  <time datetime={value} title={value}>{new Date(value).toLocaleString("zh-CN", { hour12: false })}</time>
{/snippet}

{#snippet items(label: string, values: string[], commands = false)}
  <h4>{label}</h4>
  {#if values.length}
    <ul>
      {#each values as value}
        <li>{#if commands}<code>{value}</code>{:else}{value}{/if}</li>
      {/each}
    </ul>
  {:else}
    <p class="muted">本轮未记录</p>
  {/if}
{/snippet}

<section class="history" aria-label="质检报告">
  <header>
    <h3>质检报告</h3>
    {#if reviewing}
      <span role="status">正在质检 · 本轮尚无判定</span>
    {:else if waiting}
      <span role="status">等待复审</span>
    {/if}
  </header>

  {#if !latest && (activity || reviewer.result.trim()) && !reviewing}
    <p class="note">历史仅有摘要，记录不完整。没有明确判定，无法确认质检结论。</p>
  {:else if !latest && !reviewing && !waiting}
    <p class="note">质检记录缺失，无法确认质检结论。</p>
  {:else if latest && newerCall && !reviewing}
    <p class="note">最新调用仅有过程记录，判定缺失。下方为此前的质检报告。</p>
  {/if}
  {#if !latest && reviewer.result.trim()}
    <h4>成员结果摘要（非判定）</h4>
    <p>{reviewer.result}</p>
  {/if}

  {#each history.reviews as { seq, timestamp: date, kind: review }, index (seq)}
    <details open={index === 0}>
      <summary>
        第 {history.reviews.length - index} 轮 · <strong class:passed={review.passed}>{review.passed ? "通过" : "驳回"}</strong>
        · 审核对象：{memberLabel(session.agents, review.subject)}（{review.subject}）
        {@render timestamp(date)}
      </summary>
      <div class="body">
        <h4>{review.passed ? "判定理由" : "驳回理由 · 问题与整改"}</h4>
        <p>{review.reason.trim() || "本轮未记录理由"}</p>
        {@render items("验收标准", review.criteria)}
        {@render items("检查命令与退出码", review.checks, true)}
        {@render items("检查依据", review.evidence)}
      </div>
    </details>
  {/each}

  {#if activity}
    <details open={!latest || !!newerCall}>
      <summary>质检过程 · {history.activities.length} 条</summary>
      <div class="body">
        <p class="muted">以下仅为调用摘要，记录可能不完整。调用完成不代表质检判定。</p>
        {#each history.activities as { seq, timestamp: date, kind } (seq)}
          <h4>{activityLabels[kind.status]} · {kind.model} {@render timestamp(date)}</h4>
          <p>{kind.summary || "无摘要"}</p>
        {/each}
      </div>
    </details>
  {:else if latest}
    <p class="muted">质检过程未记录</p>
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
  ul { margin: 0; padding-left: 18px; }
  code { white-space: pre-wrap; font-size: 12px; }
  details, .note {
    margin: 9px 0;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
  }
  .note, summary { padding: 10px 14px; }
  summary { cursor: pointer; }
  details[open] summary { border-bottom: 1px solid var(--border-subtle); }
  .body { padding: 2px 14px 14px; }
  strong { color: var(--status-danger); }
  strong.passed { color: var(--status-success); }
  time, .muted { font-size: 12px; font-weight: 400; color: var(--text-muted); }
  time { display: inline-block; }
  .body > .muted:first-child { margin-top: 10px; }
</style>
