<script lang="ts">
  import { ChevronDown, RefreshCw } from "@lucide/svelte";
  import type { AgentUsageGroup } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";

  let { session, providerId }: { session: Session; providerId: string } = $props();
  let groups = $state<AgentUsageGroup[]>([]);
  let loading = $state(false);
  let error = $state("");
  const reset = new Intl.DateTimeFormat("zh-CN", {
    month: "short", day: "numeric", hour: "2-digit", minute: "2-digit",
  });
  const percent = new Intl.NumberFormat("zh-CN", { style: "percent", maximumFractionDigits: 1 });

  function fractionLabel(value: number): string {
    if (value > 0 && value < 0.001) return "<0.1%";
    if (value < 1 && value > 0.999) return ">99.9%";
    return percent.format(value);
  }

  async function refresh(): Promise<void> {
    if (loading) return;
    loading = true;
    error = "";
    try {
      const result = await session.request({ type: "get_agent_usage", provider_id: providerId });
      if (result.type !== "agent_usage" || result.provider_id !== providerId) {
        throw new Error("无法确认订阅用量");
      }
      groups = result.groups.filter((group) => group.buckets.length);
    } catch (e) {
      groups = [];
      error = e instanceof Error ? e.message : "无法读取订阅用量";
    } finally {
      loading = false;
    }
  }
</script>

<details class="disclosure" ontoggle={(event) => { if (event.currentTarget.open) void refresh(); }}>
  <summary>订阅余量 <ChevronDown size={14} /></summary>
  <div class="disclosure-body" aria-busy={loading}>
    {#each groups as group}
      <section>
        <h3>{group.name}</h3>
        {#each group.buckets as bucket}
          {@const remaining = bucket.remaining_fraction}
          <div class="bucket">
            <div class="row-between tabular">
              <span>{bucket.name}</span>
              <strong class:empty={remaining === 0}>
                {remaining === null ? "未知" : fractionLabel(remaining)}
              </strong>
            </div>
            {#if remaining !== null}
              <meter value={remaining} min="0" max="1" aria-label={group.name + " " + bucket.name}
                aria-valuetext={fractionLabel(remaining)}></meter>
            {/if}
            {#if bucket.reset_time}
              <time class="field-hint" datetime={bucket.reset_time}>
                {reset.format(new Date(bucket.reset_time))} 重置
              </time>
            {/if}
          </div>
        {/each}
      </section>
    {/each}
    <div class="row-between">
      {#if error}
        <span role="alert">{error}</span>
      {:else}
        <span role="status" class="field-hint">
          {loading ? "正在读取…" : groups.length === 0 ? "暂未提供用量数据" : ""}
        </span>
      {/if}
      <button type="button" class="sm ghost" aria-label="刷新订阅余量" disabled={loading} onclick={refresh}>
        <RefreshCw size={13} /> 刷新
      </button>
    </div>
  </div>
</details>

<style>
  .disclosure-body { overflow-wrap: anywhere; }
  .bucket { display: grid; gap: 3px; margin-top: 8px; font-size: 12px; }
  .empty, [role="alert"] { color: var(--status-danger); }
  strong, button { flex-shrink: 0; }
  meter { width: 100%; height: 9px; }
  meter::-webkit-meter-bar { background: var(--border); border: 0; }
  meter::-webkit-meter-optimum-value { background: var(--link-color); }
</style>
