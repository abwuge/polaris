import type { MemoryRecord, MemoryUsage } from "./protocol/generated";
import { t } from "./i18n";

export const minNodeRadius = 10;
export const maxNodeRadius = 28;

export type Point = { x: number; y: number };

export type MemoryNodeLayout = {
  id: string;
  x: number;
  y: number;
  radius: number;
  salience: number;
  degree: number;
  recallCount: number;
  scope: string;
};

export type MemoryEdgeLayout = {
  id: string;
  from: string;
  to: string;
  kind: "related" | "supersedes";
  curve: number;
};

export type ScopeCluster = {
  scope: string;
  label: string;
  x: number;
  y: number;
  radius: number;
  count: number;
};

export type MemoryGraphLayout = {
  nodes: Map<string, MemoryNodeLayout>;
  edges: MemoryEdgeLayout[];
  neighbors: Map<string, Set<string>>;
  clusters: ScopeCluster[];
};

const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

function hashString(input: string): number {
  let hash = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

function unitFromHash(input: string, salt = 0): number {
  const h = hashString(`${input}#${salt}`);
  return (h % 10000) / 10000;
}

function parseTimestamp(value: string): number {
  if (!value) return 0;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : 0;
}

function scopeLabel(scope: string): string {
  if (!scope || scope === "global") return t("common.global");
  const parts = scope.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? scope;
}

function charUnits(ch: string): number {
  return ch.charCodeAt(0) > 0x2e7f ? 1 : 0.56;
}

function measureUnits(text: string): number {
  let total = 0;
  for (let i = 0; i < text.length; i += 1) total += charUnits(text[i]);
  return total;
}

export function countMemoryRecalls(usages: readonly MemoryUsage[]): Map<string, number> {
  const counts = new Map<string, number>();
  for (const usage of usages) {
    for (const item of usage.packet.items) {
      counts.set(item.memory_id, (counts.get(item.memory_id) ?? 0) + 1);
    }
  }
  return counts;
}

function truncateLine(text: string, maxUnits: number): string {
  let out = "";
  let units = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    const w = charUnits(ch);
    if (units + w + 0.9 > maxUnits && out) {
      return `${out.trimEnd()}…`;
    }
    out += ch;
    units += w;
  }
  return out.trimEnd();
}

export function splitGraphLabel(title: string, maxUnits: number): string[] {
  const cleaned = (title || t("common.untitled")).trim().replace(/\s+/g, " ");
  if (!cleaned) return [t("common.untitled")];

  const totalUnits = measureUnits(cleaned);
  if (totalUnits <= maxUnits) return [cleaned];

  // Balance across two lines to avoid single-character orphan wraps.
  const targetFirst =
    totalUnits <= maxUnits * 2
      ? Math.min(maxUnits, Math.max(maxUnits * 0.56, totalUnits * 0.52))
      : maxUnits;

  let splitIndex = 0;
  let units = 0;
  let lastSpace = -1;
  for (let i = 0; i < cleaned.length; i += 1) {
    const ch = cleaned[i];
    if (ch === " ") lastSpace = i;
    const w = charUnits(ch);
    if (units + w > targetFirst && i > 0) {
      splitIndex = lastSpace > 0 && units - measureUnits(cleaned.slice(0, lastSpace)) < 3.2
        ? lastSpace
        : i;
      break;
    }
    units += w;
    splitIndex = i + 1;
  }

  const first = cleaned.slice(0, splitIndex).trimEnd();
  const rest = cleaned.slice(splitIndex).trimStart();
  if (!rest) return [first];

  const second = measureUnits(rest) <= maxUnits ? rest : truncateLine(rest, maxUnits);
  return [first, second];
}

function estimateLabelFootprint(title: string, salience: number): { halfWidth: number; height: number } {
  const maxUnits = salience >= 0.55 ? 11.5 : 9.8;
  const fontSize = 10.8 + salience * 2.2;
  const lines = splitGraphLabel(title, maxUnits);
  const widest = Math.max(...lines.map(measureUnits));
  const width = widest * fontSize + 14;
  const height = lines.length * fontSize * 1.32 + 12;
  return { halfWidth: width / 2, height };
}

export type CurvedEdgeGeometry = {
  path: string;
  startX: number;
  startY: number;
  controlX: number;
  controlY: number;
  endX: number;
  endY: number;
  arrowPoints: string;
};

export function computeCurvedEdge(
  from: { x: number; y: number; radius: number },
  to: { x: number; y: number; radius: number },
  curve: number,
  directed: boolean,
): CurvedEdgeGeometry | null {
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  const dist = Math.hypot(dx, dy);
  const endPadding = directed ? 6 : 3;
  const startPadding = 3;
  if (dist <= from.radius + to.radius + startPadding + endPadding + 2) return null;

  const midX = (from.x + to.x) / 2;
  const midY = (from.y + to.y) / 2;
  const nx = -dy / dist;
  const ny = dx / dist;
  const offset = clamp(dist * curve, -58, 58);
  const controlX = midX + nx * offset;
  const controlY = midY + ny * offset;

  const sdx = controlX - from.x;
  const sdy = controlY - from.y;
  const sLen = Math.hypot(sdx, sdy) || 1;
  const startX = from.x + (sdx / sLen) * (from.radius + startPadding);
  const startY = from.y + (sdy / sLen) * (from.radius + startPadding);

  const edx = to.x - controlX;
  const edy = to.y - controlY;
  const eLen = Math.hypot(edx, edy) || 1;
  const ux = edx / eLen;
  const uy = edy / eLen;
  const tipX = to.x - ux * (to.radius + endPadding);
  const tipY = to.y - uy * (to.radius + endPadding);
  const endX = directed ? tipX - ux * 5 : tipX;
  const endY = directed ? tipY - uy * 5 : tipY;

  let arrowPoints = "";
  if (directed) {
    const arrowLen = 7.5;
    const arrowHalfWidth = 3.8;
    const baseX = tipX - ux * arrowLen;
    const baseY = tipY - uy * arrowLen;
    const px = -uy;
    const py = ux;
    arrowPoints = `${tipX.toFixed(1)},${tipY.toFixed(1)} ${(baseX + px * arrowHalfWidth).toFixed(1)},${(baseY + py * arrowHalfWidth).toFixed(1)} ${(baseX - px * arrowHalfWidth).toFixed(1)},${(baseY - py * arrowHalfWidth).toFixed(1)}`;
  }

  return {
    path: `M ${startX.toFixed(1)} ${startY.toFixed(1)} Q ${controlX.toFixed(1)} ${controlY.toFixed(1)} ${endX.toFixed(1)} ${endY.toFixed(1)}`,
    startX,
    startY,
    controlX,
    controlY,
    endX,
    endY,
    arrowPoints,
  };
}

export function layoutMemoryGraph(
  records: readonly MemoryRecord[],
  recallCounts?: ReadonlyMap<string, number>,
): MemoryGraphLayout {
  const entries = new Map(records.map((record) => [record.id, record]));
  const neighbors = new Map(records.map(({ id }) => [id, new Set<string>()]));
  const edges: MemoryEdgeLayout[] = [];

  if (!records.length) {
    return { nodes: new Map(), edges, neighbors, clusters: [] };
  }

  const pairCounts = new Map<string, number>();
  for (const record of entries.values()) {
    for (const [kind, ids] of [
      ["related", record.related_ids],
      ["supersedes", record.supersedes],
    ] as const) {
      for (const id of new Set(ids)) {
        if (id === record.id || !entries.has(id)) continue;
        if (kind === "related" && id < record.id && entries.get(id)?.related_ids.includes(record.id)) continue;
        const pairKey = record.id < id ? `${record.id}::${id}` : `${id}::${record.id}`;
        const seen = pairCounts.get(pairKey) ?? 0;
        pairCounts.set(pairKey, seen + 1);

        const baseSign = unitFromHash(pairKey, 1) < 0.5 ? -1 : 1;
        const sign = seen % 2 === 0 ? baseSign : -baseSign;
        const magnitude = 0.075 + unitFromHash(pairKey, 2) * 0.075 + seen * 0.05;
        edges.push({
          id: `${kind}/${record.id}/${id}`,
          from: record.id,
          to: id,
          kind,
          curve: sign * magnitude,
        });
        neighbors.get(record.id)!.add(id);
        neighbors.get(id)!.add(record.id);
      }
    }
  }

  // Compute real semantic salience for each memory node.
  const times = records.map((r) => parseTimestamp(r.updated_at) || parseTimestamp(r.created_at));
  const validTimes = times.filter((t) => t > 0);
  const minTime = validTimes.length ? Math.min(...validTimes) : 0;
  const maxTime = validTimes.length ? Math.max(...validTimes) : 0;
  const timeSpan = maxTime - minTime;

  const rawScores = new Map<string, number>();
  for (let i = 0; i < records.length; i += 1) {
    const record = records[i];
    const degree = neighbors.get(record.id)!.size;
    const recalls = recallCounts?.get(record.id) ?? 0;
    const evidence = record.source_ids.length;
    const richness = Math.log1p(Math.max(0, record.content.trim().length) / 70);
    const maturity = Math.log1p(Math.max(0, record.version - 1));
    const aliases = Math.log1p(record.paths.length);
    const recency = timeSpan > 0 && times[i] > 0 ? (times[i] - minTime) / timeSpan : 0.5;
    const confidence = clamp(Number.isFinite(record.confidence) ? record.confidence : 0.5, 0, 1);
    const lockBoost = record.locked ? 0.45 : 0;
    const statusFactor =
      record.status === "archived" || record.status === "deleted"
        ? 0.62
        : record.status === "tentative"
          ? 0.82
          : record.status === "conflict"
            ? 0.96
            : 1.0;

    const raw =
      (Math.log1p(degree) * 1.65 +
        Math.log1p(evidence) * 0.78 +
        Math.log1p(recalls) * 0.68 +
        richness * 0.5 +
        maturity * 0.42 +
        aliases * 0.25 +
        recency * 0.48 +
        lockBoost) *
      (0.62 + confidence * 0.48) *
      statusFactor;
    rawScores.set(record.id, raw);
  }

  const allRaw = [...rawScores.values()];
  const minRaw = Math.min(...allRaw);
  const maxRaw = Math.max(...allRaw);
  const rawSpan = maxRaw - minRaw;

  type SimNode = {
    id: string;
    record: MemoryRecord;
    scope: string;
    x: number;
    y: number;
    vx: number;
    vy: number;
    radius: number;
    salience: number;
    degree: number;
    recallCount: number;
    faded: boolean;
    labelHalfW: number;
    labelHeight: number;
  };

  // Group scopes so related contexts form gentle landscape-balanced organic neighborhoods.
  const scopeGroups = new Map<string, MemoryRecord[]>();
  for (const record of records) {
    const scope = record.scope || "global";
    const group = scopeGroups.get(scope);
    if (group) group.push(record);
    else scopeGroups.set(scope, [record]);
  }
  const sortedScopes = [...scopeGroups.entries()].sort(
    (a, b) => b[1].length - a[1].length || a[0].localeCompare(b[0]),
  );

  const scopeAnchors = new Map<string, Point>();
  if (sortedScopes.length === 1) {
    scopeAnchors.set(sortedScopes[0][0], { x: 0, y: 0 });
  } else {
    const scopeCount = sortedScopes.length;
    const baseOrbit = 225 + Math.sqrt(records.length) * 44;
    const phase = (unitFromHash(sortedScopes[0][0], 7) - 0.5) * 0.35;
    sortedScopes.forEach(([scope, members], idx) => {
      if (scopeCount === 2) {
        const side = idx === 0 ? -1 : 1;
        scopeAnchors.set(scope, {
          x: side * baseOrbit * 0.72,
          y: side * 28,
        });
        return;
      }
      const angle = (idx / scopeCount) * Math.PI * 2 - Math.PI / 6 + phase + (unitFromHash(scope, 9) - 0.5) * 0.25;
      const dist = baseOrbit * (0.85 + Math.sqrt(members.length) * 0.08);
      scopeAnchors.set(scope, {
        x: Math.cos(angle) * dist * 1.24,
        y: Math.sin(angle) * dist * 0.78,
      });
    });
  }

  const simNodes: SimNode[] = [];
  const simById = new Map<string, SimNode>();

  for (const [scope, members] of sortedScopes) {
    const anchor = scopeAnchors.get(scope)!;
    const ordered = [...members].sort(
      (a, b) => (rawScores.get(b.id)! - rawScores.get(a.id)!) || a.id.localeCompare(b.id),
    );
    ordered.forEach((record, index) => {
      const raw = rawScores.get(record.id)!;
      const absNorm = 1 - Math.exp(-raw / 2.55);
      const relNorm = rawSpan > 0.08 ? (raw - minRaw) / rawSpan : 0.5;
      const salience =
        records.length === 1
          ? 0.58
          : clamp(absNorm * 0.52 + relNorm * 0.48, 0, 1);
      const radius = Math.round((minNodeRadius + salience * (maxNodeRadius - minNodeRadius)) * 10) / 10;
      const footprint = estimateLabelFootprint(record.title || t("common.untitled"), salience);

      const angle = index * GOLDEN_ANGLE + (unitFromHash(record.id, 3) - 0.5) * 0.65;
      const faded = record.status === "archived" || record.status === "deleted";
      const radialBase = index === 0 ? 14 : 68 + Math.sqrt(index) * 76;
      const radialJitter = 0.84 + unitFromHash(record.id, 4) * 0.36;
      const peripheralFactor = faded ? 1.28 : 1;
      const dist = radialBase * radialJitter * peripheralFactor;

      const node: SimNode = {
        id: record.id,
        record,
        scope,
        x: anchor.x + Math.cos(angle) * dist * 1.2,
        y: anchor.y + Math.sin(angle) * dist * 0.88,
        vx: 0,
        vy: 0,
        radius,
        salience,
        degree: neighbors.get(record.id)!.size,
        recallCount: recallCounts?.get(record.id) ?? 0,
        faded,
        labelHalfW: footprint.halfWidth,
        labelHeight: footprint.height,
      };
      simNodes.push(node);
      simById.set(record.id, node);
    });
  }

  // Run deterministic damped force simulation for organic associative spacing.
  const n = simNodes.length;
  if (n > 1) {
    const iterations = clamp(Math.round(13500 / Math.max(n, 45)), 75, 190);
    const repulsionCutoff = 480;
    const multiScope = sortedScopes.length > 1;

    for (let iter = 0; iter < iterations; iter += 1) {
      const progress = iter / iterations;
      const cooling = 1 - progress * 0.72;

      // 1. Pairwise soft repulsion + label-footprint collision separation.
      for (let i = 0; i < n; i += 1) {
        const a = simNodes[i];
        for (let j = i + 1; j < n; j += 1) {
          const b = simNodes[j];
          let dx = b.x - a.x;
          let dy = b.y - a.y;
          let distSq = dx * dx + dy * dy;
          if (distSq < 0.01) {
            const angle = unitFromHash(`${a.id}:${b.id}`, 5) * Math.PI * 2;
            dx = Math.cos(angle);
            dy = Math.sin(angle);
            distSq = 1;
          }
          const dist = Math.sqrt(distSq);

          if (dist < repulsionCutoff) {
            const sameScope = a.scope === b.scope;
            const repStrength = sameScope ? 1750 : 2500;
            const falloff = 1 - dist / repulsionCutoff;
            const force = (repStrength * falloff) / (distSq + 180);
            const fx = (dx / dist) * force;
            const fy = (dy / dist) * force;
            a.vx -= fx;
            a.vy -= fy;
            b.vx += fx;
            b.vy += fy;
          }

          // Circle breathing space
          const minCircleGap = a.radius + b.radius + 64;
          if (dist < minCircleGap) {
            const overlap = (minCircleGap - dist) * 0.24;
            const fx = (dx / dist) * overlap;
            const fy = (dy / dist) * overlap;
            a.vx -= fx;
            a.vy -= fy;
            b.vx += fx;
            b.vy += fy;
          }

          // Bounding-box separation for floating text labels below each orb
          const minX = a.labelHalfW + b.labelHalfW + 10;
          const minY = a.radius + b.radius + Math.max(a.labelHeight, b.labelHeight) + 12;
          const overlapX = minX - Math.abs(dx);
          const overlapY = minY - Math.abs(dy);
          if (overlapX > 0 && overlapY > 0) {
            if (overlapX < overlapY * 1.45) {
              const dirX = dx >= 0 ? 1 : -1;
              const push = overlapX * 0.16;
              a.vx -= dirX * push;
              b.vx += dirX * push;
            } else {
              const dirY = dy >= 0 ? 1 : -1;
              const push = overlapY * 0.18;
              a.vy -= dirY * push;
              b.vy += dirY * push;
            }
          }
        }
      }

      // 2. Spring attraction along real memory edges.
      for (const edge of edges) {
        const a = simById.get(edge.from);
        const b = simById.get(edge.to);
        if (!a || !b) continue;
        const dx = b.x - a.x;
        const dy = b.y - a.y;
        const dist = Math.hypot(dx, dy) || 1;
        const ideal = (a.radius + b.radius) * 2.4 + (edge.kind === "supersedes" ? 96 : 84);
        const stiffness = edge.kind === "supersedes" ? 0.062 : 0.052;
        const pull = (dist - ideal) * stiffness;
        const fx = (dx / dist) * pull;
        const fy = (dy / dist) * pull;
        a.vx += fx;
        a.vy += fy;
        b.vx -= fx;
        b.vy -= fy;
      }

      // 3. Organic gravity: salient core memories pull inward; faded/isolated memories float looser.
      for (const node of simNodes) {
        const anchor = scopeAnchors.get(node.scope)!;
        const scopePull = multiScope ? (node.faded ? 0.009 : 0.02 + node.salience * 0.014) : 0;
        if (scopePull > 0) {
          node.vx += (anchor.x - node.x) * scopePull;
          node.vy += (anchor.y - node.y) * scopePull;
        }
        const centerPull = (node.faded ? 0.0035 : 0.007 + node.salience * 0.012) * (multiScope ? 0.3 : 1);
        node.vx += -node.x * centerPull * 0.8;
        node.vy += -node.y * centerPull * 1.18;

        const speed = Math.hypot(node.vx, node.vy);
        const maxStep = 30 * cooling;
        if (speed > maxStep && speed > 0) {
          node.vx = (node.vx / speed) * maxStep;
          node.vy = (node.vy / speed) * maxStep;
        }
        node.x += node.vx;
        node.y += node.vy;
        node.vx *= 0.62;
        node.vy *= 0.62;
      }
    }

    // Final deterministic overlap relaxation passes covering both circles and floating labels.
    for (let pass = 0; pass < 14; pass += 1) {
      for (let i = 0; i < n; i += 1) {
        const a = simNodes[i];
        for (let j = i + 1; j < n; j += 1) {
          const b = simNodes[j];
          const dx = b.x - a.x;
          const dy = b.y - a.y;
          const dist = Math.hypot(dx, dy) || 0.01;
          const minGap = a.radius + b.radius + 58;
          if (dist < minGap) {
            const shift = (minGap - dist) * 0.5;
            const nx = dx / dist;
            const ny = dy / dist;
            a.x -= nx * shift;
            a.y -= ny * shift;
            b.x += nx * shift;
            b.y += ny * shift;
          }

          const minX = a.labelHalfW + b.labelHalfW + 10;
          const minY = a.radius + b.radius + Math.max(a.labelHeight, b.labelHeight) + 10;
          const overlapX = minX - Math.abs(b.x - a.x);
          const overlapY = minY - Math.abs(b.y - a.y);
          if (overlapX > 0 && overlapY > 0) {
            if (overlapX < overlapY * 1.35) {
              const dirX = b.x >= a.x ? 1 : -1;
              const shift = overlapX * 0.45;
              a.x -= dirX * shift;
              b.x += dirX * shift;
            } else {
              const dirY = b.y >= a.y ? 1 : -1;
              const shift = overlapY * 0.45;
              a.y -= dirY * shift;
              b.y += dirY * shift;
            }
          }
        }
      }
    }
  }

  // Re-center graph around origin.
  let cx = 0;
  let cy = 0;
  for (const node of simNodes) {
    cx += node.x;
    cy += node.y;
  }
  cx /= n;
  cy /= n;

  const nodes = new Map<string, MemoryNodeLayout>();
  for (const node of simNodes) {
    nodes.set(node.id, {
      id: node.id,
      x: Math.round((node.x - cx) * 10) / 10,
      y: Math.round((node.y - cy) * 10) / 10,
      radius: node.radius,
      salience: node.salience,
      degree: node.degree,
      recallCount: node.recallCount,
      scope: node.scope,
    });
  }

  // Compute subtle scope cluster descriptors when multiple scopes coexist.
  const clusters: ScopeCluster[] = [];
  if (sortedScopes.length > 1) {
    for (const [scope, members] of sortedScopes) {
      if (members.length < 2) continue;
      let gx = 0;
      let gy = 0;
      for (const m of members) {
        const pos = nodes.get(m.id)!;
        gx += pos.x;
        gy += pos.y;
      }
      gx /= members.length;
      gy /= members.length;
      let maxR = 0;
      for (const m of members) {
        const pos = nodes.get(m.id)!;
        maxR = Math.max(maxR, Math.hypot(pos.x - gx, pos.y - gy) + pos.radius);
      }
      clusters.push({
        scope,
        label: scopeLabel(scope),
        x: Math.round(gx * 10) / 10,
        y: Math.round(gy * 10) / 10,
        radius: Math.round((maxR + 36) * 10) / 10,
        count: members.length,
      });
    }
  }

  return { nodes, edges, neighbors, clusters };
}
