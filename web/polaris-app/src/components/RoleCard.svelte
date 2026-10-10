<script lang="ts">
  import type { AgentNode, Event } from "../lib/protocol/generated";
  import { roleLabel } from "../lib/i18n";
  let {
    node,
    events,
    selected,
    onclick,
  }: {
    node: AgentNode;
    events: Event[];
    selected: boolean;
    onclick: () => void;
  } = $props();
  const activity = $derived(
    events
      .filter(e => e.agent_id === node.id)
      .map((e) => e.kind)
      .filter((k) => k.type === "role_activity")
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
    <strong>{node.title}</strong><span
      class="status-dot"
      class:running={signal?.status === "running"}
    ></span>
  </div>
  <small>{roleLabel(node.role)} · {signal?.model || "待开始"}</small>
  {#if signal}<p>{signal.summary}</p>{/if}
  <span class="muted"
      >{({pending:'待开始',running:'进行中',waiting:'等待子任务',succeeded:'已完成',failed:'失败',cancelled:'已停止'} as Record<string,string>)[node.status]}</span>
</button>
