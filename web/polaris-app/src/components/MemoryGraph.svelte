<script lang="ts">
  import { untrack } from "svelte";
  import { Focus, Lock, Minus, Network, Plus } from "@lucide/svelte";
  import type { MemoryRecord } from "../lib/protocol/generated";
  import { memoryStatuses } from "../lib/i18n";
  import { layoutMemoryGraph, nodeHeight, nodeWidth, type Point } from "../lib/memoryGraph";

  let {
    records, matches, selectedId, onSelect,
  }: {
    records: MemoryRecord[];
    matches: Set<string> | null;
    selectedId: string;
    onSelect: (record: MemoryRecord) => void;
  } = $props();

  const graph = $derived(layoutMemoryGraph(records));
  const visible = $derived.by(() => {
    if (!matches) return records;
    const ids = new Set(matches);
    for (const id of matches) {
      for (const neighbor of graph.neighbors.get(id) ?? []) ids.add(neighbor);
    }
    return records.filter(({ id }) => ids.has(id));
  });
  const visibleIds = $derived(new Set(visible.map(({ id }) => id)));
  const edges = $derived(graph.edges.filter(({ from, to }) => visibleIds.has(from) && visibleIds.has(to)));
  const selectedNeighbors = $derived(graph.neighbors.get(selectedId));

  let viewport: HTMLDivElement;
  let width = $state(0);
  let height = $state(0);
  let view = $state({ x: 0, y: 0, scale: 1 });
  let drag = $state<{ id: number; startX: number; startY: number; x: number; y: number } | null>(null);

  $effect(() => {
    const canvasWidth = width;
    const canvasHeight = height;
    const positions = visible.map(({ id }) => graph.points.get(id)!);
    const focus = canvasWidth < 560 && visibleIds.has(selectedId) ? graph.points.get(selectedId) : undefined;
    untrack(() => fit(positions, canvasWidth, canvasHeight, canvasWidth < 560 ? 0.72 : 0.12, focus));
  });

  function fit(positions: Point[], canvasWidth: number, canvasHeight: number, minimumScale = 0.12, focus?: Point) {
    if (!positions.length || !canvasWidth || !canvasHeight) return;
    let left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
    for (const point of positions) {
      left = Math.min(left, point.x);
      top = Math.min(top, point.y);
      right = Math.max(right, point.x + nodeWidth);
      bottom = Math.max(bottom, point.y + nodeHeight);
    }
    const overviewScale = Math.min(1, (canvasWidth - 48) / (right - left), (canvasHeight - 72) / (bottom - top));
    const scale = Math.max(minimumScale, overviewScale);
    if (focus) {
      view = {
        x: (canvasWidth - (2 * focus.x + nodeWidth) * scale) / 2,
        y: (canvasHeight - (2 * focus.y + nodeHeight) * scale) / 2,
        scale,
      };
      return;
    }
    view = {
      x: Math.max(24, (canvasWidth - (right - left) * scale) / 2) - left * scale,
      y: Math.max(20, (canvasHeight - (bottom - top) * scale) / 2) - top * scale,
      scale,
    };
  }

  function zoom(factor: number, x = width / 2, y = height / 2) {
    const scale = Math.max(0.12, Math.min(2.4, view.scale * factor));
    const ratio = scale / view.scale;
    view = { x: x - (x - view.x) * ratio, y: y - (y - view.y) * ratio, scale };
  }

  $effect(() => {
    const element = viewport;
    function wheel(event: WheelEvent) {
      event.preventDefault();
      const rect = element.getBoundingClientRect();
      const delta = event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? height : 1);
      zoom(Math.exp(-delta * 0.002), event.clientX - rect.left, event.clientY - rect.top);
    }
    element.addEventListener("wheel", wheel, { passive: false });
    return () => element.removeEventListener("wheel", wheel);
  });

  function startDrag(event: PointerEvent) {
    if (event.button !== 0 || !(event.target instanceof Element) || event.target.closest("button")) return;
    drag = { id: event.pointerId, startX: event.clientX, startY: event.clientY, x: view.x, y: view.y };
    viewport.setPointerCapture(event.pointerId);
  }

  function moveDrag(event: PointerEvent) {
    if (drag?.id !== event.pointerId) return;
    view.x = drag.x + event.clientX - drag.startX;
    view.y = drag.y + event.clientY - drag.startY;
  }

  function endDrag(event: PointerEvent) {
    if (drag?.id === event.pointerId) drag = null;
  }

  function reveal(point: Point) {
    const x = view.x + point.x * view.scale;
    const y = view.y + point.y * view.scale;
    if (x < 8 || x + nodeWidth * view.scale > width - 8) view.x = (width - nodeWidth * view.scale) / 2 - point.x * view.scale;
    if (y < 8 || y + nodeHeight * view.scale > height - 8) view.y = (height - nodeHeight * view.scale) / 2 - point.y * view.scale;
  }

  function line(from: string, to: string) {
    const a = graph.points.get(from)!;
    const b = graph.points.get(to)!;
    const dx = b.x - a.x, dy = b.y - a.y;
    const fraction = Math.min(nodeWidth / 2 / Math.abs(dx), nodeHeight / 2 / Math.abs(dy));
    return {
      x: a.x + nodeWidth / 2 + dx * fraction,
      y: a.y + nodeHeight / 2 + dy * fraction,
      length: Math.hypot(dx, dy) * (1 - 2 * fraction),
      angle: Math.atan2(dy, dx),
    };
  }
</script>

<div
  class="viewport"
  class:dragging={drag !== null}
  role="group"
  aria-label="记忆关系图"
  bind:this={viewport}
  bind:clientWidth={width}
  bind:clientHeight={height}
  onpointerdown={startDrag}
  onpointermove={moveDrag}
  onpointerup={endDrag}
  onpointercancel={endDrag}
  onlostpointercapture={endDrag}
>
  {#if visible.length}
    <div class="scene" style:transform={`translate(${view.x}px, ${view.y}px) scale(${view.scale})`}>
      {#each edges as edge (`${edge.kind}/${edge.from}/${edge.to}`)}
        {@const geometry = line(edge.from, edge.to)}
        <span
          aria-hidden="true"
          class="edge"
          class:supersedes={edge.kind === "supersedes"}
          class:highlighted={selectedId === edge.from || selectedId === edge.to}
          style:left={`${geometry.x}px`}
          style:top={`${geometry.y}px`}
          style:width={`${geometry.length}px`}
          style:transform={`rotate(${geometry.angle}rad)`}
        ></span>
      {/each}
      {#each visible as record (record.id)}
        {@const point = graph.points.get(record.id)!}
        {@const title = record.title || "无标题"}
        <button
          type="button"
          class="node"
          class:selected={record.id === selectedId}
          class:dimmed={matches !== null && !matches.has(record.id) || !!selectedNeighbors && record.id !== selectedId && !selectedNeighbors.has(record.id)}
          data-status={record.status}
          aria-pressed={record.id === selectedId}
          title={`${title} · ${memoryStatuses[record.status] ?? record.status}`}
          style:left={`${point.x}px`}
          style:top={`${point.y}px`}
          style:width={`${nodeWidth}px`}
          style:height={`${nodeHeight}px`}
          onfocus={() => reveal(point)}
          onclick={() => onSelect(record)}
        >
          <span class="marker"></span>
          <span class="node-title">{title}</span>
          {#if record.locked}<Lock size={12} aria-label="已锁定" />{/if}
        </button>
      {/each}
    </div>
    <div class="graph-footer">
      <div class="legend">
        <span>{matches ? `${matches.size} 条匹配` : `${visible.length} 条记忆`}</span>
        {#if edges.some((edge) => edge.kind === "related")}<span><i></i> 关联</span>{/if}
        {#if edges.some((edge) => edge.kind === "supersedes")}<span><i class="dashed"></i> 替代</span>{/if}
      </div>
      <div class="zoom-control">
        <button type="button" aria-label="缩小" title="缩小" onclick={() => zoom(1 / 1.25)}><Minus size={16} /></button>
        <button type="button" aria-label="适应视图" title="适应视图" onclick={() => fit(visible.map(({ id }) => graph.points.get(id)!), width, height)}><Focus size={15} /></button>
        <button type="button" aria-label="放大" title="放大" onclick={() => zoom(1.25)}><Plus size={16} /></button>
      </div>
    </div>
  {:else}
    <div class="empty-graph">
      <Network size={25} />
      <p>{matches ? "没有匹配的记忆" : "记忆库暂无记录"}</p>
    </div>
  {/if}
</div>

<style>
  .viewport {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow: clip;
    touch-action: none;
    cursor: grab;
    background: radial-gradient(circle, var(--border) 1px, transparent 1px) 50% 50% / 19px 19px, var(--bg-canvas);
  }

  .dragging { cursor: grabbing; }
  .scene { position: absolute; top: 0; left: 0; transform-origin: 0 0; }
  .edge { position: absolute; transform-origin: 0 0; border-top: 2px solid var(--border); pointer-events: none; }
  .edge.supersedes { border-top-style: dashed; }
  .edge.supersedes::after {
    content: "";
    position: absolute;
    right: 0;
    top: -5px;
    border-left: 6px solid var(--text-muted);
    border-top: 4px solid transparent;
    border-bottom: 4px solid transparent;
  }
  .edge.highlighted { border-color: var(--accent); }

  .node {
    position: absolute;
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 8px 10px;
    cursor: pointer;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    box-shadow: var(--shadow-sm);
    color: var(--text-primary);
    text-align: left;
  }
  .node:hover, .node:focus-visible, .node.selected {
    opacity: 1;
    border-color: var(--accent);
    background: color-mix(in srgb, var(--accent) 8%, var(--bg-surface));
    z-index: 1;
  }
  .node.selected { box-shadow: 0 0 0 3px color-mix(in srgb, var(--accent) 19%, transparent); }
  .node.dimmed:not(.selected):not(:hover):not(:focus-visible) { opacity: 0.57; }
  .marker { width: 7px; height: 7px; flex: 0 0 7px; border-radius: 50%; background: var(--accent); }
  .node[data-status="tentative"] .marker { background: var(--status-warn); }
  .node[data-status="conflict"] .marker { background: var(--status-danger); }
  .node[data-status="archived"] .marker, .node[data-status="deleted"] .marker { background: var(--text-muted); }
  .node-title {
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    overflow: hidden;
    white-space: normal;
    overflow-wrap: anywhere;
    font-size: 12.5px;
    line-height: 1.35;
    font-weight: 600;
  }

  .graph-footer {
    position: absolute;
    inset: auto 12px 12px;
    display: flex;
    justify-content: space-between;
    align-items: end;
    gap: 8px;
    pointer-events: none;
  }
  .legend, .zoom-control {
    background: var(--bg-surface);
    border-radius: var(--radius-md);
    border: 1px solid var(--border-subtle);
    box-shadow: var(--shadow-sm);
    display: flex;
    align-items: center;
  }
  .legend { padding: 6px 8px; gap: 10px; flex-wrap: wrap; font-size: 11px; color: var(--text-secondary); }
  .legend i { display: inline-block; width: 12px; border-top: 2px solid var(--text-muted); vertical-align: middle; }
  .legend i.dashed { border-top-style: dashed; }
  .zoom-control { pointer-events: auto; padding: 2px; flex-shrink: 0; }
  .zoom-control button { padding: 5px; border: 0; box-shadow: none; background: transparent; }
  .zoom-control button:hover { background: var(--bg-surface-2); }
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
</style>
