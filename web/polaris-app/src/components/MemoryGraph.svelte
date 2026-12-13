<script lang="ts">
  import { untrack } from "svelte";
  import { Focus, Minus, Network, Plus, RotateCcw } from "@lucide/svelte";
  import type { MemoryRecord, MemoryUsage } from "../lib/protocol/generated";
  import { memoryStatusLabel, t } from "../lib/i18n";
  import {
    computeCurvedEdge,
    countMemoryRecalls,
    layoutMemoryGraph,
    splitGraphLabel,
    type MemoryNodeLayout,
    type Point,
  } from "../lib/memoryGraph";

  let {
    records,
    usages = [],
    matches,
    selectedId,
    onSelect,
  }: {
    records: MemoryRecord[];
    usages?: MemoryUsage[];
    matches: Set<string> | null;
    selectedId: string;
    onSelect: (record: MemoryRecord) => void;
  } = $props();

  const recallCounts = $derived(countMemoryRecalls(usages));
  let cachedLayoutKey = "";
  let cachedGraph: ReturnType<typeof layoutMemoryGraph> | null = null;
  const graph = $derived.by(() => {
    const key = JSON.stringify(records.map((r) => [r.id, r.version, recallCounts.get(r.id) ?? 0]));
    if (cachedGraph && key === cachedLayoutKey) return cachedGraph;
    cachedLayoutKey = key;
    cachedGraph = layoutMemoryGraph(records, recallCounts);
    return cachedGraph;
  });

  const visible = $derived.by(() => {
    if (!matches) return records;
    const ids = new Set(matches);
    for (const id of matches) {
      for (const neighbor of graph.neighbors.get(id) ?? []) ids.add(neighbor);
    }
    return records.filter(({ id }) => ids.has(id));
  });
  const visibleIds = $derived(new Set(visible.map(({ id }) => id)));
  const edges = $derived(
    graph.edges.filter(({ from, to }) => visibleIds.has(from) && visibleIds.has(to)),
  );

  let viewport: HTMLDivElement;
  let width = $state(0);
  let height = $state(0);
  let view = $state({ x: 0, y: 0, scale: 1 });
  let hoveredId = $state("");
  let manualPositions = $state<Record<string, Point>>({});
  let draggingNodeId = $state("");

  type PanState = {
    kind: "pan";
    pointerId: number;
    startX: number;
    startY: number;
    originX: number;
    originY: number;
  };

  type NodeDragState = {
    kind: "node";
    pointerId: number;
    record: MemoryRecord;
    startX: number;
    startY: number;
    originX: number;
    originY: number;
    moved: boolean;
  };

  let interaction = $state<PanState | NodeDragState | null>(null);

  const hasManualPositions = $derived(
    Object.keys(manualPositions).some((id) => visibleIds.has(id)),
  );

  const activeId = $derived(hoveredId || selectedId);
  const activeNeighbors = $derived(activeId ? graph.neighbors.get(activeId) : undefined);
  const hoveredRecord = $derived(
    hoveredId ? visible.find((record) => record.id === hoveredId) ?? null : null,
  );
  const hoveredNode = $derived(hoveredId ? graph.nodes.get(hoveredId) ?? null : null);

  function nodePos(id: string): MemoryNodeLayout {
    const base = graph.nodes.get(id)!;
    const manual = manualPositions[id];
    return manual ? { ...base, x: manual.x, y: manual.y } : base;
  }

  const visibleClusters = $derived.by(() => {
    if (graph.clusters.length < 2) return [];
    const byScope = new Map<string, MemoryNodeLayout[]>();
    for (const record of visible) {
      const pos = nodePos(record.id);
      const list = byScope.get(pos.scope);
      if (list) list.push(pos);
      else byScope.set(pos.scope, [pos]);
    }
    if (byScope.size < 2) return [];
    return graph.clusters
      .map((cluster) => {
        const members = byScope.get(cluster.scope);
        if (!members || members.length < 2) return null;
        let gx = 0;
        let gy = 0;
        for (const m of members) {
          gx += m.x;
          gy += m.y;
        }
        gx /= members.length;
        gy /= members.length;
        let maxR = 0;
        for (const m of members) {
          maxR = Math.max(maxR, Math.hypot(m.x - gx, m.y - gy) + m.radius);
        }
        return {
          ...cluster,
          x: gx,
          y: gy,
          radius: maxR + 34,
          count: members.length,
        };
      })
      .filter((item): item is NonNullable<typeof item> => item !== null);
  });

  // Sort nodes so salient, hovered, and selected nodes render cleanly on top.
  const orderedVisible = $derived.by(() =>
    [...visible].sort((a, b) => {
      const rank = (id: string) =>
        id === draggingNodeId
          ? 4
          : id === hoveredId
            ? 3
            : id === selectedId
              ? 2
              : activeNeighbors?.has(id)
                ? 1
                : 0;
      const diff = rank(a.id) - rank(b.id);
      if (diff !== 0) return diff;
      return (graph.nodes.get(a.id)?.salience ?? 0) - (graph.nodes.get(b.id)?.salience ?? 0);
    }),
  );

  // Auto-fit when viewport dimensions or visible record set change.
  const visibleSignature = $derived(visible.map((r) => r.id).join("|"));
  $effect(() => {
    const canvasWidth = width;
    const canvasHeight = height;
    const _sig = visibleSignature;
    const focus =
      canvasWidth < 560 && visibleIds.has(selectedId) ? nodePos(selectedId) : undefined;
    untrack(() => {
      const nodes = visible.map(({ id }) => nodePos(id));
      fit(nodes, canvasWidth, canvasHeight, canvasWidth < 560 ? 0.65 : 0.18, focus);
    });
  });

  function fit(
    nodes: MemoryNodeLayout[],
    canvasWidth: number,
    canvasHeight: number,
    minimumScale = 0.18,
    focus?: MemoryNodeLayout,
  ) {
    if (!nodes.length || !canvasWidth || !canvasHeight) return;
    let left = Infinity;
    let top = Infinity;
    let right = -Infinity;
    let bottom = -Infinity;
    for (const node of nodes) {
      const labelHalf = 74;
      const labelBottom = node.radius + 42;
      left = Math.min(left, node.x - Math.max(node.radius + 16, labelHalf));
      right = Math.max(right, node.x + Math.max(node.radius + 16, labelHalf));
      top = Math.min(top, node.y - node.radius - 22);
      bottom = Math.max(bottom, node.y + labelBottom);
    }
    for (const cluster of visibleClusters) {
      left = Math.min(left, cluster.x - cluster.radius - 10);
      right = Math.max(right, cluster.x + cluster.radius + 10);
      top = Math.min(top, cluster.y - cluster.radius - 28);
      bottom = Math.max(bottom, cluster.y + cluster.radius + 12);
    }
    const spanX = Math.max(120, right - left);
    const spanY = Math.max(120, bottom - top);
    const overviewScale = Math.min(
      1.15,
      (canvasWidth - 48) / spanX,
      (canvasHeight - 82) / spanY,
    );
    const scale = Math.max(minimumScale, overviewScale);
    if (focus) {
      view = {
        x: canvasWidth / 2 - focus.x * scale,
        y: canvasHeight / 2 - focus.y * scale,
        scale,
      };
      return;
    }
    const centerX = (left + right) / 2;
    const centerY = (top + bottom) / 2;
    view = {
      x: canvasWidth / 2 - centerX * scale,
      y: (canvasHeight - 20) / 2 - centerY * scale,
      scale,
    };
  }

  function zoom(factor: number, x = width / 2, y = height / 2) {
    const scale = Math.max(0.18, Math.min(2.8, view.scale * factor));
    const ratio = scale / view.scale;
    view = {
      x: x - (x - view.x) * ratio,
      y: y - (y - view.y) * ratio,
      scale,
    };
  }

  $effect(() => {
    const element = viewport;
    function wheel(event: WheelEvent) {
      event.preventDefault();
      const rect = element.getBoundingClientRect();
      const delta =
        event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? height : 1);
      zoom(Math.exp(-delta * 0.0018), event.clientX - rect.left, event.clientY - rect.top);
    }
    element.addEventListener("wheel", wheel, { passive: false });
    return () => element.removeEventListener("wheel", wheel);
  });

  function startPan(event: PointerEvent) {
    if (event.button !== 0 || !(event.target instanceof Element)) return;
    if (event.target.closest("[data-graph-node]") || event.target.closest("button")) return;
    interaction = {
      kind: "pan",
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      originX: view.x,
      originY: view.y,
    };
    viewport.setPointerCapture(event.pointerId);
  }

  function startNodePointer(event: PointerEvent, record: MemoryRecord) {
    if (event.button !== 0) return;
    event.stopPropagation();
    const pos = nodePos(record.id);
    interaction = {
      kind: "node",
      pointerId: event.pointerId,
      record,
      startX: event.clientX,
      startY: event.clientY,
      originX: pos.x,
      originY: pos.y,
      moved: false,
    };
    viewport.setPointerCapture(event.pointerId);
  }

  function movePointer(event: PointerEvent) {
    if (!interaction || interaction.pointerId !== event.pointerId) return;
    const dx = event.clientX - interaction.startX;
    const dy = event.clientY - interaction.startY;
    if (interaction.kind === "pan") {
      view.x = interaction.originX + dx;
      view.y = interaction.originY + dy;
      return;
    }
    if (!interaction.moved && Math.hypot(dx, dy) >= 4) {
      interaction.moved = true;
      draggingNodeId = interaction.record.id;
    }
    if (interaction.moved) {
      manualPositions = {
        ...manualPositions,
        [interaction.record.id]: {
          x: interaction.originX + dx / view.scale,
          y: interaction.originY + dy / view.scale,
        },
      };
    }
  }

  function endPointer(event: PointerEvent) {
    if (!interaction || interaction.pointerId !== event.pointerId) return;
    const finished = interaction;
    interaction = null;
    draggingNodeId = "";
    if (finished.kind === "node" && !finished.moved) {
      onSelect(finished.record);
      reveal(nodePos(finished.record.id));
    }
  }

  function cancelPointer(event: PointerEvent) {
    if (!interaction || interaction.pointerId !== event.pointerId) return;
    interaction = null;
    draggingNodeId = "";
  }

  function reveal(node: MemoryNodeLayout) {
    const screenX = view.x + node.x * view.scale;
    const screenY = view.y + node.y * view.scale;
    const margin = Math.max(42, (node.radius + 24) * view.scale);
    if (screenX < margin || screenX > width - margin) {
      view.x = width / 2 - node.x * view.scale;
    }
    if (screenY < margin || screenY > height - margin - 32) {
      view.y = height / 2 - node.y * view.scale;
    }
  }

  function resetLayout() {
    manualPositions = {};
    const nodes = visible.map(({ id }) => graph.nodes.get(id)!);
    fit(nodes, width, height);
  }

  function handleNodeKeydown(event: KeyboardEvent, record: MemoryRecord) {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      onSelect(record);
      reveal(nodePos(record.id));
    }
  }

  function coreRadius(node: MemoryNodeLayout, record: MemoryRecord): number {
    const conf = Math.max(0, Math.min(1, Number.isFinite(record.confidence) ? record.confidence : 0.5));
    return Math.max(3.2, node.radius * (0.34 + conf * 0.36));
  }

  function coreOpacity(record: MemoryRecord): number {
    const conf = Math.max(0, Math.min(1, Number.isFinite(record.confidence) ? record.confidence : 0.5));
    return 0.48 + conf * 0.46;
  }

  function nodeDimmed(record: MemoryRecord): boolean {
    const id = record.id;
    if (id === selectedId || id === hoveredId || id === draggingNodeId) return false;
    if (activeNeighbors && !activeNeighbors.has(id)) return true;
    if (matches !== null && !matches.has(id) && !activeNeighbors) return true;
    return false;
  }

  function labelOpacity(node: MemoryNodeLayout, record: MemoryRecord): number {
    const id = record.id;
    if (id === selectedId || id === hoveredId || id === draggingNodeId) return 1;
    if (activeNeighbors?.has(id)) return 0.94;
    if (matches?.has(id)) return 0.96;
    if (activeNeighbors) return 0.24;
    if (record.status === "archived" || record.status === "deleted") {
      return view.scale < 0.65 ? 0.18 : 0.5;
    }
    if (view.scale < 0.52 && node.salience < 0.55) {
      return Math.max(0.16, (view.scale - 0.22) * 2.2);
    }
    return 0.78 + node.salience * 0.2;
  }
</script>

<div
  class="viewport"
  class:panning={interaction?.kind === "pan"}
  class:dragging-node={draggingNodeId !== ""}
  role="group"
  aria-label={t("graph.label")}
  bind:this={viewport}
  bind:clientWidth={width}
  bind:clientHeight={height}
  onpointerdown={startPan}
  onpointermove={movePointer}
  onpointerup={endPointer}
  onpointercancel={cancelPointer}
  onlostpointercapture={cancelPointer}
  ondblclick={(event) => {
    if (event.target instanceof Element && !event.target.closest("[data-graph-node]") && !event.target.closest("button")) {
      fit(visible.map(({ id }) => nodePos(id)), width, height);
    }
  }}
>
  {#if visible.length}
    <svg class="graph-svg" width="100%" height="100%" aria-hidden="false">
      <g class="scene" transform={`translate(${view.x}, ${view.y}) scale(${view.scale})`}>
        {#each visibleClusters as cluster (cluster.scope)}
          <g class="scope-cluster" aria-hidden="true">
            <circle
              class="cluster-aura"
              cx={cluster.x}
              cy={cluster.y}
              r={cluster.radius}
            />
            <text
              class="cluster-label"
              x={cluster.x}
              y={cluster.y - cluster.radius - 10}
              text-anchor="middle"
            >
              {cluster.label}
            </text>
          </g>
        {/each}

        <g class="edges-layer" aria-hidden="true">
          {#each edges as edge (edge.id)}
            {@const fromNode = nodePos(edge.from)}
            {@const toNode = nodePos(edge.to)}
            {@const geometry = computeCurvedEdge(fromNode, toNode, edge.curve, edge.kind === "supersedes")}
            {#if geometry}
              {@const highlighted = activeId !== "" && (activeId === edge.from || activeId === edge.to)}
              {@const dimmed = activeId !== "" && !highlighted}
              <g
                class="edge-group"
                class:supersedes={edge.kind === "supersedes"}
                class:highlighted
                class:dimmed
              >
                <path
                  class="edge-path"
                  d={geometry.path}
                  stroke-width={highlighted ? 1.85 : 1 + ((fromNode.salience + toNode.salience) * 0.28)}
                />
                {#if geometry.arrowPoints}
                  <polygon class="edge-arrow" points={geometry.arrowPoints} />
                {/if}
              </g>
            {/if}
          {/each}
        </g>

        <g class="nodes-layer">
          {#each orderedVisible as record (record.id)}
            {@const node = nodePos(record.id)}
            {@const title = record.title || t("common.untitled")}
            {@const isSelected = record.id === selectedId}
            {@const isHovered = record.id === hoveredId}
            {@const isMatch = matches !== null && matches.has(record.id)}
            {@const isDimmed = nodeDimmed(record)}
            {@const isFaded = record.status === "archived" || record.status === "deleted"}
            {@const cRadius = coreRadius(node, record)}
            {@const lines = splitGraphLabel(title, node.salience >= 0.55 ? 11.5 : 9.8)}
            {@const fontSize = Math.round((10.8 + node.salience * 2.2) * 10) / 10}
            <g
              data-graph-node={record.id}
              class="node"
              class:selected={isSelected}
              class:hovered={isHovered}
              class:matched={isMatch}
              class:dimmed={isDimmed}
              class:faded={isFaded}
              class:hub={node.salience >= 0.6 || node.degree >= 3}
              data-status={record.status}
              role="button"
              tabindex="0"
              aria-pressed={isSelected}
              aria-label={node.degree ? t("graph.nodeAriaWithDegree", { title, status: memoryStatusLabel(record.status), degree: node.degree }) : t("graph.nodeAria", { title, status: memoryStatusLabel(record.status) })}
              transform={`translate(${node.x}, ${node.y})`}
              onpointerdown={(event) => startNodePointer(event, record)}
              onpointerenter={() => (hoveredId = record.id)}
              onpointerleave={() => {
                if (hoveredId === record.id) hoveredId = "";
              }}
              onfocus={() => {
                hoveredId = record.id;
                reveal(node);
              }}
              onblur={() => {
                if (hoveredId === record.id) hoveredId = "";
              }}
              onkeydown={(event) => handleNodeKeydown(event, record)}
            >
              <title>{title} · {memoryStatusLabel(record.status)}</title>

              <circle class="hit-area" r={Math.max(node.radius + 11, 22)} />

              {#if isSelected}
                <circle class="selection-aura" r={node.radius + 10} />
                <circle class="selection-ring" r={node.radius + 4.5} />
              {:else if isMatch}
                <circle class="match-ring" r={node.radius + 4.5} />
              {:else if node.salience >= 0.62 || node.degree >= 3}
                <circle class="orbit-ring" r={node.radius + 5} />
              {/if}

              {#if record.locked}
                <circle class="lock-ring" r={node.radius + 2.8} />
              {/if}

              <circle
                class="membrane"
                r={node.radius}
                stroke-width={isSelected || isHovered ? 1.7 : 1.15 + node.salience * 0.4}
              />

              {#if record.status === "conflict"}
                {@const d = Math.max(3.6, cRadius * 0.76)}
                <rect
                  class="core-conflict"
                  x={-d}
                  y={-d}
                  width={d * 2}
                  height={d * 2}
                  rx="1"
                  transform="rotate(45)"
                />
              {:else if isFaded}
                <circle class="core-faded" r={Math.max(2.6, node.radius * 0.28)} />
              {:else if record.inference}
                <circle
                  class="core-inference"
                  r={cRadius * 0.85}
                  stroke-opacity={coreOpacity(record)}
                />
                <circle class="core-pin" r={Math.max(1.6, node.radius * 0.1)} />
              {:else if record.status === "tentative"}
                <circle
                  class="core-tentative"
                  r={cRadius * 0.82}
                  fill-opacity={coreOpacity(record) * 0.62}
                />
              {:else}
                <circle
                  class="core-solid"
                  r={cRadius}
                  fill-opacity={isSelected || isHovered ? 0.96 : coreOpacity(record)}
                />
              {/if}

              {#if record.locked}
                {@const lx = node.radius * 0.72}
                {@const ly = -node.radius * 0.72}
                <g class="lock-badge" transform={`translate(${lx.toFixed(1)}, ${ly.toFixed(1)})`} aria-hidden="true">
                  <circle r="6" class="lock-badge-bg" />
                  <path
                    class="lock-glyph"
                    d="M -2.2 -0.4 V -1.7 A 2.2 2.2 0 0 1 2.2 -1.7 V -0.4 M -2.8 -0.4 H 2.8 V 3 H -2.8 Z"
                  />
                </g>
              {/if}

              <text
                class="node-label"
                class:strong={node.salience >= 0.55 || isSelected || isHovered}
                y={node.radius + 14}
                text-anchor="middle"
                font-size={fontSize}
                opacity={labelOpacity(node, record)}
              >
                {#each lines as line, lineIndex (lineIndex)}
                  <tspan x="0" dy={lineIndex === 0 ? 0 : fontSize * 1.28}>{line}</tspan>
                {/each}
              </text>
            </g>
          {/each}
        </g>
      </g>
    </svg>

    <div class="graph-footer">
      <div class="legend">
        {#if hoveredRecord && hoveredNode}
          <span class="hover-title">{hoveredRecord.title || t("common.untitled")}</span>
          <span class="legend-sep">·</span>
          <span>{memoryStatusLabel(hoveredRecord.status)}</span>
          {#if hoveredNode.degree > 0}
            <span class="legend-sep">·</span>
            <span>{t("graph.links", { count: hoveredNode.degree })}</span>
          {/if}
        {:else}
          <span>{matches ? t("graph.matchedCount", { count: matches.size }) : t("graph.memoryCount", { count: visible.length })}</span>
          {#if edges.some((edge) => edge.kind === "related")}
            <span class="legend-item">
              <svg width="16" height="10" viewBox="0 0 16 10" aria-hidden="true">
                <path d="M 1 7 Q 8 1 15 7" fill="none" stroke="currentColor" stroke-width="1.4" />
              </svg>
              {t("graph.relation")}
            </span>
          {/if}
          {#if edges.some((edge) => edge.kind === "supersedes")}
            <span class="legend-item">
              <svg width="18" height="10" viewBox="0 0 18 10" aria-hidden="true">
                <path d="M 1 7 Q 8 2 14 6" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="3 2" />
                <polygon points="17,6.8 12.2,4.2 13,8.5" fill="currentColor" />
              </svg>
              {t("graph.supersedes")}
            </span>
          {/if}
        {/if}
      </div>

      <div class="zoom-control">
        {#if hasManualPositions}
          <button type="button" aria-label={t("graph.resetLayout")} title={t("graph.resetLayout")} onclick={resetLayout}>
            <RotateCcw size={14} />
          </button>
        {/if}
        <button type="button" aria-label={t("graph.zoomOut")} title={t("graph.zoomOut")} onclick={() => zoom(1 / 1.25)}>
          <Minus size={16} />
        </button>
        <button
          type="button"
          aria-label={t("graph.fitView")}
          title={t("graph.fitView")}
          onclick={() => fit(visible.map(({ id }) => nodePos(id)), width, height)}
        >
          <Focus size={15} />
        </button>
        <button type="button" aria-label={t("graph.zoomIn")} title={t("graph.zoomIn")} onclick={() => zoom(1.25)}>
          <Plus size={16} />
        </button>
      </div>
    </div>
  {:else}
    <div class="empty-graph">
      <Network size={25} />
      <p>{matches ? t("graph.emptyMatched") : t("graph.empty")}</p>
    </div>
  {/if}
</div>

<style>
  .viewport {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow: hidden;
    touch-action: none;
    cursor: grab;
    user-select: none;
    background:
      radial-gradient(
        ellipse 72% 68% at 50% 46%,
        color-mix(in srgb, var(--bg-surface) 58%, var(--bg-canvas)) 0%,
        var(--bg-canvas) 100%
      );
  }

  .viewport.panning,
  .viewport.dragging-node {
    cursor: grabbing;
  }

  .graph-svg {
    display: block;
    width: 100%;
    height: 100%;
  }

  /* Subtle organic scope neighborhoods */
  .scope-cluster {
    pointer-events: none;
  }

  .cluster-aura {
    fill: var(--text-primary);
    fill-opacity: 0.02;
    stroke: var(--border-subtle);
    stroke-width: 1;
    stroke-dasharray: 2 7;
  }

  .cluster-label {
    fill: var(--text-muted);
    font-size: 11px;
    font-weight: 500;
    letter-spacing: 0.05em;
    opacity: 0.72;
  }

  /* Curved associative filaments */
  .edge-group {
    pointer-events: none;
    transition: opacity 0.18s ease;
  }

  .edge-path {
    fill: none;
    stroke: var(--border-strong);
    stroke-opacity: 0.56;
    stroke-linecap: round;
    transition: stroke 0.18s ease, stroke-opacity 0.18s ease, stroke-width 0.18s ease;
  }

  .edge-group.supersedes .edge-path {
    stroke-dasharray: 5 4;
    stroke-opacity: 0.66;
  }

  .edge-arrow {
    fill: var(--text-muted);
    fill-opacity: 0.85;
    transition: fill 0.18s ease, fill-opacity 0.18s ease;
  }

  .edge-group.highlighted .edge-path {
    stroke: var(--accent);
    stroke-opacity: 0.88;
  }

  .edge-group.highlighted .edge-arrow {
    fill: var(--accent);
    fill-opacity: 0.95;
  }

  .edge-group.dimmed {
    opacity: 0.15;
  }

  /* Organic circular memory nodes */
  .node {
    cursor: pointer;
    outline: none;
    transition: opacity 0.18s ease;
  }

  .node.dimmed {
    opacity: 0.32;
  }

  .node.faded:not(.selected):not(.hovered) {
    opacity: 0.54;
  }

  .node.faded.dimmed {
    opacity: 0.2;
  }

  .hit-area {
    fill: transparent;
  }

  .selection-aura {
    fill: var(--accent);
    fill-opacity: 0.09;
    pointer-events: none;
  }

  .selection-ring {
    fill: none;
    stroke: var(--accent);
    stroke-width: 1.3;
    stroke-opacity: 0.85;
    pointer-events: none;
  }

  .match-ring {
    fill: none;
    stroke: var(--accent);
    stroke-width: 1.15;
    stroke-opacity: 0.62;
    pointer-events: none;
  }

  .orbit-ring {
    fill: none;
    stroke: var(--text-primary);
    stroke-width: 0.85;
    stroke-opacity: 0.14;
    pointer-events: none;
  }

  .lock-ring {
    fill: none;
    stroke: var(--text-primary);
    stroke-width: 0.95;
    stroke-opacity: 0.34;
    pointer-events: none;
  }

  .membrane {
    fill: var(--bg-surface);
    stroke: var(--text-primary);
    stroke-opacity: 0.36;
    transition: fill 0.16s ease, stroke 0.16s ease, stroke-opacity 0.16s ease;
  }

  .node.hub .membrane {
    stroke-opacity: 0.56;
  }

  .node[data-status="tentative"] .membrane {
    stroke: var(--text-secondary);
    stroke-dasharray: 4 3;
    stroke-opacity: 0.65;
  }

  .node[data-status="conflict"] .membrane {
    stroke: var(--text-primary);
    stroke-dasharray: 3.5 2.5;
    stroke-opacity: 0.82;
  }

  .node[data-status="archived"] .membrane,
  .node[data-status="deleted"] .membrane {
    stroke: var(--text-muted);
    stroke-dasharray: 1.5 3;
    stroke-opacity: 0.55;
  }

  .node:hover .membrane,
  .node:focus-visible .membrane,
  .node.selected .membrane {
    stroke: var(--accent);
    stroke-opacity: 0.95;
    fill: color-mix(in srgb, var(--accent) 6%, var(--bg-surface));
  }

  .node:focus-visible .selection-ring,
  .node:focus-visible .membrane {
    stroke-width: 2;
  }

  .core-solid {
    fill: var(--text-primary);
    transition: fill-opacity 0.16s ease;
  }

  .core-tentative {
    fill: var(--text-secondary);
  }

  .core-inference {
    fill: none;
    stroke: var(--text-primary);
    stroke-width: 1.45;
  }

  .core-pin {
    fill: var(--text-primary);
    fill-opacity: 0.72;
  }

  .core-conflict {
    fill: var(--text-primary);
    fill-opacity: 0.88;
  }

  .core-faded {
    fill: var(--text-muted);
    fill-opacity: 0.45;
  }

  .lock-badge-bg {
    fill: var(--bg-canvas);
    stroke: var(--text-secondary);
    stroke-width: 0.9;
  }

  .lock-glyph {
    fill: none;
    stroke: var(--text-primary);
    stroke-width: 1.1;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  .node-label {
    fill: var(--text-primary);
    font-family: var(--font-sans);
    font-weight: 460;
    letter-spacing: -0.005em;
    pointer-events: none;
    paint-order: stroke;
    stroke: var(--bg-canvas);
    stroke-width: 4px;
    stroke-linejoin: round;
    transition: opacity 0.18s ease;
  }

  .node-label.strong {
    font-weight: 580;
  }

  /* Minimal floating footer */
  .graph-footer {
    position: absolute;
    inset: auto 12px 12px;
    display: flex;
    justify-content: space-between;
    align-items: end;
    gap: 10px;
    pointer-events: none;
  }

  .legend,
  .zoom-control {
    background: var(--bg-glass);
    backdrop-filter: blur(8px);
    -webkit-backdrop-filter: blur(8px);
    border-radius: var(--radius-pill);
    border: 1px solid var(--border-subtle);
    box-shadow: var(--shadow-sm);
    display: flex;
    align-items: center;
  }

  .legend {
    padding: 5px 12px;
    gap: 8px;
    max-width: min(72%, 520px);
    font-size: 11.5px;
    color: var(--text-secondary);
    white-space: nowrap;
    overflow: hidden;
  }

  .hover-title {
    color: var(--text-primary);
    font-weight: 560;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .legend-sep {
    color: var(--text-muted);
  }

  .legend-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--text-muted);
  }

  .zoom-control {
    pointer-events: auto;
    padding: 2px 3px;
    flex-shrink: 0;
    gap: 1px;
  }

  .zoom-control button {
    padding: 5px 6px;
    border: 0;
    border-radius: var(--radius-pill);
    box-shadow: none;
    background: transparent;
  }

  .zoom-control button:hover {
    background: var(--bg-surface-2);
  }

  .empty-graph {
    position: absolute;
    inset: 0;
    display: grid;
    gap: 10px;
    align-content: center;
    justify-items: center;
    color: var(--text-muted);
    cursor: default;
  }

  @media (prefers-reduced-motion: reduce) {
    .edge-group,
    .edge-path,
    .edge-arrow,
    .node,
    .membrane,
    .core-solid,
    .node-label {
      transition: none;
    }
  }
</style>
