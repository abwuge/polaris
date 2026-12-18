import {
  FILE_LIMITS,
  TUNING_GROUPS,
  type AppSettings,
  type Command,
  type RuntimeTuning,
  type FileSettings,
} from "./protocol/generated";

export function requestTimeoutMs(type: Command["type"], tuning: RuntimeTuning): number {
  switch (type) {
    case "list_provider_models":
    case "get_agent_usage":
    case "sign_out_account":
    case "delete_provider":
      return tuning.client_provider_secs * 1000;
    case "upload_plugin_chunk":
    case "finish_plugin_install":
      return tuning.client_upload_secs * 1000;
    default:
      return tuning.client_request_secs * 1000;
  }
}

export function reconnectDelayMs(attempt: number, tuning: RuntimeTuning): number | null {
  if (attempt >= tuning.reconnect_attempts) return null;
  return Math.min(tuning.reconnect_cap_ms, tuning.reconnect_delay_ms * 2 ** attempt);
}

/**
 * After fast exponential retries are exhausted, keep probing in the background
 * at a gentle cadence (unless automatic reconnection is explicitly disabled via
 * `reconnect_attempts === 0`) so longer Wi-Fi drops or laptop sleep recover
 * automatically without manual intervention.
 */
export function backgroundReconnectDelayMs(tuning: RuntimeTuning): number | null {
  if (tuning.reconnect_attempts <= 0) return null;
  return Math.max(tuning.reconnect_cap_ms, 20_000);
}

export const fileFields = [
  { key: "max_file_mib", label: "maxFileSize" },
  { key: "max_files", label: "maxFiles" },
  { key: "max_total_mib", label: "maxTotalSize" },
] as const;

export function fileRange(files: FileSettings, key: keyof FileSettings) {
  return {
    min: key === "max_total_mib" ? Math.max(1, files.max_file_mib || 1) : 1,
    max: FILE_LIMITS[key],
  };
}

export function inRange(value: number, { min, max }: { min: number; max: number }) {
  return Number.isSafeInteger(value) && value >= min && value <= max;
}

export function validReflectionTimeout(seconds: number) {
  return Number.isSafeInteger(seconds) && seconds > 0;
}

export function invalidWebhookUrl(raw: string | null | undefined): boolean {
  if (raw == null) return false;
  const trimmed = raw.trim();
  if (!trimmed) return false;
  if (trimmed.length > 2048 || /\s/.test(trimmed)) return true;
  try {
    const parsed = new URL(trimmed);
    return (parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname;
  } catch {
    return true;
  }
}

// The same draft is shared across settings tabs, including collapsed groups.
export function invalidSection({ tuning, files, memory, autonomous }: AppSettings) {
  if (!validReflectionTimeout(memory.reflection_timeout_secs)) return "memory";
  if (invalidWebhookUrl(autonomous.notification_webhook_url)) return "autonomous";
  if (fileFields.some(({ key }) => !inRange(files[key], fileRange(files, key)))) return "execution";
  if (TUNING_GROUPS.some(({ fields }) => fields.some((field) => !inRange(tuning[field.key], field)))) {
    return "runtime";
  }
  return null;
}
