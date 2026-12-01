export interface TextWire extends EventTarget {
  send(text: string): void;
  close(): void;
}

export interface WireOptions {
  url: string;
  token: string;
  onStatus?: (stage: string, detail: string) => void;
}

export interface TransportPlugin {
  id: string;
  matches: (url: URL) => boolean;
  connect: (options: WireOptions) => Promise<TextWire>;
}

const plugins = Object.values(
  import.meta.glob<TransportPlugin>("../../plugins/*/transport.ts", {
    eager: true,
    import: "default",
  }),
);

const websocket: TransportPlugin = {
  id: "websocket",
  matches: () => true,
  async connect(options) {
    options.onStatus?.("connecting", "opening websocket");
    const ws = new WebSocket(options.url);
    try {
      await waitForWebSocket(ws, "websocket");
    } catch (error) {
      ws.close();
      throw error;
    }
    options.onStatus?.("connected", "websocket open");
    return ws;
  },
};

export function transportFor(url: URL): string {
  return (plugins.find((plugin) => plugin.matches(url)) ?? websocket).id;
}

export function hasTransport(id: string): boolean {
  return id === websocket.id || plugins.some((plugin) => plugin.id === id);
}

export async function connectWire(id: string, options: WireOptions): Promise<TextWire> {
  const transport = id === websocket.id ? websocket : plugins.find((plugin) => plugin.id === id);
  if (!transport) throw new Error("此连接方式未启用");
  return transport.connect(options);
}

export function waitForWebSocket(ws: WebSocket, label: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const timer = window.setTimeout(() => {
      cleanup();
      reject(new Error(`${label} open timeout`));
    }, 10_000);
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
