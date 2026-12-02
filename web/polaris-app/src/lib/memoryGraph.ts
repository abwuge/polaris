import type { MemoryRecord } from "./protocol/generated";

export const nodeWidth = 176;
export const nodeHeight = 56;
const columnWidth = 212;
const rowHeight = 96;

export type Point = { x: number; y: number };

export function layoutMemoryGraph(records: readonly MemoryRecord[]) {
  const entries = new Map(records.map((record) => [record.id, record]));
  const neighbors = new Map(records.map(({ id }) => [id, new Set<string>()]));
  const edges: { from: string; to: string; kind: "related" | "supersedes" }[] = [];
  for (const record of entries.values()) {
    for (const [kind, ids] of [
      ["related", record.related_ids],
      ["supersedes", record.supersedes],
    ] as const) {
      for (const id of new Set(ids)) {
        if (id === record.id || !entries.has(id)) continue;
        if (kind === "related" && id < record.id && entries.get(id)?.related_ids.includes(record.id)) continue;
        edges.push({ from: record.id, to: id, kind });
        neighbors.get(record.id)!.add(id);
        neighbors.get(id)!.add(record.id);
      }
    }
  }

  // Group by real edges and walk neighbors in a stable order.
  const order = [...entries.keys()].sort((a, b) =>
    neighbors.get(b)!.size - neighbors.get(a)!.size || a.localeCompare(b)
  );
  const components: string[][] = [];
  const visited = new Set<string>();
  for (const id of order) {
    if (visited.has(id)) continue;
    const component = [id];
    visited.add(id);
    for (let cursor = 0; cursor < component.length; cursor += 1) {
      for (const neighbor of [...neighbors.get(component[cursor])!].sort()) {
        if (visited.has(neighbor)) continue;
        visited.add(neighbor);
        component.push(neighbor);
      }
    }
    components.push(component);
  }

  // Pack connected components in rows while keeping disconnected records visible.
  const columns = Math.max(1, Math.ceil(Math.sqrt(records.length * 1.25)));
  const points = new Map<string, Point>();
  let column = 0;
  let row = 0;
  let shelfHeight = 0;
  for (const component of components.sort((a, b) => b.length - a.length)) {
    const width = Math.min(columns, Math.ceil(Math.sqrt(component.length * 1.25)));
    if (column + width > columns) {
      column = 0;
      row += shelfHeight;
      shelfHeight = 0;
    }
    component.forEach((id, index) => {
      const level = Math.floor(index / width);
      points.set(id, {
        x: (column + index % width) * columnWidth + (level % 2) * 14,
        y: (row + level) * rowHeight + (index % 2) * 10,
      });
    });
    column += width;
    shelfHeight = Math.max(shelfHeight, Math.ceil(component.length / width));
  }
  return { points, edges, neighbors };
}
