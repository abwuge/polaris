<script lang="ts">
  import RoleCard from './RoleCard.svelte';
  import type { AgentId, AgentNode, Event } from '../lib/protocol/generated';
  let { nodes, events, selected, onselect }: { nodes: AgentNode[]; events: Event[]; selected: AgentId | null; onselect: (id: AgentId) => void } = $props();
  const command = $derived(nodes.filter(n => n.role !== 'quality_gate'));
  const quality = $derived(nodes.filter(n => n.role === 'quality_gate'));
</script>
{#snippet branch(node: AgentNode)}
  <div class="agent-branch">
    <RoleCard {node} {events} selected={selected === node.id} onclick={() => onselect(node.id)}/>
    {#if command.some(n => n.parent_id === node.id)}<div class="agent-children">
      {#each command.filter(n => n.parent_id === node.id) as child (child.id)}{@render branch(child)}{/each}
    </div>{/if}
  </div>
{/snippet}
<section class="card organization" aria-label="角色组织树">
  <div class="row-between"><h3>任务团队</h3><small>点击成员进入聊天</small></div>
  {#each command.filter(n => n.parent_id === null) as root (root.id)}{@render branch(root)}{/each}
  {#if quality.length}<div class="monitoring"><h4>独立监控</h4>
    {#each quality as node (node.id)}<RoleCard {node} {events} selected={selected === node.id} onclick={() => onselect(node.id)}/>{/each}
  </div>{/if}
</section>
<style>
  .agent-children { margin-left: 1rem; padding-left: 1rem; border-left: 1px solid var(--border); display: grid; gap: .8rem; }
  .agent-branch { display: grid; gap: .8rem; margin-top: .8rem; min-width: 0; }
  .monitoring { border-top: 1px solid var(--border); margin-top: 1rem; padding-top: 1rem; }
</style>
