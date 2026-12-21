interface WireOptions {
  url: string;
  token: string;
  onStatus?: (stage: string, detail: string) => void;
}

export default {
  id: "webrtc-direct",
  packageId: "webrtc-remote-connection",
  label: "Cross-Device Access",
  matches: (url: URL) => url.pathname.endsWith("/p2p"),
  connect,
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
  updatedAt: number;
};

export interface ReassemblerOptions {
  maxMessageBytes?: number;
  maxPartials?: number;
  maxTotalBytes?: number;
  maxChunks?: number;
  ttlMs?: number;
  now?: () => number;
}

export interface DataChannelWireOptions {
  reassembler?: ReassemblerOptions;
  bufferedAmountLowThreshold?: number;
  bufferedAmountHighWatermark?: number;
}

export const DC_CHUNK_CHARS = 4096;
export const DC_MAX_MESSAGE_BYTES = 16 * 1024 * 1024;
export const DC_MAX_CHUNKS = Math.floor(DC_MAX_MESSAGE_BYTES / DC_CHUNK_CHARS);
export const DC_MAX_PARTIALS = 32;
export const DC_MAX_TOTAL_PARTIAL_BYTES = 32 * 1024 * 1024;
export const DC_PARTIAL_TTL_MS = 30_000;
export const DC_BUFFERED_AMOUNT_LOW_THRESHOLD = 256 * 1024;
export const DC_BUFFERED_AMOUNT_HIGH_WATERMARK = 512 * 1024;
const DISCONNECT_GRACE_MS = 4000;

export function utf8ByteLength(text: string): number {
  let bytes = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code <= 0x7f) {
      bytes += 1;
    } else if (code <= 0x7ff) {
      bytes += 2;
    } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4;
        i += 1;
      } else {
        bytes += 3;
      }
    } else {
      bytes += 3;
    }
  }
  return bytes;
}

export function splitTextSafely(text: string, maxUnits: number = DC_CHUNK_CHARS): string[] {
  const parts: string[] = [];
  let offset = 0;
  while (offset < text.length) {
    let end = Math.min(offset + maxUnits, text.length);
    if (end < text.length) {
      const prev = text.charCodeAt(end - 1);
      const next = text.charCodeAt(end);
      if (prev >= 0xd800 && prev <= 0xdbff && next >= 0xdc00 && next <= 0xdfff) {
        if (end - 1 > offset) {
          end -= 1;
        } else {
          end += 1;
        }
      }
    }
    parts.push(text.slice(offset, end));
    offset = end;
  }
  return parts;
}

export class ChunkReassembler {
  #partials = new Map<number, PartialChunks>();
  #totalBytes = 0;
  #maxMessageBytes: number;
  #maxPartials: number;
  #maxTotalBytes: number;
  #maxChunks: number;
  #ttlMs: number;
  #now: () => number;

  constructor(options: ReassemblerOptions = {}) {
    this.#maxMessageBytes = options.maxMessageBytes ?? DC_MAX_MESSAGE_BYTES;
    this.#maxPartials = options.maxPartials ?? DC_MAX_PARTIALS;
    this.#maxTotalBytes = options.maxTotalBytes ?? DC_MAX_TOTAL_PARTIAL_BYTES;
    this.#maxChunks = options.maxChunks ?? DC_MAX_CHUNKS;
    this.#ttlMs = options.ttlMs ?? DC_PARTIAL_TTL_MS;
    this.#now = options.now ?? (() => Date.now());
  }

  get partialCount(): number {
    return this.#partials.size;
  }

  get totalBytes(): number {
    return this.#totalBytes;
  }

  clear(): void {
    this.#partials.clear();
    this.#totalBytes = 0;
  }

  #removePartial(id: number): PartialChunks | undefined {
    const entry = this.#partials.get(id);
    if (!entry) return undefined;
    this.#partials.delete(id);
    this.#totalBytes = Math.max(0, this.#totalBytes - entry.bytes);
    return entry;
  }

  #evictExpired(now: number): void {
    for (const [id, entry] of this.#partials) {
      if (now - entry.updatedAt >= this.#ttlMs) {
        this.#removePartial(id);
      }
    }
  }

  #evictOldest(excludeId?: number): boolean {
    for (const id of this.#partials.keys()) {
      if (id !== excludeId) {
        this.#removePartial(id);
        return true;
      }
    }
    return false;
  }

  reassemble(text: string, now: number = this.#now()): string | null {
    if (!text.startsWith('{"polaris_chunk":')) {
      if (utf8ByteLength(text) > this.#maxMessageBytes) {
        return null;
      }
      return text;
    }

    let raw: unknown;
    try {
      raw = JSON.parse(text);
    } catch {
      return null;
    }
    if (typeof raw !== "object" || raw === null) {
      return null;
    }

    const chunk = raw as Partial<DataChunk>;
    if (
      typeof chunk.polaris_chunk !== "number" ||
      !Number.isSafeInteger(chunk.polaris_chunk) ||
      chunk.polaris_chunk < 0 ||
      typeof chunk.index !== "number" ||
      !Number.isInteger(chunk.index) ||
      typeof chunk.total !== "number" ||
      !Number.isInteger(chunk.total) ||
      typeof chunk.data !== "string" ||
      chunk.total <= 0 ||
      chunk.total > this.#maxChunks ||
      chunk.index < 0 ||
      chunk.index >= chunk.total
    ) {
      return null;
    }

    const chunkBytes = utf8ByteLength(chunk.data);
    if (chunkBytes > this.#maxMessageBytes) {
      return null;
    }

    this.#evictExpired(now);

    const existing = this.#partials.get(chunk.polaris_chunk);
    if (existing) {
      if (existing.parts.length !== chunk.total) {
        this.#removePartial(chunk.polaris_chunk);
        return null;
      }
      if (existing.parts[chunk.index] !== null) {
        existing.updatedAt = now;
        return null;
      }
      if (existing.bytes + chunkBytes > this.#maxMessageBytes) {
        this.#removePartial(chunk.polaris_chunk);
        return null;
      }
    } else {
      while (this.#partials.size >= this.#maxPartials) {
        if (!this.#evictOldest()) {
          return null;
        }
      }
    }

    while (this.#totalBytes + chunkBytes > this.#maxTotalBytes) {
      if (!this.#evictOldest(chunk.polaris_chunk)) {
        this.#removePartial(chunk.polaris_chunk);
        return null;
      }
    }

    let entry = this.#partials.get(chunk.polaris_chunk);
    if (!entry) {
      entry = {
        parts: new Array<string | null>(chunk.total).fill(null),
        received: 0,
        bytes: 0,
        updatedAt: now,
      };
      this.#partials.set(chunk.polaris_chunk, entry);
    }

    entry.parts[chunk.index] = chunk.data;
    entry.received += 1;
    entry.bytes += chunkBytes;
    entry.updatedAt = now;
    this.#totalBytes += chunkBytes;

    if (entry.received === chunk.total) {
      const complete = this.#removePartial(chunk.polaris_chunk);
      return complete ? complete.parts.join("") : null;
    }
    return null;
  }
}

export class DataChannelWire extends EventTarget {
  #chunkSeq = 1;
  #reassembler: ChunkReassembler;
  #closed = false;
  #disconnectTimer = 0;
  #listeners = new AbortController();
  #sendQueue: string[] = [];
  #sendQueueHead = 0;
  #highWatermark: number;

  constructor(
    private channel: RTCDataChannel,
    private peer: RTCPeerConnection,
    options: DataChannelWireOptions = {},
  ) {
    super();
    this.#reassembler = new ChunkReassembler(options.reassembler);
    const lowThreshold = options.bufferedAmountLowThreshold ?? DC_BUFFERED_AMOUNT_LOW_THRESHOLD;
    this.#highWatermark =
      options.bufferedAmountHighWatermark ?? DC_BUFFERED_AMOUNT_HIGH_WATERMARK;
    try {
      channel.bufferedAmountLowThreshold = lowThreshold;
    } catch {
      // Ignore read-only implementations.
    }

    const signal = this.#listeners.signal;
    channel.addEventListener(
      "message",
      (event) => {
        if (typeof event.data !== "string") return;
        const text = this.#reassembler.reassemble(event.data);
        if (text !== null) this.dispatchEvent(new MessageEvent("message", { data: text }));
      },
      { signal },
    );
    channel.addEventListener("bufferedamountlow", () => this.#drainSendQueue(), { signal });
    channel.addEventListener("close", () => this.#emitClose(), { signal });
    channel.addEventListener(
      "error",
      () => {
        if (this.#closed) return;
        this.dispatchEvent(new Event("error"));
        this.#emitClose();
      },
      { signal },
    );

    const onPeerState = () => this.#handlePeerState();
    peer.addEventListener("connectionstatechange", onPeerState, { signal });
    peer.addEventListener("iceconnectionstatechange", onPeerState, { signal });

    if (typeof document !== "undefined") {
      document.addEventListener(
        "visibilitychange",
        () => {
          if (document.visibilityState === "visible") {
            this.#checkForegroundHealth();
          }
        },
        { signal },
      );
    }
    if (typeof window !== "undefined") {
      window.addEventListener("online", () => this.#checkForegroundHealth(), { signal });
    }
  }

  get queuedFrameCount(): number {
    return this.#sendQueue.length - this.#sendQueueHead;
  }

  #clearSendQueue(): void {
    this.#sendQueue.length = 0;
    this.#sendQueueHead = 0;
  }

  #drainSendQueue(): void {
    while (this.#sendQueueHead < this.#sendQueue.length) {
      if (this.#closed || this.channel.readyState !== "open") {
        this.#clearSendQueue();
        return;
      }
      if (this.channel.bufferedAmount >= this.#highWatermark) {
        return;
      }
      const frame = this.#sendQueue[this.#sendQueueHead++];
      if (this.#sendQueueHead === this.#sendQueue.length) {
        this.#sendQueue.length = 0;
        this.#sendQueueHead = 0;
      } else if (this.#sendQueueHead >= 64 && this.#sendQueueHead * 2 >= this.#sendQueue.length) {
        this.#sendQueue = this.#sendQueue.slice(this.#sendQueueHead);
        this.#sendQueueHead = 0;
      }
      try {
        this.channel.send(frame);
      } catch {
        this.#clearSendQueue();
        this.#emitClose();
        return;
      }
    }
  }

  #clearDisconnectTimer(): void {
    if (this.#disconnectTimer) {
      globalThis.clearTimeout(this.#disconnectTimer);
      this.#disconnectTimer = 0;
    }
  }

  #isPeerFailed(): boolean {
    const conn = this.peer.connectionState;
    const ice = this.peer.iceConnectionState;
    return conn === "failed" || conn === "closed" || ice === "failed" || ice === "closed";
  }

  #isPeerDisconnected(): boolean {
    return (
      this.peer.connectionState === "disconnected" ||
      this.peer.iceConnectionState === "disconnected"
    );
  }

  #handlePeerState(): void {
    if (this.#closed) return;
    if (this.#isPeerFailed() || this.channel.readyState === "closed") {
      this.#emitClose();
      return;
    }
    if (this.#isPeerDisconnected()) {
      if (!this.#disconnectTimer) {
        this.#disconnectTimer = globalThis.setTimeout(() => {
          this.#disconnectTimer = 0;
          if (
            !this.#closed &&
            (this.channel.readyState !== "open" ||
              this.#isPeerFailed() ||
              this.#isPeerDisconnected())
          ) {
            this.#emitClose();
          }
        }, DISCONNECT_GRACE_MS);
      }
    } else {
      this.#clearDisconnectTimer();
    }
  }

  #checkForegroundHealth(): void {
    if (this.#closed) return;
    if (
      this.channel.readyState !== "open" ||
      this.#isPeerFailed() ||
      this.#isPeerDisconnected()
    ) {
      this.#emitClose();
    }
  }

  #emitClose(): void {
    if (this.#closed) return;
    this.#closed = true;
    this.#clearDisconnectTimer();
    this.#listeners.abort();
    this.#clearSendQueue();
    this.#reassembler.clear();
    try {
      this.channel.close();
    } catch {
      // Ignore already-closed data channels.
    }
    try {
      this.peer.close();
    } catch {
      // Ignore already-closed peer connections.
    }
    this.dispatchEvent(new Event("close"));
  }

  send(text: string): void {
    if (this.#closed || this.channel.readyState !== "open") {
      return;
    }
    const byteLen = utf8ByteLength(text);
    if (byteLen > DC_MAX_MESSAGE_BYTES) {
      throw new RangeError(`DataChannel message exceeds ${DC_MAX_MESSAGE_BYTES} bytes`);
    }
    if (byteLen > 16_384 || text.length > 16_384) {
      const parts = splitTextSafely(text, DC_CHUNK_CHARS);
      if (parts.length > DC_MAX_CHUNKS) {
        throw new RangeError(`DataChannel message exceeds ${DC_MAX_CHUNKS} chunks`);
      }
      const id = this.#chunkSeq++;
      const total = parts.length;
      for (let index = 0; index < total; index++) {
        const chunk: DataChunk = {
          polaris_chunk: id,
          index,
          total,
          data: parts[index],
        };
        this.#sendQueue.push(JSON.stringify(chunk));
      }
    } else {
      this.#sendQueue.push(text);
    }
    this.#drainSendQueue();
  }

  close(): void {
    this.#closed = true;
    this.#clearDisconnectTimer();
    this.#listeners.abort();
    this.#clearSendQueue();
    this.#reassembler.clear();
    try {
      this.channel.close();
    } catch {
      // Ignore already-closed data channels.
    }
    try {
      this.peer.close();
    } catch {
      // Ignore already-closed peer connections.
    }
  }
}

export async function connect(options: WireOptions): Promise<DataChannelWire> {
  options.onStatus?.("connecting", "opening signaling websocket");
  const signaling = new WebSocket(options.url);
  await waitForOpen(signaling, 10_000, "signaling websocket");
  options.onStatus?.("signaling-open", "signaling websocket open");

  const pc = new RTCPeerConnection({
    iceServers: [{ urls: "stun:stun.l.google.com:19302" }],
  });
  const dc = pc.createDataChannel("polaris");

  const answer = deferred<string>();
  const failure = deferred<never>();
  failure.promise.catch(() => {});

  let remoteDescriptionSet = false;
  const pendingRemoteCandidates: RTCIceCandidateInit[] = [];
  let candidateDrain: Promise<void> = Promise.resolve();

  const enqueueRemoteCandidate = (candidate: RTCIceCandidateInit) => {
    if (!remoteDescriptionSet) {
      pendingRemoteCandidates.push(candidate);
      return;
    }
    candidateDrain = candidateDrain.then(async () => {
      if (pc.signalingState === "closed") return;
      try {
        await pc.addIceCandidate(candidate);
      } catch {
        // Ignore late or incompatible candidates.
      }
    });
  };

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

    signaling.addEventListener("message", (event) => {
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
          enqueueRemoteCandidate(frame.candidate);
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

    remoteDescriptionSet = true;
    const queued = pendingRemoteCandidates.splice(0, pendingRemoteCandidates.length);
    for (const candidate of queued) {
      enqueueRemoteCandidate(candidate);
    }
    await candidateDrain;

    options.onStatus?.("waiting-datachannel", "waiting for direct data channel");
    await waitForOpen(dc, 20_000, "datachannel");
    options.onStatus?.("datachannel-open", "direct data channel open");

    closeSignaling();
    return new DataChannelWire(dc, pc);
  } catch (error) {
    pendingRemoteCandidates.length = 0;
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

function waitForOpen(dc: EventTarget, timeout: number, label: string): Promise<void> {
  if ("readyState" in dc) {
    const state = (dc as { readyState?: unknown }).readyState;
    if (state === "open" || state === 1) {
      return Promise.resolve();
    }
    if (state === "closing" || state === "closed" || state === 2 || state === 3) {
      return Promise.reject(new Error(`${label} closed before open`));
    }
  }
  return new Promise((resolve, reject) => {
    const timer = globalThis.setTimeout(() => {
      cleanup();
      reject(new Error(`${label} open timeout`));
    }, timeout);
    const cleanup = () => {
      globalThis.clearTimeout(timer);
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
      reject(new Error(`${label} error`));
    };
    const onClose = () => {
      cleanup();
      reject(new Error(`${label} closed before open`));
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
    promise.finally(() => globalThis.clearTimeout(timer)),
    new Promise<T>((_, reject) => {
      timer = globalThis.setTimeout(() => reject(new Error(message)), ms);
    }),
  ]);
}

type SignalingFrame =
  | { type: "webrtc_answer"; sdp: string }
  | { type: "webrtc_candidate"; candidate: RTCIceCandidateInit }
  | { type: "webrtc_complete"; status: string }
  | { type: "error"; message: string };
