import { t } from "../i18n";

export interface TextWire extends EventTarget {
  send(text: string): void;
  close(): void;
}

export interface WireOptions {
  url: string;
  token: string;
  openTimeoutMs: number;
  onStatus?: (stage: string, detail: string) => void;
}

export interface TransportPlugin {
  id: string;
  packageId: string;
  label: string;
  matches: (url: URL) => boolean;
  connect: (options: WireOptions) => Promise<TextWire>;
}

export type InstalledTransport = Pick<TransportPlugin, "id" | "packageId" | "label">;

const STORAGE_KEY = "polaris.transport-plugins";
const plugins = new Map<string, { module: TransportPlugin; source: string }>();

function storedSources(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]");
    return Array.isArray(saved) ? saved.filter((source): source is string => typeof source === "string") : [];
  } catch {
    return [];
  }
}

function saveSources(): void {
  localStorage.setItem(STORAGE_KEY, JSON.stringify([...plugins.values()].map((entry) => entry.source)));
}

async function loadTransport(source: string): Promise<TransportPlugin> {
  if (source.length > 256 * 1024) throw new Error(t("plugins.error.bundleTooLarge"));
  const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
  try {
    const loaded = (await import(/* @vite-ignore */ url)).default as Partial<TransportPlugin> | undefined;
    if (!loaded || typeof loaded.id !== "string" || !/^[a-z0-9-]{1,64}$/.test(loaded.id) ||
      loaded.id === "websocket" || typeof loaded.packageId !== "string" ||
      !/^[a-z0-9-]{1,64}$/.test(loaded.packageId) || typeof loaded.matches !== "function" ||
      typeof loaded.connect !== "function" || typeof loaded.label !== "string") {
      throw new Error(t("plugins.error.invalidTransport"));
    }
    return loaded as TransportPlugin;
  } finally {
    URL.revokeObjectURL(url);
  }
}

export async function restoreTransportPlugins(): Promise<void> {
  for (const source of storedSources()) {
    try {
      const module = await loadTransport(source);
      plugins.set(module.id, { module, source });
    } catch (error) {
      console.warn("Browser plugin could not load", error);
    }
  }
}

export function installedTransports(): InstalledTransport[] {
  return [...plugins.values()].map(({ module: { id, packageId, label } }) => ({ id, packageId, label }));
}

export async function installTransport(source: string, expectedPackage?: string): Promise<void> {
  const module = await loadTransport(source);
  if (expectedPackage && module.packageId !== expectedPackage) {
    throw new Error(t("plugins.error.packageMismatch"));
  }
  const previous = plugins.get(module.id);
  plugins.set(module.id, { module, source });
  try {
    saveSources();
  } catch (error) {
    if (previous) plugins.set(module.id, previous);
    else plugins.delete(module.id);
    throw error;
  }
}

export function removeTransport(id: string): void {
  const previous = plugins.get(id);
  if (!previous) return;
  plugins.delete(id);
  try {
    saveSources();
  } catch (error) {
    plugins.set(id, previous);
    throw error;
  }
}

const websocket: TransportPlugin = {
  id: "websocket",
  packageId: "websocket",
  label: "WebSocket",
  matches: () => true,
  async connect(options) {
    options.onStatus?.("connecting", "opening websocket");
    const ws = new WebSocket(options.url);
    try {
      await waitForWebSocket(ws, "websocket", options.openTimeoutMs);
    } catch (error) {
      ws.close();
      throw error;
    }
    options.onStatus?.("connected", "websocket open");
    return ws;
  },
};

export function transportFor(url: URL): string {
  for (const { module } of plugins.values()) {
    if (module.matches(url)) return module.id;
  }
  return websocket.id;
}

export async function connectWire(id: string, options: WireOptions): Promise<TextWire> {
  const transport = id === websocket.id ? websocket : plugins.get(id)?.module;
  if (!transport) throw new Error(t("plugins.error.transportMissing"));
  return transport.connect(options);
}

function waitForWebSocket(ws: WebSocket, label: string, timeoutMs: number): Promise<void> {
  return new Promise((resolve, reject) => {
    const timer = window.setTimeout(() => {
      cleanup();
      reject(new Error(`${label} open timeout`));
    }, timeoutMs);
    const cleanup = () => {
      window.clearTimeout(timer);
      ws.removeEventListener("open", onOpen);
      ws.removeEventListener("error", onError);
      ws.removeEventListener("close", onClose);
    };
    const onOpen = () => {
      cleanup();
      resolve();
    };
    const onError = () => {
      cleanup();
      reject(new Error(`${label} error`));
    };
    const onClose = () => {
      cleanup();
      reject(new Error(`${label} closed before open`));
    };
    ws.addEventListener("open", onOpen);
    ws.addEventListener("error", onError);
    ws.addEventListener("close", onClose);
  });
}
