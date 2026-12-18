import { enMessages, type MessageKey } from "./en";
import { i18n, t, tDynamic } from "./store.svelte";

export { enMessages, type MessageKey } from "./en";
export type { DynamicTemplate, InstalledLocale, LocalePlugin, MessageParams } from "./types";
export {
  i18n,
  installLocalePlugin,
  removeLocalePlugin,
  restoreLocalePlugins,
  syncServerLocalePlugins,
  t,
  tDynamic,
  type ServerPluginLike,
} from "./store.svelte";

const taskKeys: Record<string, MessageKey> = {
  pending: "status.task.pending",
  created: "status.task.created",
  running: "status.task.running",
  succeeded: "status.task.succeeded",
  failed: "status.task.failed",
  halted: "status.task.halted",
  aborted: "status.task.aborted",
};

const agentKeys: Record<string, MessageKey> = {
  pending: "status.agent.pending",
  running: "status.agent.running",
  waiting: "status.agent.waiting",
  succeeded: "status.agent.succeeded",
  failed: "status.agent.failed",
  cancelled: "status.agent.cancelled",
};

const agentWaitReasonKeys: Record<string, MessageKey> = {
  subtasks: "status.agent.waiting.subtasks",
  peer_discovery: "status.agent.waiting.peer_discovery",
  merge: "status.agent.waiting.merge",
  owned_task: "status.agent.waiting.owned_task",
  quality_review: "status.agent.waiting.quality_review",
};

const deviationKeys: Record<string, MessageKey> = {
  none: "status.deviation.none",
  slight: "status.deviation.slight",
  moderate: "status.deviation.moderate",
  severe: "status.deviation.severe",
};

const memoryKeys: Record<string, MessageKey> = {
  active: "status.memory.active",
  tentative: "status.memory.tentative",
  conflict: "status.memory.conflict",
  archived: "status.memory.archived",
  deleted: "status.memory.deleted",
};

const jobKeys: Record<string, MessageKey> = {
  pending: "status.job.pending",
  running: "status.job.running",
  succeeded: "status.job.succeeded",
  completed: "status.job.completed",
  failed: "status.job.failed",
};

const effortKeys: Record<string, MessageKey> = {
  none: "effort.none",
  minimal: "effort.minimal",
  low: "effort.low",
  medium: "effort.medium",
  high: "effort.high",
  xhigh: "effort.xhigh",
  max: "effort.max",
  ultra: "effort.ultra",
  persistent: "effort.persistent",
};

const connectionDetailKeys: Record<string, MessageKey> = {
  "request timeout": "connDetail.requestTimeout",
  "connection closed": "connDetail.closed",
  "connection error": "connDetail.error",
  "websocket open timeout": "connDetail.wsTimeout",
  "websocket error": "connDetail.wsError",
  "not a polaris server": "connDetail.notPolaris",
  "URL must use http(s):// or ws(s)://": "connDetail.invalidUrl",
};

const interventionKeys: Record<string, MessageKey> = {
  allow: "intervention.allow",
  remind: "intervention.remind",
  correct: "intervention.correct",
  terminate: "intervention.terminate",
};

const roleKeys: Record<string, MessageKey> = {
  executor: "role.executor",
  quality_gate: "role.quality_gate",
  reflection: "role.reflection",
  assistant: "role.assistant",
  tech_director: "role.tech_director",
};

export function effortLabel(level: string): string {
  return Object.hasOwn(effortKeys, level) ? t(effortKeys[level]) : level;
}

export function taskStatusLabel(status: string | null | undefined): string {
  if (!status) return t("status.task.pending");
  return Object.hasOwn(taskKeys, status) ? t(taskKeys[status]) : status;
}

export function agentStatusLabel(
  status: string | null | undefined,
  waitReason?: string | null,
): string {
  if (!status) return t("status.agent.pending");
  if (
    status === "waiting" &&
    waitReason &&
    Object.hasOwn(agentWaitReasonKeys, waitReason)
  ) {
    return t(agentWaitReasonKeys[waitReason]);
  }
  return Object.hasOwn(agentKeys, status) ? t(agentKeys[status]) : status;
}

export function agentStatusDetail(
  status: string | null | undefined,
  waitReason?: string | null,
  waitTarget?: string | null,
): string {
  const label = agentStatusLabel(status, waitReason);
  const target = waitTarget?.trim();
  if (status === "waiting" && target) {
    return t("status.agent.waitingWithTarget", { label, target });
  }
  return label;
}

export function deviationLabel(level: string): string {
  return Object.hasOwn(deviationKeys, level) ? t(deviationKeys[level]) : level;
}

export function memoryStatusLabel(status: string): string {
  return Object.hasOwn(memoryKeys, status) ? t(memoryKeys[status]) : status;
}

export function jobStatusLabel(status: string): string {
  return Object.hasOwn(jobKeys, status) ? t(jobKeys[status]) : status;
}

export function connectionDetailLabel(detail: string): string {
  return Object.hasOwn(connectionDetailKeys, detail)
    ? t(connectionDetailKeys[detail])
    : tDynamic(detail);
}

export function interventionLabel(level: string): string {
  return Object.hasOwn(interventionKeys, level) ? t(interventionKeys[level]) : level;
}

export function roleLabel(role: string): string {
  return Object.hasOwn(roleKeys, role) ? t(roleKeys[role]) : role;
}

export const memoryStatuses: Record<string, string> = {
  get active() { return t("status.memory.active"); },
  get tentative() { return t("status.memory.tentative"); },
  get conflict() { return t("status.memory.conflict"); },
  get archived() { return t("status.memory.archived"); },
  get deleted() { return t("status.memory.deleted"); },
};

export function currentLocale(): string {
  return i18n.locale;
}
