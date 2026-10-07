<script lang="ts">
  import type { AgentRole, Event } from "../lib/protocol/generated";
  import { roleLabel } from "../lib/i18n";
  let {
    id,
    events,
    selected,
    onclick,
  }: {
    id: AgentRole;
    events: Event[];
    selected: boolean;
    onclick: () => void;
  } = $props();
  const activity = $derived(
    events
      .map((e) => e.kind)
      .filter((k) => k.type === "role_activity" && k.role === id)
      .at(-1),
  );
  const signal = $derived(activity?.type === "role_activity" ? activity : null);
</script>

<button
  class="card role-card"
  class:selected
  class:running={signal?.status === "running"}
  {onclick}
>
  <div class="row-between">
    <strong>{roleLabel(id)}</strong><span
      class="status-dot"
      class:running={signal?.status === "running"}
    ></span>
  </div>
  <small>{signal?.model || "待开始"}</small>
  {#if signal}<p>{signal.summary}</p>{/if}
  {#if signal}<span class="muted"
      >{(
        {
          running: "进行中",
          completed: "已完成",
          failed: "失败",
          interrupted: "已中止",
        } as Record<string, string>
      )[signal.status]} · {signal.input_tokens + signal.output_tokens} tokens</span
    >{/if}
</button>
