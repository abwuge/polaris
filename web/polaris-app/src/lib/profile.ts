import { clearProfileDrafts } from "./draft-storage";
import { transportFor } from "./protocol/wire";
import { t } from "./i18n";

const STORAGE_KEY = "polaris.profiles";
const LEGACY_COOKIE = "polaris.profiles";

export interface ConnectionProfile {
  id: string;
  label: string;
  url: string;
  token: string;
  ws: string;
  transport: string;
}

export interface DesktopNotificationPayload {
  title: string;
  body?: string;
  taskId?: string | null;
  itemId?: string | null;
  bounceDock?: boolean;
}

declare global {
  interface Window {
    __POLARIS_BOOTSTRAP__?: unknown;
    __POLARIS_OPEN_EXTERNAL__?: (url: string) => void;
    __POLARIS_FIND_TITLE__?: (title: string) => void;
    __POLARIS_SEARCH_TITLE__?: (title: string) => void;
    __POLARIS_SIDEBAR_TITLE__?: (title: string) => void;
    __POLARIS_SAVE_CONVERSATION__?: (filename: string, content: string) => Promise<boolean | null>;
    __POLARIS_PICK_WORKSPACE__?: (current: string) => Promise<string | null>;
    __POLARIS_DESKTOP_NOTIFY__?: (payload: DesktopNotificationPayload) => void;
  }
}

export function readProfiles(): ConnectionProfile[] {
  // Native custom-protocol pages cannot reliably persist cookies.
  const desktop = window.__POLARIS_BOOTSTRAP__;
  const saved = readWebProfiles();
  return isProfile(desktop)
    ? [desktop, ...saved.filter((profile) => profile.id !== desktop.id)]
    : saved;
}

function readWebProfiles(): ConnectionProfile[] {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    return Array.isArray(parsed) ? parsed.filter(isProfile) : [];
  } catch {
    return [];
  }
}

export function writeProfiles(profiles: ConnectionProfile[]): void {
  const filtered = profiles.filter((profile) => profile.id !== "desktop-local");
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(filtered));
  } catch {
    // Ignore storage quota / private mode failures.
  }
  // Clear any legacy cookie so device tokens are never sent in HTTP headers.
  document.cookie = `${LEGACY_COOKIE}=; path=/; max-age=0; SameSite=Lax`;
}

export function upsertProfile(profile: ConnectionProfile): void {
  const next = readProfiles().filter((item) => item.id !== profile.id);
  next.unshift(profile);
  writeProfiles(next);
}

export function removeProfile(id: string): void {
  writeProfiles(readProfiles().filter((item) => item.id !== id));
  clearProfileDrafts(id);
}

export function createProfile(
  label: string,
  url: string,
  token: string,
): ConnectionProfile {
  const endpoints = normalizeEndpoint(url);
  return {
    id: `p_${Math.random().toString(36).slice(2, 10)}${Date.now().toString(36)}`,
    label: label || endpoints.host,
    url: url.trim(),
    token,
    ws: endpoints.ws,
    transport: endpoints.transport,
  };
}

function normalizeEndpoint(input: string): {
  host: string;
  ws: string;
  transport: string;
} {
  let text = input.trim();
  if (!text) throw new Error(t("connection.error.urlRequired"));
  if (!/^[a-z]+:\/\//i.test(text)) {
    text = `http://${text}`;
  }
  const url = new URL(text);
  let wsProtocol: "ws:" | "wss:";
  switch (url.protocol) {
    case "http:":
      wsProtocol = "ws:";
      break;
    case "https:":
      wsProtocol = "wss:";
      break;
    case "ws:":
      wsProtocol = "ws:";
      break;
    case "wss:":
      wsProtocol = "wss:";
      break;
    default:
      throw new Error("URL must use http(s):// or ws(s)://");
  }

  const directPath = url.pathname && url.pathname !== "/";
  if (directPath) {
    return {
      host: url.host,
      ws: `${wsProtocol}//${url.host}${url.pathname}${url.search}`,
      transport: transportFor(url),
    };
  }

  return {
    host: url.host,
    ws: `${wsProtocol}//${url.host}/ws`,
    transport: "websocket",
  };
}

function isProfile(value: unknown): value is ConnectionProfile {
  if (value === null || typeof value !== "object") return false;
  const item = value as Partial<ConnectionProfile>;
  return (
    typeof item.id === "string" &&
    typeof item.label === "string" &&
    typeof item.url === "string" &&
    typeof item.token === "string" &&
    typeof item.ws === "string" &&
    typeof item.transport === "string"
  );
}
