import type { Command, Frame, ServerEvent } from "./generated";
import { PROTOCOL_VERSION } from "./generated";

export type TransportKind = "websocket" | "webrtc-direct";

export interface ConnectOptions {
  url: string;
  token: string;
  clientKind: "desktop_native" | "web" | "cli";
  transport: TransportKind;
  onStatus?: (stage: string, detail: string) => void;
  onEvent?: (event: ServerEvent) => void;
  onClose?: (reason: string) => void;
}

type Wire = WebSocket | RTCDataChannel;
type PendingRequest = {
  resolve: (event: ServerEvent) => void;
  reject: (error: Error) => void;
  timer: number;
};

export class PolarisClient {
  #seq = 0;
  #wire: Wire;
  #onEvent?: (event: ServerEvent) => void;
  #pending = new Map<number, PendingRequest>();

  constructor(wire: Wire, onEvent?: (event: ServerEvent) => void) {
    this.#wire = wire;
    this.#onEvent = onEvent;
  }

  static async connect(options: ConnectOptions): Promise<PolarisClient> {
    const client =
      options.transport === "webrtc-direct"
        ? await connectWebRtc(options)
        : await connectWebSocket(options);

    const hello = await client.request({
      type: "hello",
      token: options.token,
      client_id: crypto.randomUUID(),
      client_kind: options.clientKind,
      protocol_version: PROTOCOL_VERSION,
    });

    if (hello.type !== "hello_accepted") {
      client.close();
      throw new Error(
        hello.type === "hello_rejected" ? hello.reason : "认证响应无效",
      );
    }
    return client;
  }

  send(command: Command): number {
    const seq = this.#seq++;
    const frame: Frame<Command> = {
      seq,
      correlation: null,
      payload: command,
    };
    const text = JSON.stringify(frame);
    this.#wire.send(text);
    return seq;
  }

  request(command: Command, timeoutMs = 15_000): Promise<ServerEvent> {
    const seq = this.send(command);
    return new Promise((resolve, reject) => {
      const timer = window.setTimeout(() => {
        this.#pending.delete(seq);
        reject(new Error("request timeout"));
      }, timeoutMs);
      this.#pending.set(seq, { resolve, reject, timer });
    });
  }

  close(): void {
    for (const pending of this.#pending.values()) {
      window.clearTimeout(pending.timer);
      pending.reject(new Error("connection closed"));
    }
    this.#pending.clear();
    this.#wire.close();
  }

  bindEvents(onClose?: (reason: string) => void): void {
    const handleMessage = (event: MessageEvent) => {
      if (typeof event.data !== "string") {
        return;
      }
      const frame = JSON.parse(event.data) as Frame<ServerEvent>;
      if (frame.correlation !== null) {
        const pending = this.#pending.get(frame.correlation);
        if (pending) {
          window.clearTimeout(pending.timer);
          this.#pending.delete(frame.correlation);
          if (frame.payload.type === "err") {
            pending.reject(new Error(frame.payload.message));
            return;
          } else {
            pending.resolve(frame.payload);
          }
        }
      }
      this.#onEvent?.(frame.payload);
    };
    this.#wire.addEventListener("message", handleMessage as EventListener);
    this.#wire.addEventListener("close", () => {
      for (const pending of this.#pending.values()) {
        window.clearTimeout(pending.timer);
        pending.reject(new Error("connection closed"));
      }
      this.#pending.clear();
      onClose?.("connection closed");
    });
    this.#wire.addEventListener("error", () => onClose?.("connection error"));
  }
}

async function connectWebSocket(
  options: ConnectOptions,
): Promise<PolarisClient> {
  options.onStatus?.("connecting", "opening websocket");
  const ws = new WebSocket(options.url);
  await waitForWebSocket(ws, "websocket");
  options.onStatus?.("connected", "websocket open");
  const client = new PolarisClient(ws, options.onEvent);
  client.bindEvents(options.onClose);
  return client;
}

async function connectWebRtc(options: ConnectOptions): Promise<PolarisClient> {
  options.onStatus?.("connecting", "opening signaling websocket");
  const signaling = new WebSocket(options.url);
  await waitForWebSocket(signaling, "signaling websocket");
  options.onStatus?.("signaling-open", "signaling websocket open");

  const pc = new RTCPeerConnection({
    iceServers: [{ urls: "stun:stun.l.google.com:19302" }],
  });
  const dc = pc.createDataChannel("polaris");

  const answer = deferred<string>();
  const failure = deferred<never>();

  pc.addEventListener("icecandidate", (event) => {
    if (!event.candidate) {
      return;
    }
    options.onStatus?.("ice-candidate", "sending browser ICE candidate");
    signaling.send(
      JSON.stringify({
        type: "webrtc_candidate",
        candidate: event.candidate.toJSON(),
      }),
    );
  });

  signaling.addEventListener("message", async (event) => {
    if (typeof event.data !== "string") {
      return;
    }
    const frame = JSON.parse(event.data) as SignalingFrame;
    switch (frame.type) {
      case "webrtc_answer":
        options.onStatus?.("answer-received", "received WebRTC answer");
        answer.resolve(frame.sdp);
        break;
      case "webrtc_candidate":
        options.onStatus?.("ice-candidate", "received server ICE candidate");
        await pc.addIceCandidate(frame.candidate);
        break;
      case "webrtc_complete":
        options.onStatus?.("signaling-complete", frame.status);
        break;
      case "error":
        failure.reject(new Error(frame.message));
        break;
      default:
        failure.reject(new Error("unexpected signaling frame"));
    }
  });

  signaling.addEventListener("close", () => {
    failure.reject(new Error("signaling websocket closed"));
  });
  signaling.addEventListener("error", () => {
    failure.reject(new Error("signaling websocket error"));
  });

  options.onStatus?.("offer", "creating WebRTC offer");
  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  signaling.send(
    JSON.stringify({
      type: "webrtc_offer",
      session: options.token,
      secret: options.token,
      sdp: offer.sdp,
    }),
  );
  options.onStatus?.("offer-sent", "sent WebRTC offer");

  const sdp = await raceWithTimeout(
    Promise.race([answer.promise, failure.promise]),
    20_000,
    "webrtc answer timeout",
  );
  await pc.setRemoteDescription({ type: "answer", sdp });

  options.onStatus?.("waiting-datachannel", "waiting for direct data channel");
  await waitForDataChannel(dc);
  options.onStatus?.("datachannel-open", "direct data channel open");

  const client = new PolarisClient(dc, options.onEvent);
  client.bindEvents(options.onClose);
  return client;
}

function waitForWebSocket(ws: WebSocket, label: string): Promise<void> {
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

function waitForDataChannel(dc: RTCDataChannel): Promise<void> {
  return new Promise((resolve, reject) => {
    const timer = window.setTimeout(() => {
      cleanup();
      reject(new Error("datachannel open timeout"));
    }, 20_000);
    const cleanup = () => {
      window.clearTimeout(timer);
      dc.removeEventListener("open", onOpen);
      dc.removeEventListener("error", onError);
      dc.removeEventListener("close", onClose);
    };
    const onOpen = () => {
      cleanup();
      resolve();
    };
    const onError = () => {
      cleanup();
      reject(new Error("datachannel error"));
    };
    const onClose = () => {
      cleanup();
      reject(new Error("datachannel closed before open"));
    };
    dc.addEventListener("open", onOpen);
    dc.addEventListener("error", onError);
    dc.addEventListener("close", onClose);
  });
}

function deferred<T>(): {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason: unknown) => void;
} {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((ok, fail) => {
    resolve = ok;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function raceWithTimeout<T>(
  promise: Promise<T>,
  ms: number,
  message: string,
): Promise<T> {
  return Promise.race([
    promise,
    new Promise<T>((_, reject) => {
      window.setTimeout(() => reject(new Error(message)), ms);
    }),
  ]);
}

type SignalingFrame =
  | { type: "webrtc_answer"; sdp: string }
  | { type: "webrtc_candidate"; candidate: RTCIceCandidateInit }
  | { type: "webrtc_complete"; status: string }
  | { type: "error"; message: string };
