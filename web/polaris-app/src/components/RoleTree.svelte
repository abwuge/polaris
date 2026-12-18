<script lang="ts">
  import { ShieldCheck, GitFork, Hash } from "@lucide/svelte";
  import RoleCard from "./RoleCard.svelte";
  import type {
    AgentId,
    AgentNode,
    ChatMessage,
    Event,
    TaskRow,
  } from "../lib/protocol/generated";
  import { t, taskStatusLabel } from "../lib/i18n";
  import { inRole } from "../lib/chat";
  import { taskDisplayTitle } from "../lib/sidebar-tasks";

  let {
    nodes,
    generations,
    tasks,
    onOpenTask,
    events,
    messages,
    selected,
    activeChannel,
    groupMessageCount = 0,
    onselect,
    onselectGroup,
  }: {
    nodes: AgentNode[];
    generations: ReadonlyMap<AgentId, { status: string }>;
    tasks: TaskRow[];
    onOpenTask: (id: string) => void;
    events: Event[];
    messages: ChatMessage[];
    selected: AgentId | null;
    activeChannel: string;
    groupMessageCount?: number;
    onselect: (id: AgentId) => void;
    onselectGroup: () => void;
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
  {@const independent = tasks.filter((task) => task.owner?.agent_id === node.id)}
  <div class="tree-node" class:is-child={depth > 0}>
    <RoleCard
      {node}
      generationStatus={generations.get(node.id)?.status}
      {nodes}
      {events}
      messageCount={countFor(node.id)}
      selected={selected === node.id}
      onclick={() => onselect(node.id)}
    />
    {#if children.length > 0 || independent.length > 0}
      <div class="tree-children">
        {#each children as child (child.id)}
          {@render branch(child, depth + 1)}
        {/each}
        {#each independent as task (task.id)}
          <button type="button" class="channel-row child-task" onclick={() => onOpenTask(task.id)}>
            <span class="channel-icon"><GitFork size={13} /></span>
            <div class="channel-body">
              <div class="channel-top">
                <strong>{taskDisplayTitle(task)}</strong>
                <span class="muted">{taskStatusLabel(task.status)}</span>
              </div>
            </div>
          </button>
        {/each}
      </div>
    {/if}
  </div>
{/snippet}

<div class="role-tree" aria-label={t("roleTree.label")}>
  {#if nodes.length > 1 || activeChannel === "all"}
    <div class="tree-section">
      <button
        type="button"
        class="channel-row"
        class:selected={activeChannel === "all"}
        onclick={onselectGroup}
      >
        <span class="channel-icon"><Hash size={13} /></span>
        <div class="channel-body">
          <div class="channel-top">
            <strong>{t("ws.allMembersChat")}</strong>
            <span class="muted tabular">{t("roleTree.memberCount", { count: nodes.length })}</span>
          </div>
          {#if groupMessageCount > 0}
            <span class="channel-sub">{t("roleTree.publicMessages", { count: groupMessageCount })}</span>
          {/if}
        </div>
      </button>
    </div>
  {/if}

  <div class="tree-section">
    <div class="tree-section-head">
      <span class="tree-section-title">
        <GitFork size={12} />
        <span>{t("roleTree.commandTree")}</span>
      </span>
      <span class="muted tabular">{command.length}</span>
    </div>

    {#if roots.length > 0}
      <div class="tree-roots">
        {#each roots as root (root.id)}
          {@render branch(root, 0)}
        {/each}
      </div>
    {:else}
      <div class="tree-empty">{t("roleTree.initializing")}</div>
    {/if}
  </div>

  {#if quality.length > 0}
    <div class="tree-section quality-section">
      <div class="tree-section-head">
        <span class="tree-section-title quality">
          <ShieldCheck size={12} />
          <span>{t("roleTree.qa")}</span>
        </span>
        <span class="muted tabular">{quality.length}</span>
      </div>
      <div class="quality-list">
        {#each quality as node (node.id)}
          <RoleCard
            {node}
            generationStatus={generations.get(node.id)?.status}
            {nodes}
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
    gap: 16px;
  }

  .tree-section {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .tree-section-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 4px;
  }

  .tree-section-title {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.04em;
    color: var(--text-muted);
    text-transform: uppercase;
  }

  .tree-section-title.quality {
    color: var(--role-qa);
  }

  .channel-row {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 8px 9px;
    border-radius: var(--radius-sm);
    background: transparent;
    border: 1px solid transparent;
    text-align: left;
    white-space: normal;
  }

  .channel-row:hover {
    background: var(--bg-surface);
    border-color: var(--border-subtle);
  }

  .channel-row.selected {
    background: var(--bg-surface-2);
    border-color: var(--border);
  }

  .channel-icon {
    width: 26px;
    height: 26px;
    border-radius: 7px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    border: 1px solid var(--border-subtle);
  }

  .channel-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .channel-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .channel-top strong {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .channel-sub {
    font-size: 11px;
    color: var(--text-muted);
  }

  .tree-roots,
  .quality-list {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .tree-node {
    display: flex;
    flex-direction: column;
    gap: 3px;
    position: relative;
    min-width: 0;
  }

  .tree-children {
    margin-left: 13px;
    padding-left: 11px;
    border-left: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 3px;
    position: relative;
  }

  .tree-node.is-child::before {
    content: "";
    position: absolute;
    left: -11px;
    top: 19px;
    width: 11px;
    height: 1px;
    background: var(--border);
  }

  .quality-section {
    padding-top: 12px;
    border-top: 1px solid var(--border-subtle);
  }

  .tree-empty {
    padding: 16px 12px;
    text-align: center;
    font-size: 12px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-sm);
  }
</style>
