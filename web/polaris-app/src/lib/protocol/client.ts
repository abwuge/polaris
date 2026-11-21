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

type DataChunk = {
  polaris_chunk: number;
  index: number;
  total: number;
  data: string;
};

type PartialChunks = {
  parts: Array<string | null>;
  received: number;
  bytes: number;
};

const DC_CHUNK_CHARS = 4096;
const DC_MAX_MESSAGE_BYTES = 16 * 1024 * 1024;
const DC_MAX_PARTIALS = 32;

export class PolarisClient {
  #seq = 0;
  #chunkSeq = 1;
  #wire: Wire;
  #cleanup?: () => void;
  #onEvent?: (event: ServerEvent) => void;
  #pending = new Map<number, PendingRequest>();
  #partials = new Map<number, PartialChunks>();
  #closed = false;

  constructor(wire: Wire, onEvent?: (event: ServerEvent) => void, cleanup?: () => void) {
    this.#wire = wire;
    this.#onEvent = onEvent;
    this.#cleanup = cleanup;
  }

  static async connect(options: ConnectOptions): Promise<PolarisClient> {
    const client =
      options.transport === "webrtc-direct"
        ? await connectWebRtc(options)
        : await connectWebSocket(options);

    try {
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
    } catch (error) {
      client.close();
      throw error;
    }
  }

  send(command: Command): number {
    const seq = this.#seq++;
    const frame: Frame<Command> = {
      seq,
      correlation: null,
      payload: command,
    };
    const text = JSON.stringify(frame);
    if (this.#wire instanceof RTCDataChannel && text.length > 16_384) {
      const id = this.#chunkSeq++;
      const total = Math.ceil(text.length / DC_CHUNK_CHARS);
      for (let index = 0; index < total; index++) {
        const chunk: DataChunk = {
          polaris_chunk: id,
          index,
          total,
          data: text.slice(index * DC_CHUNK_CHARS, (index + 1) * DC_CHUNK_CHARS),
        };
        this.#wire.send(JSON.stringify(chunk));
      }
    } else {
      this.#wire.send(text);
    }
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
    if (this.#closed) return;
    this.#closed = true;
    for (const pending of this.#pending.values()) {
      window.clearTimeout(pending.timer);
      pending.reject(new Error("connection closed"));
    }
    this.#pending.clear();
    this.#partials.clear();
    try {
      this.#wire.close();
    } catch {
      // Ignore already-closed transport errors.
    }
    try {
      this.#cleanup?.();
    } catch {
      // Ignore cleanup errors.
    }
  }

  #reassemble(text: string): string | null {
    if (!text.startsWith('{"polaris_chunk":')) {
      return text;
    }
    let chunk: DataChunk;
    try {
      chunk = JSON.parse(text) as DataChunk;
    } catch {
      return text;
    }
    if (
      typeof chunk.polaris_chunk !== "number" ||
      typeof chunk.index !== "number" ||
      typeof chunk.total !== "number" ||
      typeof chunk.data !== "string" ||
      chunk.total <= 0 ||
      chunk.index < 0 ||
      chunk.index >= chunk.total ||
      chunk.total > 4096
    ) {
      return null;
    }
    if (!this.#partials.has(chunk.polaris_chunk) && this.#partials.size >= DC_MAX_PARTIALS) {
      return null;
    }
    let entry = this.#partials.get(chunk.polaris_chunk);
    if (!entry) {
      entry = {
        parts: new Array<string | null>(chunk.total).fill(null),
        received: 0,
        bytes: 0,
      };
      this.#partials.set(chunk.polaris_chunk, entry);
    }
    if (entry.parts.length !== chunk.total) {
      this.#partials.delete(chunk.polaris_chunk);
      return null;
    }
    if (entry.parts[chunk.index] === null) {
      entry.bytes += chunk.data.length;
      if (entry.bytes > DC_MAX_MESSAGE_BYTES) {
        this.#partials.delete(chunk.polaris_chunk);
        return null;
      }
      entry.parts[chunk.index] = chunk.data;
      entry.received += 1;
    }
    if (entry.received === chunk.total) {
      this.#partials.delete(chunk.polaris_chunk);
      return entry.parts.join("");
    }
    return null;
  }

  bindEvents(onClose?: (reason: string) => void): void {
    const notifyClose = (reason: string) => {
      if (this.#closed) return;
      this.#closed = true;
      for (const pending of this.#pending.values()) {
        window.clearTimeout(pending.timer);
        pending.reject(new Error("connection closed"));
      }
      this.#pending.clear();
      this.#partials.clear();
      try {
        this.#cleanup?.();
      } catch {
        // Ignore cleanup errors.
      }
      onClose?.(reason);
    };

    const handleMessage = (event: MessageEvent) => {
      if (typeof event.data !== "string") {
        return;
      }
      const raw = this.#reassemble(event.data);
      if (raw === null) {
        return;
      }
      let frame: Frame<ServerEvent>;
      try {
        frame = JSON.parse(raw) as Frame<ServerEvent>;
      } catch {
        return;
      }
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
    this.#wire.addEventListener("close", () => notifyClose("connection closed"));
    this.#wire.addEventListener("error", () => notifyClose("connection error"));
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

  const closeSignaling = () => {
    if (
      signaling.readyState === WebSocket.OPEN ||
      signaling.readyState === WebSocket.CONNECTING
    ) {
      signaling.close();
    }
  };

  try {
    pc.addEventListener("icecandidate", (event) => {
      if (!event.candidate || signaling.readyState !== WebSocket.OPEN) {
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
      let frame: SignalingFrame;
      try {
        frame = JSON.parse(event.data) as SignalingFrame;
      } catch {
        failure.reject(new Error("invalid signaling frame"));
        return;
      }
      switch (frame.type) {
        case "webrtc_answer":
          options.onStatus?.("answer-received", "received WebRTC answer");
          answer.resolve(frame.sdp);
          break;
        case "webrtc_candidate":
          options.onStatus?.("ice-candidate", "received server ICE candidate");
          try {
            await pc.addIceCandidate(frame.candidate);
          } catch {
            // Ignore late or incompatible candidates.
          }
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

    const { session, secret } = deriveP2pCredentials(options.token);
    options.onStatus?.("offer", "creating WebRTC offer");
    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    signaling.send(
      JSON.stringify({
        type: "webrtc_offer",
        session,
        secret,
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

    closeSignaling();
    const client = new PolarisClient(dc, options.onEvent, () => {
      closeSignaling();
      pc.close();
    });
    client.bindEvents(options.onClose);
    return client;
  } catch (error) {
    closeSignaling();
    pc.close();
    throw error;
  }
}

function deriveP2pCredentials(token: string): { session: string; secret: string } {
  const session = sha256Hex(`polaris-p2p-session:${token}`).slice(0, 32);
  const secret = sha256Hex(`polaris-p2p-secret:${token}`);
  return { session, secret };
}

// Pure-TS SHA-256 (FIPS 180-4) so credential derivation works on both HTTPS and local HTTP.
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function sha256Hex(input: string): string {
  const bytes = new TextEncoder().encode(input);
  const bitLen = bytes.length * 8;
  const paddedLen = Math.ceil((bytes.length + 9) / 64) * 64;
  const padded = new Uint8Array(paddedLen);
  padded.set(bytes);
  padded[bytes.length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
  view.setUint32(paddedLen - 4, bitLen >>> 0, false);

  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;
  const w = new Uint32Array(64);

  for (let offset = 0; offset < paddedLen; offset += 64) {
    for (let i = 0; i < 16; i++) {
      w[i] = view.getUint32(offset + i * 4, false);
    }
    for (let i = 16; i < 64; i++) {
      const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let a = h0;
    let b = h1;
    let c = h2;
    let d = h3;
    let e = h4;
    let f = h5;
    let g = h6;
    let h = h7;
    for (let i = 0; i < 64; i++) {
      const s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + s1 + ch + SHA256_K[i] + w[i]) >>> 0;
      const s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (s0 + maj) >>> 0;
      h = g;
      g = f;
      f = e;
      e = (d + temp1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) >>> 0;
    }
    h0 = (h0 + a) >>> 0;
    h1 = (h1 + b) >>> 0;
    h2 = (h2 + c) >>> 0;
    h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0;
    h5 = (h5 + f) >>> 0;
    h6 = (h6 + g) >>> 0;
    h7 = (h7 + h) >>> 0;
  }

  return [h0, h1, h2, h3, h4, h5, h6, h7]
    .map((n) => n.toString(16).padStart(8, "0"))
    .join("");
}

function rotr(value: number, bits: number): number {
  return (value >>> bits) | (value << (32 - bits));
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
  let timer = 0;
  return Promise.race([
    promise.finally(() => window.clearTimeout(timer)),
    new Promise<T>((_, reject) => {
      timer = window.setTimeout(() => reject(new Error(message)), ms);
    }),
  ]);
}

type SignalingFrame =
  | { type: "webrtc_answer"; sdp: string }
  | { type: "webrtc_candidate"; candidate: RTCIceCandidateInit }
  | { type: "webrtc_complete"; status: string }
  | { type: "error"; message: string };
