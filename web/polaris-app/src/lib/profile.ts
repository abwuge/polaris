import type { TransportKind } from "./protocol/client";

const COOKIE = "polaris.profiles";
const COOKIE_MAX_AGE = 60 * 60 * 24 * 365;
const DEFAULT_P2P_WS = "wss://polaris.hxwu.top/p2p";

export interface ConnectionProfile {
  id: string;
  label: string;
  url: string;
  token: string;
  ws: string;
  transport: TransportKind;
}

declare global {
  interface Window {
    __POLARIS_BOOTSTRAP__?: unknown;
    __POLARIS_OPEN_EXTERNAL__?: (url: string) => void;
    __POLARIS_PICK_WORKSPACE__?: (current: string) => Promise<string | null>;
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
  const raw = document.cookie
    .split("; ")
    .map((item) => item.trim())
    .find((item) => item.startsWith(`${COOKIE}=`));
  if (!raw) return [];
  try {
    const value = decodeURIComponent(raw.slice(COOKIE.length + 1));
    const parsed = JSON.parse(value) as unknown;
    return Array.isArray(parsed) ? parsed.filter(isProfile) : [];
  } catch {
    return [];
  }
}

export function writeProfiles(profiles: ConnectionProfile[]): void {
  const value = encodeURIComponent(
    JSON.stringify(
      profiles.filter((profile) => profile.id !== "desktop-local"),
    ),
  );
  const secure = location.protocol === "https:" ? "; Secure" : "";
  document.cookie = `${COOKIE}=${value}; path=/; max-age=${COOKIE_MAX_AGE}; SameSite=Lax${secure}`;
}

export function upsertProfile(profile: ConnectionProfile): void {
  const next = readProfiles().filter((item) => item.id !== profile.id);
  next.unshift(profile);
  writeProfiles(next);
}

export function removeProfile(id: string): void {
  writeProfiles(readProfiles().filter((item) => item.id !== id));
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
    url: url || endpoints.host,
    token,
    ws: endpoints.ws,
    transport: endpoints.transport,
  };
}

function normalizeEndpoint(input: string): {
  host: string;
  ws: string;
  transport: TransportKind;
} {
  let text = input.trim();
  if (!text) {
    return {
      host: "polaris.hxwu.top",
      ws: DEFAULT_P2P_WS,
      transport: "webrtc-direct",
    };
  }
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
    const isSignalingRoot = url.pathname.endsWith("/p2p");
    return {
      host: url.host,
      ws: `${wsProtocol}//${url.host}${url.pathname}${url.search}`,
      transport: isSignalingRoot ? "webrtc-direct" : "websocket",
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
    (item.transport === "websocket" || item.transport === "webrtc-direct")
  );
}
