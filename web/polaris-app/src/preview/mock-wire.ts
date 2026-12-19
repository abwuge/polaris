import type { Command, Frame, ServerEvent } from "../lib/protocol/generated";
import { createMockResponder, createMockState, type MockState } from "./scenes";

const PREVIEW_WS_URL = "ws://preview.invalid/ws";

class PreviewMockWebSocket extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readonly CONNECTING = 0;
  readonly OPEN = 1;
  readonly CLOSING = 2;
  readonly CLOSED = 3;

  readyState = PreviewMockWebSocket.CONNECTING;
  readonly url: string;
  #respond: (command: Command, seq: number) => ServerEvent;

  constructor(url: string, respond: (command: Command, seq: number) => ServerEvent) {
    super();
    this.url = url;
    this.#respond = respond;
    queueMicrotask(() => {
      if (this.readyState !== PreviewMockWebSocket.CONNECTING) return;
      this.readyState = PreviewMockWebSocket.OPEN;
      this.dispatchEvent(new Event("open"));
    });
  }

  send(text: string): void {
    if (this.readyState !== PreviewMockWebSocket.OPEN) return;
    let frame: Frame<Command>;
    try {
      frame = JSON.parse(text) as Frame<Command>;
    } catch {
      return;
    }
    queueMicrotask(() => {
      if (this.readyState !== PreviewMockWebSocket.OPEN) return;
      const payload = this.#respond(frame.payload, frame.seq);
      const reply: Frame<ServerEvent> = {
        seq: frame.seq,
        correlation: frame.seq,
        payload,
      };
      this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(reply) }));
      if (["set_task_archived", "mark_task_read", "rename_task", "set_task_pinned"].includes(frame.payload.type) && payload.type === "ok") {
        const refresh = { ...reply, correlation: null, payload: { type: "tasks_changed" } };
        this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(refresh) }));
      }
    });
  }

  close(): void {
    if (this.readyState === PreviewMockWebSocket.CLOSED) return;
    this.readyState = PreviewMockWebSocket.CLOSED;
    this.dispatchEvent(new Event("close"));
  }
}

export function installMockWire(previewPluginSource?: string): MockState {
  const state = createMockState(previewPluginSource);
  const respond = createMockResponder(state);
  const NativeWebSocket = window.WebSocket;

  const PatchedWebSocket = function (url: string | URL, protocols?: string | string[]) {
    const target = typeof url === "string" ? url : url.toString();
    if (target === PREVIEW_WS_URL) {
      return new PreviewMockWebSocket(target, respond) as unknown as WebSocket;
    }
    return protocols !== undefined ? new NativeWebSocket(url, protocols) : new NativeWebSocket(url);
  } as unknown as typeof WebSocket;

  Object.assign(PatchedWebSocket, {
    CONNECTING: 0,
    OPEN: 1,
    CLOSING: 2,
    CLOSED: 3,
  });
  window.WebSocket = PatchedWebSocket;

  window.__POLARIS_BOOTSTRAP__ = {
    id: "preview-local",
    label: "Preview",
    url: "http://preview.invalid",
    token: "preview-token",
    ws: PREVIEW_WS_URL,
    transport: "websocket",
  };
  return state;
}
