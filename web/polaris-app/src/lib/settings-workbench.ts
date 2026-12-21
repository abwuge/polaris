import { enMessages, type MessageKey } from "./i18n/en";
import {
  DEFAULT_SETTINGS,
  TUNING_GROUPS,
  type AppSettings,
  type RuntimeTuning,
} from "./protocol/generated";
import {
  fileFields,
  fileRange,
  inRange,
  invalidWebhookUrl,
  validReflectionTimeout,
} from "./runtime-settings";
import type { SettingsTab } from "./session.svelte";

export type EditableSettingsTab = "models" | "execution" | "memory" | "autonomous" | "runtime";

export const EDITABLE_SETTINGS_TABS: readonly EditableSettingsTab[] = [
  "models",
  "execution",
  "memory",
  "autonomous",
  "runtime",
];

export const OFFLINE_SETTINGS_TABS: readonly SettingsTab[] = ["plugins", "connection"];

export function isEditableSettingsTab(tab: SettingsTab): tab is EditableSettingsTab {
  return (EDITABLE_SETTINGS_TABS as readonly string[]).includes(tab);
}

export function settingsTabMessageKey(tab: SettingsTab): MessageKey {
  switch (tab) {
    case "models":
      return "settings.tab.models";
    case "execution":
      return "settings.tab.execution";
    case "memory":
      return "settings.tab.memory";
    case "autonomous":
      return "settings.tab.autonomous";
    case "runtime":
      return "settings.tab.runtime";
    case "plugins":
      return "settings.tab.plugins";
    case "connection":
      return "settings.tab.connection";
  }
}

function stableEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (typeof a !== "object") return false;
  return JSON.stringify(a) === JSON.stringify(b);
}

function countRecordDiffs(
  draftMap: Record<string, unknown>,
  savedMap: Record<string, unknown>,
): number {
  const keys = new Set([...Object.keys(draftMap), ...Object.keys(savedMap)]);
  let count = 0;
  for (const key of keys) {
    if (!Object.hasOwn(draftMap, key) || !Object.hasOwn(savedMap, key)) {
      count += 1;
    } else if (!stableEqual(draftMap[key], savedMap[key])) {
      count += 1;
    }
  }
  return count;
}

const TUNING_KEYS = Object.keys(DEFAULT_SETTINGS.tuning) as Array<keyof RuntimeTuning>;

export type DirtyTabCounts = Record<EditableSettingsTab, number>;

export function emptyDirtyTabCounts(): DirtyTabCounts {
  return {
    models: 0,
    execution: 0,
    memory: 0,
    autonomous: 0,
    runtime: 0,
  };
}

export function countDirtySettingsByTab(
  draft: AppSettings | null,
  saved: AppSettings | null,
): DirtyTabCounts {
  const counts = emptyDirtyTabCounts();
  if (!draft || !saved) return counts;

  // Models & Providers (including reflection role binding edited under Advanced Role Bindings)
  if (draft.primary_provider !== saved.primary_provider) counts.models += 1;
  if (draft.model_preference !== saved.model_preference) counts.models += 1;
  if (!stableEqual(draft.tech_director, saved.tech_director)) counts.models += 1;
  if (!stableEqual(draft.executor, saved.executor)) counts.models += 1;
  if (!stableEqual(draft.quality_gate, saved.quality_gate)) counts.models += 1;
  if (!stableEqual(draft.memory.reflection, saved.memory.reflection)) counts.models += 1;
  if (draft.ignore_cross_service_switch_warning !== saved.ignore_cross_service_switch_warning) {
    counts.models += 1;
  }

  // Execution & Context
  if (draft.default_workspace !== saved.default_workspace) counts.execution += 1;
  if (draft.context.enabled !== saved.context.enabled) counts.execution += 1;
  if (draft.context.keep_recent_steps !== saved.context.keep_recent_steps) counts.execution += 1;
  if (draft.context.trigger_bytes !== saved.context.trigger_bytes) counts.execution += 1;
  if (draft.files.max_file_mib !== saved.files.max_file_mib) counts.execution += 1;
  if (draft.files.max_files !== saved.files.max_files) counts.execution += 1;
  if (draft.files.max_total_mib !== saved.files.max_total_mib) counts.execution += 1;
  if (draft.task_budget.max_tokens !== saved.task_budget.max_tokens) counts.execution += 1;
  if (draft.task_budget.max_wall_clock_secs !== saved.task_budget.max_wall_clock_secs) {
    counts.execution += 1;
  }
  if (draft.task_budget.max_steps !== saved.task_budget.max_steps) counts.execution += 1;
  if (draft.default_max_revisions !== saved.default_max_revisions) counts.execution += 1;

  // Memory (excluding memory.reflection, which belongs to the Models tab)
  if (draft.memory.enabled !== saved.memory.enabled) counts.memory += 1;
  if (draft.memory.maintenance_paused !== saved.memory.maintenance_paused) counts.memory += 1;
  if (draft.memory.embedding.provider !== saved.memory.embedding.provider) counts.memory += 1;
  if (
    draft.memory.embedding.remote.credential_id !== saved.memory.embedding.remote.credential_id
  ) {
    counts.memory += 1;
  }
  if (draft.memory.embedding.remote.model !== saved.memory.embedding.remote.model) {
    counts.memory += 1;
  }
  if (draft.memory.embedding.remote.endpoint !== saved.memory.embedding.remote.endpoint) {
    counts.memory += 1;
  }
  if (draft.memory.recall_max_chars !== saved.memory.recall_max_chars) counts.memory += 1;
  if (draft.memory.reflection_max_tokens !== saved.memory.reflection_max_tokens) counts.memory += 1;
  if (draft.memory.reflection_daily_tokens !== saved.memory.reflection_daily_tokens) {
    counts.memory += 1;
  }
  if (draft.memory.reflection_timeout_secs !== saved.memory.reflection_timeout_secs) {
    counts.memory += 1;
  }
  if (!stableEqual(draft.memory.router, saved.memory.router)) counts.memory += 1;

  // Autonomous
  if (draft.autonomous.enabled !== saved.autonomous.enabled) counts.autonomous += 1;
  if (draft.autonomous.host_telemetry_enabled !== saved.autonomous.host_telemetry_enabled) {
    counts.autonomous += 1;
  }
  if (draft.autonomous.onboarding_dismissed !== saved.autonomous.onboarding_dismissed) {
    counts.autonomous += 1;
  }
  if (draft.autonomous.collaboration_mode !== saved.autonomous.collaboration_mode) {
    counts.autonomous += 1;
  }
  if (draft.autonomous.launchpad_style !== saved.autonomous.launchpad_style) {
    counts.autonomous += 1;
  }
  if (draft.autonomous.daily_token_budget !== saved.autonomous.daily_token_budget) {
    counts.autonomous += 1;
  }
  if (draft.autonomous.notification_webhook_url !== saved.autonomous.notification_webhook_url) {
    counts.autonomous += 1;
  }
  if (draft.autonomous.task_completion_webhook !== saved.autonomous.task_completion_webhook) {
    counts.autonomous += 1;
  }

  // Runtime
  for (const key of TUNING_KEYS) {
    if (draft.tuning[key] !== saved.tuning[key]) {
      counts.runtime += 1;
    }
  }
  counts.runtime += countRecordDiffs(draft.prompt_overrides, saved.prompt_overrides);
  counts.runtime += countRecordDiffs(draft.execution_overrides, saved.execution_overrides);

  return counts;
}

export function dirtySettingsTabs(counts: DirtyTabCounts): EditableSettingsTab[] {
  return EDITABLE_SETTINGS_TABS.filter((tab) => counts[tab] > 0);
}

export function totalDirtySettingsCount(counts: DirtyTabCounts): number {
  return EDITABLE_SETTINGS_TABS.reduce((sum, tab) => sum + counts[tab], 0);
}

export function invalidSettingsTabs(settings: AppSettings | null): EditableSettingsTab[] {
  if (!settings) return [];
  const invalid: EditableSettingsTab[] = [];
  if (
    fileFields.some(
      ({ key }) => !inRange(settings.files[key], fileRange(settings.files, key)),
    )
  ) {
    invalid.push("execution");
  }
  if (!validReflectionTimeout(settings.memory.reflection_timeout_secs)) {
    invalid.push("memory");
  }
  if (invalidWebhookUrl(settings.autonomous.notification_webhook_url)) {
    invalid.push("autonomous");
  }
  if (
    TUNING_GROUPS.some(({ fields }) =>
      fields.some((field) => !inRange(settings.tuning[field.key], field)),
    )
  ) {
    invalid.push("runtime");
  }
  return invalid;
}

export function discardSettingsTab(
  draft: AppSettings,
  saved: AppSettings,
  tab: EditableSettingsTab,
): AppSettings {
  const next = structuredClone(draft);
  switch (tab) {
    case "models":
      next.primary_provider = saved.primary_provider;
      next.model_preference = saved.model_preference;
      next.tech_director = structuredClone(saved.tech_director);
      next.executor = structuredClone(saved.executor);
      next.quality_gate = structuredClone(saved.quality_gate);
      next.memory.reflection = structuredClone(saved.memory.reflection);
      next.ignore_cross_service_switch_warning = saved.ignore_cross_service_switch_warning;
      break;
    case "execution":
      next.default_workspace = saved.default_workspace;
      next.task_budget = structuredClone(saved.task_budget);
      next.context = structuredClone(saved.context);
      next.files = structuredClone(saved.files);
      next.default_max_revisions = saved.default_max_revisions;
      break;
    case "memory": {
      const reflectionBinding = structuredClone(next.memory.reflection);
      next.memory = structuredClone(saved.memory);
      next.memory.reflection = reflectionBinding;
      break;
    }
    case "autonomous":
      next.autonomous = structuredClone(saved.autonomous);
      break;
    case "runtime":
      next.tuning = structuredClone(saved.tuning);
      next.prompt_overrides = structuredClone(saved.prompt_overrides);
      next.execution_overrides = structuredClone(saved.execution_overrides);
      break;
  }
  return next;
}

export type SettingsDisclosureTarget =
  | { kind: "roles" }
  | { kind: "task-limits" }
  | { kind: "memory-limits" }
  | { kind: "runtime-group"; groupKey: string; fieldKey?: string };

export interface SettingsSearchEntry {
  id: string;
  tab: SettingsTab;
  titleKey: MessageKey;
  subtitleKey?: MessageKey;
  keywordsKey?: MessageKey;
  keywords: readonly string[];
  targetSelector: string;
  focusSelector?: string;
  disclosure?: SettingsDisclosureTarget;
  isField?: boolean;
}

const STATIC_SETTINGS_ENTRIES: readonly SettingsSearchEntry[] = [
  // Connection & Appearance (also accessible offline)
  {
    id: "connection.theme",
    tab: "connection",
    titleKey: "settings.theme.title",
    keywordsKey: "settings.search.kw.theme",
    keywords: ["theme", "appearance", "dark", "light", "system", "mode", "color"],
    targetSelector: '[data-settings-anchor="theme"]',
  },
  {
    id: "connection.language",
    tab: "connection",
    titleKey: "settings.language.title",
    keywordsKey: "settings.search.kw.language",
    keywords: ["language", "locale", "i18n", "english", "translation", "ui-language"],
    targetSelector: '[data-settings-anchor="language"]',
    focusSelector: "#ui-language",
  },
  {
    id: "connection.steps",
    tab: "connection",
    titleKey: "settings.steps.title",
    subtitleKey: "settings.steps.cascadeCollapse",
    keywordsKey: "settings.search.kw.steps",
    keywords: [
      "steps",
      "tool",
      "cascade",
      "collapse",
      "fold",
      "expand",
      "cascade-collapse-steps",
    ],
    targetSelector: '[data-settings-anchor="steps"]',
    focusSelector: "#cascade-collapse-steps",
  },
  {
    id: "connection.profiles",
    tab: "connection",
    titleKey: "connection.title",
    keywordsKey: "settings.search.kw.connection",
    keywords: ["connection", "server", "remote", "local", "profile", "url", "token", "endpoint"],
    targetSelector: '[data-settings-anchor="connection"]',
  },

  // Plugins (also accessible offline)
  {
    id: "plugins.manage",
    tab: "plugins",
    titleKey: "settings.tab.plugins",
    keywordsKey: "settings.search.kw.plugins",
    keywords: [
      "plugins",
      "extension",
      "install",
      "locale",
      "embedding",
      "agent",
      "provider",
      "zip",
    ],
    targetSelector: '[data-settings-anchor="plugins"]',
  },

  // Models & Providers
  {
    id: "models.primary",
    tab: "models",
    titleKey: "primaryModel.title",
    keywordsKey: "settings.search.kw.primaryModel",
    keywords: ["primary", "model", "default", "provider", "catalog", "pricing", "primary_provider"],
    targetSelector: '[data-settings-anchor="primary-model"]',
  },
  {
    id: "models.providers",
    tab: "models",
    titleKey: "settings.search.item.providers",
    keywordsKey: "settings.search.kw.providers",
    keywords: [
      "provider",
      "providers",
      "api",
      "key",
      "account",
      "login",
      "oauth",
      "quota",
      "usage",
      "connect",
    ],
    targetSelector: '[data-settings-anchor="providers"]',
  },
  {
    id: "models.roles",
    tab: "models",
    titleKey: "settings.advancedRoles",
    keywordsKey: "settings.search.kw.roles",
    keywords: [
      "roles",
      "binding",
      "tech_director",
      "executor",
      "quality_gate",
      "reflection",
      "model_preference",
      "reasoning",
      "effort",
    ],
    targetSelector: '[data-settings-anchor="advanced-roles"]',
    disclosure: { kind: "roles" },
  },
  {
    id: "models.crossServiceWarning",
    tab: "models",
    titleKey: "runtimeModel.settingsWarnCrossService",
    subtitleKey: "settings.advancedRoles",
    keywordsKey: "settings.search.kw.crossService",
    keywords: [
      "cross",
      "service",
      "switch",
      "warning",
      "ignore_cross_service_switch_warning",
      "provider",
    ],
    targetSelector: '[data-settings-anchor="cross-service-warning"]',
    focusSelector: "#warn-cross-service-model-switch",
    disclosure: { kind: "roles" },
  },

  // Execution & Context
  {
    id: "execution.workspace",
    tab: "execution",
    titleKey: "settings.workspace.defaultDir",
    subtitleKey: "settings.workspace.title",
    keywordsKey: "settings.search.kw.workspace",
    keywords: ["workspace", "directory", "folder", "path", "default_workspace", "repo"],
    targetSelector: '[data-settings-anchor="workspace"]',
    focusSelector: "#default-ws",
  },
  {
    id: "execution.notifications",
    tab: "execution",
    titleKey: "taskNotify.title",
    keywordsKey: "settings.search.kw.notifications",
    keywords: [
      "notification",
      "notifications",
      "sound",
      "tone",
      "chime",
      "volume",
      "dock",
      "bounce",
      "alert",
      "bell",
    ],
    targetSelector: '[data-settings-anchor="task-notifications"]',
  },
  {
    id: "execution.context",
    tab: "execution",
    titleKey: "context.title",
    keywordsKey: "settings.search.kw.context",
    keywords: [
      "context",
      "compact",
      "auto_compact",
      "keep_recent_steps",
      "trigger_bytes",
      "window",
      "history",
    ],
    targetSelector: '[data-settings-anchor="context-files"] section.settings-card:first-of-type',
    focusSelector: "#ctx-keep-steps",
  },
  {
    id: "execution.files",
    tab: "execution",
    titleKey: "context.files.title",
    keywordsKey: "settings.search.kw.files",
    keywords: [
      "files",
      "attachment",
      "attachments",
      "max_file_mib",
      "max_files",
      "max_total_mib",
      "upload",
      "size",
      "mib",
    ],
    targetSelector: '[data-settings-anchor="context-files"] section.settings-card:nth-of-type(2)',
    focusSelector: "#files-max-file-mib",
  },
  {
    id: "execution.taskLimits",
    tab: "execution",
    titleKey: "settings.limits.title",
    keywordsKey: "settings.search.kw.taskLimits",
    keywords: [
      "budget",
      "limits",
      "task_budget",
      "max_tokens",
      "max_wall_clock_secs",
      "max_steps",
      "default_max_revisions",
      "retry",
      "retries",
      "duration",
      "tokens",
      "steps",
    ],
    targetSelector: '[data-settings-anchor="task-limits"]',
    disclosure: { kind: "task-limits" },
  },

  // Autonomous
  {
    id: "autonomous.collaboration",
    tab: "autonomous",
    titleKey: "autonomous.settings.title",
    subtitleKey: "autonomous.settings.collaborationMode",
    keywordsKey: "settings.search.kw.autonomous",
    keywords: [
      "autonomous",
      "collaboration",
      "collaboration_mode",
      "auto",
      "balanced",
      "preview",
      "patrol",
      "background",
    ],
    targetSelector: '[data-settings-anchor="autonomous"]',
  },
  {
    id: "autonomous.telemetry",
    tab: "autonomous",
    titleKey: "autonomous.settings.hostTelemetry",
    subtitleKey: "autonomous.settings.title",
    keywordsKey: "settings.search.kw.telemetry",
    keywords: ["telemetry", "host_telemetry_enabled", "idle", "cpu", "battery", "host"],
    targetSelector: '[data-settings-anchor="autonomous"] .setting-rows',
  },
  {
    id: "autonomous.launchpad",
    tab: "autonomous",
    titleKey: "autonomous.settings.launchpadStyle",
    subtitleKey: "autonomous.settings.title",
    keywordsKey: "settings.search.kw.launchpad",
    keywords: ["launchpad", "launchpad_style", "orbit", "dock", "tray", "style"],
    targetSelector: '[data-settings-anchor="autonomous"] .field:nth-of-type(2)',
  },
  {
    id: "autonomous.dailyBudget",
    tab: "autonomous",
    titleKey: "autonomous.settings.dailyBudget",
    subtitleKey: "autonomous.settings.title",
    keywordsKey: "settings.search.kw.dailyBudget",
    keywords: ["daily_token_budget", "budget", "token", "quota", "autonomous", "limit"],
    targetSelector: '[data-settings-anchor="autonomous"] .field:nth-of-type(3)',
  },
  {
    id: "autonomous.webhook",
    tab: "autonomous",
    titleKey: "autonomous.settings.webhook.label",
    subtitleKey: "autonomous.settings.title",
    keywordsKey: "settings.search.kw.webhook",
    keywords: [
      "webhook",
      "notification_webhook_url",
      "task_completion_webhook",
      "bark",
      "feishu",
      "slack",
      "discord",
      "dingtalk",
      "wecom",
      "ntfy",
      "mobile",
      "notify",
    ],
    targetSelector: '[data-settings-anchor="autonomous"] .webhook-field',
    focusSelector: "#autonomous-webhook-url",
  },

  // Memory
  {
    id: "memory.toggle",
    tab: "memory",
    titleKey: "memorySettings.title",
    subtitleKey: "memorySettings.enable",
    keywordsKey: "settings.search.kw.memoryToggle",
    keywords: ["memory", "enable", "pause", "maintenance_paused", "long-term", "storage", "store"],
    targetSelector: '[data-settings-anchor="memory-toggle"]',
  },
  {
    id: "memory.embedding",
    tab: "memory",
    titleKey: "memorySettings.semanticTitle",
    keywordsKey: "settings.search.kw.memoryEmbedding",
    keywords: [
      "memory",
      "semantic",
      "embedding",
      "vector",
      "local",
      "remote",
      "full-text",
      "index",
      "endpoint",
    ],
    targetSelector: '[data-settings-anchor="memory-embedding"]',
  },
  {
    id: "memory.limits",
    tab: "memory",
    titleKey: "memorySettings.limitsTitle",
    keywordsKey: "settings.search.kw.memoryLimits",
    keywords: [
      "memory",
      "recall",
      "reflection",
      "recall_max_chars",
      "reflection_max_tokens",
      "reflection_daily_tokens",
      "reflection_timeout_secs",
      "timeout",
      "limits",
      "budget",
    ],
    targetSelector: '[data-settings-anchor="memory-limits"]',
    focusSelector: "#mem-timeout",
    disclosure: { kind: "memory-limits" },
  },

  // Runtime (top-level sections)
  {
    id: "runtime.behavior",
    tab: "runtime",
    titleKey: "tuning.behavior.title",
    keywordsKey: "settings.search.kw.behavior",
    keywords: [
      "behavior",
      "calibration",
      "profile",
      "health",
      "execution_overrides",
      "transport",
      "knobs",
    ],
    targetSelector: '[data-settings-anchor="runtime-behavior"]',
  },
  {
    id: "runtime.promptProfile",
    tab: "runtime",
    titleKey: "tuning.prompt",
    subtitleKey: "tuning.group.tools",
    keywordsKey: "settings.search.kw.promptProfile",
    keywords: [
      "prompt",
      "prompt_profile",
      "prompt_overrides",
      "gpt",
      "gemini",
      "claude",
      "deepseek",
      "grok",
      "local",
      "generic",
    ],
    targetSelector: "#runtime-prompt",
    focusSelector: "#runtime-prompt",
    disclosure: { kind: "runtime-group", groupKey: "tools" },
    isField: true,
  },
];

const RUNTIME_TUNING_ENTRIES: readonly SettingsSearchEntry[] = TUNING_GROUPS.flatMap((group) => {
  const groupKey = `tuning.group.${group.key}` as MessageKey;
  const groupEntry: SettingsSearchEntry = {
    id: `runtime.group.${group.key}`,
    tab: "runtime",
    titleKey: groupKey,
    keywords: [group.key, group.applies, "runtime", "tuning"],
    targetSelector: `[data-runtime-group="${group.key}"]`,
    disclosure: { kind: "runtime-group", groupKey: group.key },
  };
  const fieldEntries: SettingsSearchEntry[] = group.fields.map((field) => ({
    id: `runtime.field.${field.key}`,
    tab: "runtime",
    titleKey: `tuning.field.${field.key}` as MessageKey,
    subtitleKey: groupKey,
    keywords: [field.key, group.key, ...(field.unit ? [field.unit] : []), "runtime", "tuning"],
    targetSelector: `#runtime-${field.key}`,
    focusSelector: `#runtime-${field.key}`,
    disclosure: { kind: "runtime-group", groupKey: group.key, fieldKey: field.key },
    isField: true,
  }));
  return [groupEntry, ...fieldEntries];
});

export const SETTINGS_SEARCH_INDEX: readonly SettingsSearchEntry[] = [
  ...STATIC_SETTINGS_ENTRIES,
  ...RUNTIME_TUNING_ENTRIES,
];

export interface SettingsSearchMatch {
  entry: SettingsSearchEntry;
  title: string;
  subtitle: string | null;
  tabLabel: string;
  score: number;
}

export interface SettingsSearchOptions {
  connected: boolean;
  translate?: (key: MessageKey) => string;
  limit?: number;
}

function normalizeSearchText(text: string): string {
  return text.toLowerCase().replace(/[_-]+/g, " ").replace(/\s+/g, " ").trim();
}

function scoreTokenAgainstField(
  token: string,
  normalizedToken: string,
  rawText: string,
  normalizedText: string,
  exactScore: number,
  prefixScore: number,
  containsScore: number,
): number {
  if (!rawText) return 0;
  if (rawText === token || normalizedText === normalizedToken) return exactScore;
  if (rawText.startsWith(token) || normalizedText.startsWith(normalizedToken)) return prefixScore;
  if (rawText.includes(token) || normalizedText.includes(normalizedToken)) return containsScore;
  return 0;
}

export function searchSettingsIndex(
  query: string,
  options: SettingsSearchOptions,
): SettingsSearchMatch[] {
  const trimmed = query.trim().toLowerCase();
  if (!trimmed) return [];

  const translate = options.translate ?? ((key: MessageKey) => enMessages[key]);
  const limit = options.limit ?? 14;
  const rawTokens = trimmed.split(/\s+/).filter(Boolean);
  const normalizedTokens = rawTokens.map(normalizeSearchText);
  const normalizedQuery = normalizeSearchText(trimmed);

  const matches: Array<SettingsSearchMatch & { index: number }> = [];

  for (let index = 0; index < SETTINGS_SEARCH_INDEX.length; index += 1) {
    const entry = SETTINGS_SEARCH_INDEX[index];
    if (!options.connected && !OFFLINE_SETTINGS_TABS.includes(entry.tab)) {
      continue;
    }

    const title = translate(entry.titleKey);
    const subtitle = entry.subtitleKey ? translate(entry.subtitleKey) : null;
    const tabKey = settingsTabMessageKey(entry.tab);
    const tabLabel = translate(tabKey);

    const rawTitle = title.toLowerCase();
    const normTitle = normalizeSearchText(title);
    const rawEnTitle = (enMessages[entry.titleKey] ?? "").toLowerCase();
    const normEnTitle = normalizeSearchText(rawEnTitle);

    const rawSubtitle = subtitle ? subtitle.toLowerCase() : "";
    const normSubtitle = normalizeSearchText(rawSubtitle);
    const rawEnSubtitle = entry.subtitleKey ? (enMessages[entry.subtitleKey] ?? "").toLowerCase() : "";
    const normEnSubtitle = normalizeSearchText(rawEnSubtitle);

    const rawTab = tabLabel.toLowerCase();
    const normTab = normalizeSearchText(rawTab);
    const rawEnTab = (enMessages[tabKey] ?? "").toLowerCase();
    const normEnTab = normalizeSearchText(rawEnTab);

    const rawLocalizedKw = entry.keywordsKey ? translate(entry.keywordsKey).toLowerCase() : "";
    const normLocalizedKw = normalizeSearchText(rawLocalizedKw);
    const rawEnKw = entry.keywordsKey ? (enMessages[entry.keywordsKey] ?? "").toLowerCase() : "";
    const normEnKw = normalizeSearchText(rawEnKw);

    const techKeywords = entry.keywords.map((kw) => kw.toLowerCase());
    const techKeywordsJoined = techKeywords.join(" ");
    const normTechKeywords = normalizeSearchText(techKeywordsJoined);

    let totalScore = 0;
    let allMatched = true;

    for (let i = 0; i < rawTokens.length; i += 1) {
      const token = rawTokens[i];
      const normToken = normalizedTokens[i];

      let best = 0;
      best = Math.max(
        best,
        scoreTokenAgainstField(token, normToken, rawTitle, normTitle, 130, 88, 60),
        scoreTokenAgainstField(token, normToken, rawEnTitle, normEnTitle, 120, 82, 56),
      );

      for (const kw of techKeywords) {
        const normKw = normalizeSearchText(kw);
        const kwScore = scoreTokenAgainstField(token, normToken, kw, normKw, 110, 62, 38);
        if (kwScore > best) best = kwScore;
      }

      best = Math.max(
        best,
        scoreTokenAgainstField(token, normToken, techKeywordsJoined, normTechKeywords, 90, 50, 34),
        scoreTokenAgainstField(token, normToken, rawSubtitle, normSubtitle, 52, 40, 30),
        scoreTokenAgainstField(token, normToken, rawEnSubtitle, normEnSubtitle, 48, 36, 28),
        scoreTokenAgainstField(token, normToken, rawLocalizedKw, normLocalizedKw, 56, 42, 32),
        scoreTokenAgainstField(token, normToken, rawEnKw, normEnKw, 44, 34, 24),
        scoreTokenAgainstField(token, normToken, rawTab, normTab, 24, 18, 12),
        scoreTokenAgainstField(token, normToken, rawEnTab, normEnTab, 22, 16, 10),
      );

      if (best === 0) {
        allMatched = false;
        break;
      }
      totalScore += best;
    }

    if (!allMatched) continue;

    // Whole-query bonus for exact or prefix phrase matches
    if (
      rawTitle === trimmed ||
      normTitle === normalizedQuery ||
      rawEnTitle === trimmed ||
      normEnTitle === normalizedQuery
    ) {
      totalScore += 60;
    } else if (
      rawTitle.startsWith(trimmed) ||
      normTitle.startsWith(normalizedQuery) ||
      rawEnTitle.startsWith(trimmed) ||
      normEnTitle.startsWith(normalizedQuery)
    ) {
      totalScore += 25;
    } else if (techKeywords.includes(trimmed)) {
      totalScore += 55;
    }

    // Slightly favor top-level sections/groups over deep fields on equal scores
    if (!entry.isField) {
      totalScore += 6;
    }

    matches.push({
      entry,
      title,
      subtitle,
      tabLabel,
      score: totalScore,
      index,
    });
  }

  matches.sort((a, b) => b.score - a.score || a.index - b.index);
  return matches.slice(0, limit).map(({ index: _index, ...match }) => match);
}
