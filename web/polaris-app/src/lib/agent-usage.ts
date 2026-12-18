import { i18n, t } from "./i18n";
import type { AgentUsageBucket, AgentUsageGroup } from "./protocol/generated";

export type QuotaTone = "ok" | "warn" | "danger" | "unknown";

export function quotaTone(remaining: number | null | undefined): QuotaTone {
  if (remaining === null || remaining === undefined) return "unknown";
  if (remaining <= 0.15) return "danger";
  if (remaining <= 0.4) return "warn";
  return "ok";
}

export function groupQuotaTone(group: AgentUsageGroup): QuotaTone {
  let lowest: number | null = null;
  for (const bucket of group.buckets) {
    if (bucket.remaining_fraction === null) continue;
    if (lowest === null || bucket.remaining_fraction < lowest) {
      lowest = bucket.remaining_fraction;
    }
  }
  return quotaTone(lowest);
}

function isFiveHourBucket(name: string): boolean {
  const trimmed = name.trim();
  return /^5\s*-?\s*h(our)?s?$/i.test(trimmed) || /5\s*小时/.test(trimmed);
}

export function primaryBucket(group: AgentUsageGroup): AgentUsageBucket | undefined {
  return (
    group.buckets.find((bucket) => isFiveHourBucket(bucket.name)) ??
    group.buckets.find((bucket) => bucket.remaining_fraction !== null) ??
    group.buckets[0]
  );
}

export function shortBucketLabel(name: string): string {
  const trimmed = name.trim();
  if (isFiveHourBucket(trimmed)) return "5h";
  if (/^week(ly)?$/i.test(trimmed) || trimmed === "每周") return t("usage.bucket.weekly");
  if (/^(day|daily|24\s*h(our)?s?)$/i.test(trimmed) || trimmed === "每日" || trimmed === "每天") {
    return t("usage.bucket.daily");
  }
  return trimmed;
}

export function detailedPercent(value: number | null, locale = i18n.locale): string {
  if (value === null) return t("common.unknown");
  if (value === 0) return "0%";
  if (value > 0 && value < 0.001) return "<0.1%";
  if (value < 1 && value > 0.999) return ">99.9%";
  return new Intl.NumberFormat(locale, {
    style: "percent",
    maximumFractionDigits: 1,
  }).format(value);
}

export function compactPercent(value: number | null): string {
  if (value === null) return "—";
  if (value <= 0) return "0%";
  if (value < 0.01) return "<1%";
  if (value < 1 && value > 0.99) return ">99%";
  return `${Math.round(value * 100)}%`;
}

export const AGENT_USAGE_STALE_MS = 60_000;
export const AGENT_USAGE_POLL_MS = 3 * 60_000;

export function hasElapsedResetWindow(
  groups: AgentUsageGroup[],
  updatedAt: number | undefined,
  nowMs = Date.now(),
): boolean {
  if (updatedAt === undefined) return false;
  for (const group of groups) {
    for (const bucket of group.buckets) {
      if (!bucket.reset_time) continue;
      const target = Date.parse(bucket.reset_time);
      if (!Number.isNaN(target) && updatedAt < target && target <= nowMs) {
        return true;
      }
    }
  }
  return false;
}

export function isAgentUsageStale(
  entry:
    | {
        status: string;
        groups: AgentUsageGroup[];
        updatedAt?: number;
        attemptedAt?: number;
      }
    | undefined,
  nowMs = Date.now(),
  ttlMs = AGENT_USAGE_STALE_MS,
): boolean {
  if (!entry || entry.status === "idle") return true;
  if (entry.status === "loading") return false;
  if (entry.status === "failed") {
    const lastAttempt = entry.attemptedAt ?? entry.updatedAt;
    return lastAttempt === undefined || nowMs - lastAttempt >= ttlMs;
  }
  if (entry.updatedAt === undefined) return true;
  if (hasElapsedResetWindow(entry.groups, entry.updatedAt, nowMs)) return true;
  return nowMs - entry.updatedAt >= ttlMs;
}

export function formatResetCountdown(resetTime: string | null | undefined, nowMs = Date.now()): string | null {
  if (!resetTime) return null;
  const target = Date.parse(resetTime);
  if (Number.isNaN(target)) return null;
  const diffMs = target - nowMs;
  if (diffMs <= 60_000) return t("usage.resetSoon");
  const totalMins = Math.ceil(diffMs / 60_000);
  if (totalMins < 60) return `${totalMins}m`;
  if (totalMins < 24 * 60) {
    const hours = Math.floor(totalMins / 60);
    const mins = totalMins % 60;
    return mins ? `${hours}h ${mins}m` : `${hours}h`;
  }
  const days = Math.floor(totalMins / (24 * 60));
  const hours = Math.floor((totalMins % (24 * 60)) / 60);
  return hours ? `${days}d ${hours}h` : `${days}d`;
}
