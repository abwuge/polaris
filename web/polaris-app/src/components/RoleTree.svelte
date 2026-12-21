<script lang="ts">
  import {
    ShieldCheck,
    GitFork,
    Hash,
    Search,
    X,
    ChevronDown,
    ChevronRight,
    RotateCcw,
  } from "@lucide/svelte";
  import { SvelteSet } from "svelte/reactivity";
  import RoleCard from "./RoleCard.svelte";
  import type {
    AgentId,
    AgentNode,
    ChatMessage,
    Event,
    TaskRow,
  } from "../lib/protocol/generated";
  import { roleLabel, t, taskStatusLabel } from "../lib/i18n";
  import { inRole, memberLabel } from "../lib/chat";
  import { formatTokens } from "../lib/format";
  import { taskDisplayTitle } from "../lib/sidebar-tasks";
  import {
    buildAgentActivitySnapshots,
    countSubtreeDescendants,
    filterRoleTree,
    summarizeTeamStatuses,
    type RoleSearchMeta,
    type TeamStatusFilter,
  } from "../lib/team-insights";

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

  let statusFilter = $state<TeamStatusFilter>("all");
  let searchQuery = $state("");
  const collapsedIds = new SvelteSet<AgentId>();

  const command = $derived(nodes.filter((n) => n.role !== "quality_gate"));
  const quality = $derived(nodes.filter((n) => n.role === "quality_gate"));
  const roots = $derived(command.filter((n) => n.parent_id === null));

  const showOverview = $derived(nodes.length > 1 || tasks.length > 0);
  const showSearch = $derived(nodes.length + tasks.length >= 4);

  const activitySummary = $derived(
    buildAgentActivitySnapshots(
      events,
      new Set(nodes.map((node) => node.id)),
    ),
  );

  const statusCounts = $derived(summarizeTeamStatuses(nodes, tasks));

  const metaByAgent = $derived.by(() => {
    const map = new Map<AgentId, RoleSearchMeta>();
    for (const node of nodes) {
      const snap = activitySummary.byAgent.get(node.id);
      map.set(node.id, {
        displayName: memberLabel(nodes, node.id),
        roleLabel: roleLabel(node.role),
        model: snap?.latestModel ?? "",
        summary: generations.get(node.id)?.status || snap?.latestSummary || node.result,
      });
    }
    return map;
  });

  const filtered = $derived(
    filterRoleTree(
      nodes,
      tasks,
      statusFilter,
      searchQuery,
      metaByAgent,
      taskDisplayTitle,
    ),
  );

  const visibleRoots = $derived(
    roots.filter((root) => filtered.visibleAgentIds.has(root.id)),
  );
  const visibleQuality = $derived(
    quality.filter((node) => filtered.visibleAgentIds.has(node.id)),
  );
  const visibleCommandCount = $derived(
    command.filter((node) => filtered.visibleAgentIds.has(node.id)).length,
  );

  const statusChips = $derived.by(() => {
    const items: Array<{ key: TeamStatusFilter; label: string; count: number; tone?: string }> = [
      { key: "all", label: t("roleTree.filterAll"), count: statusCounts.total },
    ];
    if (statusCounts.running > 0 || statusFilter === "running") {
      items.push({
        key: "running",
        label: t("roleTree.filterRunning"),
        count: statusCounts.running,
        tone: "running",
      });
    }
    if (statusCounts.waiting > 0 || statusFilter === "waiting") {
      items.push({
        key: "waiting",
        label: t("roleTree.filterWaiting"),
        count: statusCounts.waiting,
        tone: "waiting",
      });
    }
    if (statusCounts.failed > 0 || statusFilter === "failed") {
      items.push({
        key: "failed",
        label: t("roleTree.filterFailed"),
        count: statusCounts.failed,
        tone: "failed",
      });
    }
    if (statusCounts.succeeded > 0 || statusFilter === "succeeded") {
      items.push({
        key: "succeeded",
        label: t("roleTree.filterSucceeded"),
        count: statusCounts.succeeded,
        tone: "succeeded",
      });
    }
    return items;
  });

  function countFor(id: AgentId): number {
    return messages.filter((m) => inRole(m, id)).length;
  }

  function toggleBranch(id: AgentId) {
    if (collapsedIds.has(id)) {
      collapsedIds.delete(id);
    } else {
      collapsedIds.add(id);
    }
  }

  function resetFilters() {
    statusFilter = "all";
    searchQuery = "";
  }
</script>

{#snippet branch(node: AgentNode, depth: number)}
  {@const children = command.filter(
    (n) => n.parent_id === node.id && filtered.visibleAgentIds.has(n.id),
  )}
  {@const independent = tasks.filter(
    (task) => task.owner?.agent_id === node.id && filtered.visibleTaskIds.has(task.id),
  )}
  {@const hasSubtree = children.length > 0 || independent.length > 0}
  {@const isExpanded =
    !hasSubtree ||
    (filtered.isFiltered && filtered.autoExpandedIds.has(node.id)) ||
    !collapsedIds.has(node.id)}
  {@const collapsedDescendantCount =
    hasSubtree && !isExpanded ? countSubtreeDescendants(command, tasks, node.id) : 0}
  {@const nodeLabel = memberLabel(nodes, node.id)}
  <div class="tree-node" class:is-child={depth > 0}>
    <div class="tree-node-row">
      <RoleCard
        {node}
        generationStatus={generations.get(node.id)?.status}
        {nodes}
        {events}
        messageCount={countFor(node.id)}
        selected={selected === node.id}
        onclick={() => onselect(node.id)}
      />
      {#if hasSubtree}
        <button
          type="button"
          class="tree-toggle"
          class:collapsed={!isExpanded}
          aria-expanded={isExpanded}
          aria-label={isExpanded
            ? t("roleTree.collapseBranch", { name: nodeLabel })
            : t("roleTree.expandBranch", { name: nodeLabel })}
          title={isExpanded
            ? t("roleTree.collapseBranch", { name: nodeLabel })
            : t("roleTree.collapsedCountTitle", { count: collapsedDescendantCount })}
          onclick={() => toggleBranch(node.id)}
        >
          {#if isExpanded}
            <ChevronDown size={12} />
          {:else}
            <ChevronRight size={12} />
            <span class="collapsed-count tabular">
              {t("roleTree.collapsedCount", { count: collapsedDescendantCount })}
            </span>
          {/if}
        </button>
      {/if}
    </div>
    {#if hasSubtree && isExpanded}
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

  {#if showOverview}
    <div class="team-overview">
      {#if activitySummary.team.total > 0}
        <div class="team-metrics">
          <span class="team-metric tabular">
            {t("roleTree.teamTokens", { tokens: formatTokens(activitySummary.team.total) })}
          </span>
          {#if activitySummary.team.cacheHitRatePct !== null && activitySummary.team.knownInput > 0}
            <span
              class="team-metric cache tabular"
              title={t("roleTree.cacheHitTitle", {
                pct: activitySummary.team.cacheHitRatePct,
                cached: formatTokens(activitySummary.team.cached),
                known: formatTokens(activitySummary.team.knownInput),
              })}
            >
              {t("roleTree.cacheHit", { pct: activitySummary.team.cacheHitRatePct })}
            </span>
          {/if}
        </div>
      {/if}

      <div class="team-filters" role="group" aria-label={t("roleTree.filterLabel")}>
        {#each statusChips as chip (chip.key)}
          <button
            type="button"
            class="filter-chip"
            class:active={statusFilter === chip.key}
            data-tone={chip.tone}
            aria-pressed={statusFilter === chip.key}
            onclick={() => (statusFilter = chip.key)}
          >
            {#if chip.tone}
              <span class="chip-dot" data-tone={chip.tone} aria-hidden="true"></span>
            {/if}
            <span>{chip.label}</span>
            <span class="chip-count tabular">{chip.count}</span>
          </button>
        {/each}
      </div>

      {#if showSearch}
        <div class="team-search">
          <span class="search-icon" aria-hidden="true"><Search size={12} /></span>
          <input
            type="search"
            class="search-input"
            aria-label={t("roleTree.searchLabel")}
            placeholder={t("roleTree.searchPlaceholder")}
            bind:value={searchQuery}
            onkeydown={(e) => {
              if (e.key === "Escape" && searchQuery) {
                e.preventDefault();
                searchQuery = "";
              }
            }}
          />
          {#if searchQuery}
            <button
              type="button"
              class="search-clear"
              aria-label={t("roleTree.clearSearch")}
              title={t("roleTree.clearSearch")}
              onclick={() => (searchQuery = "")}
            >
              <X size={12} />
            </button>
          {/if}
        </div>
      {/if}
    </div>
  {/if}

  {#if filtered.isFiltered && filtered.matchedCount === 0}
    <div class="tree-empty filter-empty">
      <p>{t("roleTree.noMatches")}</p>
      <button type="button" class="sm ghost reset-filter-btn" onclick={resetFilters}>
        <RotateCcw size={12} />
        <span>{t("roleTree.resetFilters")}</span>
      </button>
    </div>
  {:else}
    {#if !filtered.isFiltered || visibleRoots.length > 0}
      <div class="tree-section">
        <div class="tree-section-head">
          <span class="tree-section-title">
            <GitFork size={12} />
            <span>{t("roleTree.commandTree")}</span>
          </span>
          <span class="muted tabular">{filtered.isFiltered ? visibleCommandCount : command.length}</span>
        </div>

        {#if visibleRoots.length > 0}
          <div class="tree-roots">
            {#each visibleRoots as root (root.id)}
              {@render branch(root, 0)}
            {/each}
          </div>
        {:else}
          <div class="tree-empty">{t("roleTree.initializing")}</div>
        {/if}
      </div>
    {/if}

    {#if visibleQuality.length > 0}
      <div class="tree-section quality-section">
        <div class="tree-section-head">
          <span class="tree-section-title quality">
            <ShieldCheck size={12} />
            <span>{t("roleTree.qa")}</span>
          </span>
          <span class="muted tabular">{visibleQuality.length}</span>
        </div>
        <div class="quality-list">
          {#each visibleQuality as node (node.id)}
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
  {/if}
</div>

<style>
  .role-tree {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .team-overview {
    display: flex;
    flex-direction: column;
    gap: 7px;
    padding: 8px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
  }

  .team-metrics {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
  }

  .team-metric {
    display: inline-flex;
    align-items: center;
    padding: 2px 7px;
    border-radius: var(--radius-pill);
    font-size: 10.5px;
    font-weight: 550;
    color: var(--text-secondary);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .team-metric.cache {
    color: var(--status-success);
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 30%, transparent);
  }

  .team-filters {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }

  .filter-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 7px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--border-subtle);
    background: transparent;
    color: var(--text-secondary);
    font-size: 11px;
    font-weight: 500;
    line-height: 1.2;
  }

  .filter-chip:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .filter-chip.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .chip-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    flex-shrink: 0;
  }

  .chip-dot[data-tone="running"] {
    background: var(--status-running);
  }

  .chip-dot[data-tone="waiting"] {
    background: var(--status-warn);
  }

  .chip-dot[data-tone="failed"] {
    background: var(--status-danger);
  }

  .chip-dot[data-tone="succeeded"] {
    background: var(--status-success);
  }

  .chip-count {
    font-size: 10.5px;
    color: var(--text-muted);
  }

  .filter-chip.active .chip-count {
    color: var(--text-primary);
  }

  .team-search {
    position: relative;
    display: flex;
    align-items: center;
  }

  .search-icon {
    position: absolute;
    left: 8px;
    display: inline-flex;
    color: var(--text-muted);
    pointer-events: none;
  }

  .search-input {
    width: 100%;
    min-width: 0;
    height: 28px;
    padding: 4px 26px 4px 26px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border);
    background: var(--bg-input);
    color: var(--text-primary);
    font-size: 11.5px;
  }

  .search-input::placeholder {
    color: var(--text-muted);
  }

  .search-input::-webkit-search-cancel-button {
    display: none;
  }

  .search-clear {
    position: absolute;
    right: 4px;
    width: 20px;
    height: 20px;
    padding: 0;
    border: none;
    background: transparent;
    color: var(--text-muted);
    border-radius: var(--radius-xs);
  }

  .search-clear:hover:not(:disabled) {
    background: var(--bg-surface-2);
    color: var(--text-primary);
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

  .tree-node-row {
    display: flex;
    align-items: flex-start;
    gap: 3px;
    min-width: 0;
  }

  .tree-toggle {
    flex-shrink: 0;
    margin-top: 8px;
    min-width: 22px;
    height: 22px;
    padding: 0 5px;
    gap: 2px;
    border-radius: var(--radius-xs);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font-size: 10.5px;
  }

  .tree-toggle:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border-subtle);
    color: var(--text-primary);
  }

  .tree-toggle.collapsed {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-secondary);
  }

  .collapsed-count {
    font-size: 10px;
    font-weight: 600;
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

  .filter-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
  }

  .reset-filter-btn {
    border: 1px solid var(--border);
  }
</style>
