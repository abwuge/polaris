<script lang="ts">
  import { ShieldCheck, GitFork } from "@lucide/svelte";
  import RoleCard from "./RoleCard.svelte";
  import type {
    AgentId,
    AgentNode,
    ChatMessage,
    Event,
  } from "../lib/protocol/generated";
  import { inRole } from "../lib/chat";

  let {
    nodes,
    events,
    messages,
    selected,
    onselect,
  }: {
    nodes: AgentNode[];
    events: Event[];
    messages: ChatMessage[];
    selected: AgentId | null;
    onselect: (id: AgentId) => void;
  } = $props();

  const command = $derived(nodes.filter((n) => n.role !== "quality_gate"));
  const quality = $derived(nodes.filter((n) => n.role === "quality_gate"));
  const roots = $derived(command.filter((n) => n.parent_id === null));

  function countFor(id: AgentId): number {
    return messages.filter((m) => inRole(m, id)).length;
  }
</script>

{#snippet branch(node: AgentNode, depth: number)}
  {@const children = command.filter((n) => n.parent_id === node.id)}
  <div class="tree-node" class:is-child={depth > 0}>
    <RoleCard
      {node}
      {events}
      messageCount={countFor(node.id)}
      selected={selected === node.id}
      onclick={() => onselect(node.id)}
    />
    {#if children.length > 0}
      <div class="tree-children">
        {#each children as child (child.id)}
          {@render branch(child, depth + 1)}
        {/each}
      </div>
    {/if}
  </div>
{/snippet}

<div class="role-tree" aria-label="角色组织树">
  <div class="tree-section">
    <div class="tree-section-head">
      <span class="tree-section-title">
        <GitFork size={13} />
        <span>指挥树</span>
      </span>
      <span class="muted tabular">{command.length} 名成员</span>
    </div>

    {#if roots.length > 0}
      <div class="tree-roots">
        {#each roots as root (root.id)}
          {@render branch(root, 0)}
        {/each}
      </div>
    {:else}
      <div class="tree-empty">正在初始化任务角色…</div>
    {/if}
  </div>

  {#if quality.length > 0}
    <div class="tree-section quality-section">
      <div class="tree-section-head">
        <span class="tree-section-title quality">
          <ShieldCheck size={13} />
          <span>独立旁路质检</span>
        </span>
        <span class="muted tabular">{quality.length}</span>
      </div>
      <div class="quality-list">
        {#each quality as node (node.id)}
          <RoleCard
            {node}
            {events}
            messageCount={countFor(node.id)}
            selected={selected === node.id}
            onclick={() => onselect(node.id)}
          />
        {/each}
      </div>
    </div>
  {/if}
</div>

<style>
  .role-tree {
    display: flex;
    flex-direction: column;
    gap: 18px;
  }

  .tree-section {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .tree-section-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 2px;
  }

  .tree-section-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11.5px;
    font-weight: 600;
    letter-spacing: 0.03em;
    color: var(--text-muted);
    text-transform: uppercase;
  }

  .tree-section-title.quality {
    color: var(--status-info);
  }

  .tree-roots,
  .quality-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .tree-node {
    display: flex;
    flex-direction: column;
    gap: 8px;
    position: relative;
    min-width: 0;
  }

  .tree-children {
    margin-left: 14px;
    padding-left: 14px;
    border-left: 1.5px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 8px;
    position: relative;
  }

  .tree-node.is-child::before {
    content: "";
    position: absolute;
    left: -14px;
    top: 22px;
    width: 14px;
    height: 1.5px;
    background: var(--border);
  }

  .quality-section {
    padding-top: 14px;
    border-top: 1px dashed var(--border);
  }

  .tree-empty {
    padding: 20px 14px;
    text-align: center;
    font-size: 12.5px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }
</style>
