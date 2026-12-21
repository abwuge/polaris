import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const require = createRequire(
  new URL("../../../scripts/plugin-packager/package.json", import.meta.url),
);
const ts = require("typescript");

const transportPath = fileURLToPath(new URL("./transport.ts", import.meta.url));
const transportSource = readFileSync(transportPath, "utf8");

async function loadTransportModule() {
  const { outputText } = ts.transpileModule(transportSource, {
    compilerOptions: {
      target: ts.ScriptTarget.ES2022,
      module: ts.ModuleKind.ES2022,
    },
  });
  const encoded = Buffer.from(outputText, "utf8").toString("base64");
  return import(`data:text/javascript;base64,${encoded}`);
}

class MockDataChannel extends EventTarget {
  readyState = "open";
  bufferedAmount = 0;
  bufferedAmountLowThreshold = 0;
  sent = [];
  closed = false;

  send(data) {
    if (this.readyState !== "open") {
      throw new Error("channel is not open");
    }
    this.sent.push(data);
    this.bufferedAmount += Buffer.byteLength(data, "utf8");
  }

  drainTo(amount) {
    this.bufferedAmount = amount;
    if (this.bufferedAmount <= this.bufferedAmountLowThreshold) {
      this.dispatchEvent(new Event("bufferedamountlow"));
    }
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    this.readyState = "closed";
    this.dispatchEvent(new Event("close"));
  }
}

class MockPeerConnection extends EventTarget {
  connectionState = "connected";
  iceConnectionState = "connected";
  signalingState = "stable";
  closed = false;

  close() {
    this.closed = true;
    this.connectionState = "closed";
    this.iceConnectionState = "closed";
    this.signalingState = "closed";
  }
}

test("transport.ts type-checks cleanly with strict TypeScript", () => {
  const program = ts.createProgram([transportPath], {
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.ES2022,
    strict: true,
    noEmit: true,
    lib: ["lib.es2022.d.ts", "lib.dom.d.ts"],
  });
  const diagnostics = ts.getPreEmitDiagnostics(program);
  const formatted = diagnostics.map((d) => {
    const msg = ts.flattenDiagnosticMessageText(d.messageText, "\n");
    if (d.file && typeof d.start === "number") {
      const { line, character } = d.file.getLineAndCharacterOfPosition(d.start);
      return `${d.file.fileName}:${line + 1}:${character + 1} TS${d.code}: ${msg}`;
    }
    return `TS${d.code}: ${msg}`;
  });
  assert.deepEqual(formatted, []);
});

test("splitTextSafely and utf8ByteLength preserve UTF-16 surrogate pairs across chunk boundaries", async () => {
  const mod = await loadTransportModule();
  const { splitTextSafely, utf8ByteLength, DataChannelWire, ChunkReassembler, DC_CHUNK_CHARS } =
    mod;

  const samples = [
    "hello world",
    "记忆系统测试",
    "emoji 😀🚀🔥 end",
    "a".repeat(DC_CHUNK_CHARS - 1) + "😀" + "b".repeat(DC_CHUNK_CHARS - 1) + "🚀".repeat(5000),
  ];
  const encoder = new TextEncoder();
  for (const sample of samples) {
    assert.equal(utf8ByteLength(sample), encoder.encode(sample).byteLength);
  }

  // Place a surrogate pair (😀 = 2 UTF-16 code units) right across the 4096 boundary.
  const payload =
    "a".repeat(DC_CHUNK_CHARS - 1) +
    "😀" +
    "c".repeat(DC_CHUNK_CHARS - 1) +
    "🚀" +
    "d".repeat(DC_CHUNK_CHARS * 3);
  const parts = splitTextSafely(payload, DC_CHUNK_CHARS);
  assert.ok(parts.length >= 5);
  for (const part of parts) {
    assert.ok(part.length <= DC_CHUNK_CHARS);
    const first = part.charCodeAt(0);
    const last = part.charCodeAt(part.length - 1);
    assert.ok(
      !(first >= 0xdc00 && first <= 0xdfff),
      "chunk must not start with a lone low surrogate",
    );
    assert.ok(
      !(last >= 0xd800 && last <= 0xdbff),
      "chunk must not end with a lone high surrogate",
    );
    // Round-trip through UTF-8 Buffer to prove there are no lone surrogates (which would turn into U+FFFD).
    assert.equal(Buffer.from(part, "utf8").toString("utf8"), part);
  }
  assert.equal(parts.join(""), payload);

  // Verify end-to-end DataChannelWire.send() -> ChunkReassembler round-trip.
  const dc = new MockDataChannel();
  const pc = new MockPeerConnection();
  const wire = new DataChannelWire(dc, pc);
  wire.send(payload);
  assert.ok(dc.sent.length >= 5);

  const reassembler = new ChunkReassembler();
  const delivered = [];
  for (const frame of dc.sent) {
    assert.equal(Buffer.from(frame, "utf8").toString("utf8"), frame);
    const res = reassembler.reassemble(frame);
    if (res !== null) delivered.push(res);
  }
  assert.deepEqual(delivered, [payload]);
  assert.equal(reassembler.partialCount, 0);
  assert.equal(reassembler.totalBytes, 0);
  wire.close();
});

test("ChunkReassembler validates integers, rejects malformed/oversized frames, and evicts stale/overflow partials", async () => {
  const { ChunkReassembler } = await loadTransportModule();
  let now = 1_000;
  const reassembler = new ChunkReassembler({
    maxMessageBytes: 64,
    maxPartials: 2,
    maxTotalBytes: 96,
    maxChunks: 4096,
    ttlMs: 10_000,
    now: () => now,
  });

  // Non-chunked message exceeding UTF-8 byte limit must be dropped (even when UTF-16 length <= 64).
  const multibyteOver = "记".repeat(22); // 22 UTF-16 chars, 66 UTF-8 bytes > 64.
  assert.equal(reassembler.reassemble(multibyteOver), null);
  assert.equal(reassembler.reassemble("记".repeat(21)), "记".repeat(21)); // 63 UTF-8 bytes <= 64.

  // Malformed JSON and non-integer chunk headers must be dropped, never passed through.
  const badFrames = [
    '{"polaris_chunk":1,"index":0,"total":2,"data":"unterminated',
    JSON.stringify({ polaris_chunk: 1.5, index: 0, total: 2, data: "a" }),
    JSON.stringify({ polaris_chunk: 1, index: 0.5, total: 2, data: "a" }),
    JSON.stringify({ polaris_chunk: 1, index: 0, total: 2.5, data: "a" }),
    JSON.stringify({ polaris_chunk: -1, index: 0, total: 2, data: "a" }),
    JSON.stringify({ polaris_chunk: Number.MAX_SAFE_INTEGER + 2, index: 0, total: 2, data: "a" }),
    JSON.stringify({ polaris_chunk: 1, index: -1, total: 2, data: "a" }),
    JSON.stringify({ polaris_chunk: 1, index: 2, total: 2, data: "a" }),
    JSON.stringify({ polaris_chunk: 1, index: 0, total: 0, data: "a" }),
    JSON.stringify({ polaris_chunk: 1, index: 0, total: 4097, data: "a" }),
    JSON.stringify({ polaris_chunk: 1, index: 0, total: 2, data: 123 }),
  ];
  for (const frame of badFrames) {
    assert.equal(reassembler.reassemble(frame), null, `should drop malformed frame: ${frame}`);
  }
  assert.equal(reassembler.partialCount, 0);
  assert.equal(reassembler.totalBytes, 0);

  // Fill maxPartials = 2 with incomplete messages.
  const mk = (id, index, total, data) =>
    JSON.stringify({ polaris_chunk: id, index, total, data });
  assert.equal(reassembler.reassemble(mk(1, 0, 2, "a".repeat(40))), null);
  assert.equal(reassembler.reassemble(mk(2, 0, 2, "b".repeat(40))), null);
  assert.equal(reassembler.partialCount, 2);
  assert.equal(reassembler.totalBytes, 80);

  // 3rd chunked message evicts oldest (id=1) instead of permanently blocking.
  assert.equal(reassembler.reassemble(mk(3, 0, 2, "c".repeat(25))), null);
  assert.equal(reassembler.partialCount, 2);
  assert.ok(reassembler.totalBytes <= 96);
  assert.equal(
    reassembler.reassemble(mk(3, 1, 2, "d".repeat(25))),
    "c".repeat(25) + "d".repeat(25),
  );
  assert.equal(reassembler.partialCount, 1);
  assert.equal(reassembler.totalBytes, 40);

  // Global byte budget (96B) evicts id=2 (40B) when id=4 needs 60B.
  assert.equal(reassembler.reassemble(mk(4, 0, 2, "e".repeat(60))), null);
  assert.equal(reassembler.partialCount, 1);
  assert.equal(reassembler.totalBytes, 60);

  // TTL expiration purges stale partial id=4 and reclaims all memory.
  now += 11_000;
  assert.equal(reassembler.reassemble(mk(5, 0, 1, "fresh")), "fresh");
  assert.equal(reassembler.partialCount, 0);
  assert.equal(reassembler.totalBytes, 0);
});

test("DataChannelWire.send enforces FIFO backpressure queue and clears queue on close", async () => {
  const { DataChannelWire, ChunkReassembler, DC_MAX_MESSAGE_BYTES } = await loadTransportModule();
  const dc = new MockDataChannel();
  const pc = new MockPeerConnection();
  const wire = new DataChannelWire(dc, pc, {
    bufferedAmountLowThreshold: 4096,
    bufferedAmountHighWatermark: 10_000,
  });

  assert.equal(dc.bufferedAmountLowThreshold, 4096);

  // Large message (~40 KiB -> 10 chunks) followed immediately by a small control message.
  const big = "x".repeat(40_000);
  const tail = '{"type":"tail"}';
  wire.send(big);
  wire.send(tail);

  // Must pause once bufferedAmount crosses high watermark, keeping remaining chunks + tail queued.
  assert.ok(dc.sent.length > 0 && dc.sent.length < 11, `sent ${dc.sent.length} frames before pause`);
  assert.ok(wire.queuedFrameCount > 0, "remaining frames must stay queued under backpressure");
  assert.ok(!dc.sent.includes(tail), "tail message must not overtake queued chunks");

  // Drain repeatedly via bufferedamountlow until queue empties.
  let drains = 0;
  while (wire.queuedFrameCount > 0 && drains < 20) {
    dc.drainTo(0);
    drains += 1;
  }
  assert.equal(wire.queuedFrameCount, 0);
  assert.equal(dc.sent[dc.sent.length - 1], tail, "tail message must be delivered strictly last");

  // Reassemble all frames before tail and verify exact content & order.
  const reassembler = new ChunkReassembler();
  const chunkFrames = dc.sent.slice(0, -1);
  let lastIndex = -1;
  let assembled = null;
  for (const raw of chunkFrames) {
    const parsed = JSON.parse(raw);
    assert.equal(parsed.index, lastIndex + 1, "chunks must be sent in strict ascending order");
    lastIndex = parsed.index;
    assembled = reassembler.reassemble(raw);
  }
  assert.equal(assembled, big);

  // Closing with pending queued frames clears the queue and prevents further sends.
  wire.send("y".repeat(40_000));
  assert.ok(wire.queuedFrameCount > 0);
  const sentBeforeClose = dc.sent.length;
  wire.close();
  assert.equal(wire.queuedFrameCount, 0);
  dc.drainTo(0);
  assert.equal(dc.sent.length, sentBeforeClose);

  // Oversized message throws RangeError rather than emitting > 4096 chunks.
  const dc2 = new MockDataChannel();
  const pc2 = new MockPeerConnection();
  const wire2 = new DataChannelWire(dc2, pc2);
  assert.throws(() => wire2.send("z".repeat(DC_MAX_MESSAGE_BYTES + 1)), RangeError);
  wire2.close();
});

test("connect() buffers early webrtc_candidate frames until setRemoteDescription resolves", async () => {
  const mod = await loadTransportModule();
  const plugin = mod.default;

  assert.equal(plugin.id, "webrtc-direct");
  assert.equal(plugin.packageId, "webrtc-remote-connection");
  assert.equal(plugin.matches(new URL("wss://relay.example.com/p2p")), true);
  assert.equal(plugin.matches(new URL("wss://relay.example.com/ws")), false);

  const origWebSocket = globalThis.WebSocket;
  const origRTCPeerConnection = globalThis.RTCPeerConnection;

  const appliedCandidates = [];
  let remoteDescriptionApplied = false;
  let createdDc = null;

  class FakeSignalingWebSocket extends EventTarget {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;

    readyState = 0;
    sent = [];

    constructor(url) {
      super();
      this.url = url;
      queueMicrotask(() => {
        this.readyState = 1;
        this.dispatchEvent(new Event("open"));
      });
    }

    send(raw) {
      this.sent.push(raw);
      const msg = JSON.parse(raw);
      if (msg.type === "webrtc_offer") {
        // Send candidate #1 BEFORE answer, then answer, then candidate #2 immediately
        // (while setRemoteDescription is still pending!).
        queueMicrotask(() => {
          this.dispatchEvent(
            new MessageEvent("message", {
              data: JSON.stringify({
                type: "webrtc_candidate",
                candidate: { candidate: "cand-1", sdpMid: "0" },
              }),
            }),
          );
          this.dispatchEvent(
            new MessageEvent("message", {
              data: JSON.stringify({
                type: "webrtc_answer",
                sdp: "v=0\r\nanswer",
              }),
            }),
          );
          this.dispatchEvent(
            new MessageEvent("message", {
              data: JSON.stringify({
                type: "webrtc_candidate",
                candidate: { candidate: "cand-2", sdpMid: "0" },
              }),
            }),
          );
        });
      }
    }

    close() {
      this.readyState = 3;
      this.dispatchEvent(new Event("close"));
    }
  }

  let signalingInstance = null;

  class FakeWebSocketWrapper extends FakeSignalingWebSocket {
    constructor(url) {
      super(url);
      signalingInstance = this;
    }
  }

  class FakeRTCPeerConnection extends EventTarget {
    connectionState = "new";
    iceConnectionState = "new";
    signalingState = "stable";
    remoteDescription = null;

    createDataChannel(label) {
      assert.equal(label, "polaris");
      createdDc = new MockDataChannel();
      createdDc.readyState = "connecting";
      return createdDc;
    }

    async createOffer() {
      return { type: "offer", sdp: "v=0\r\noffer" };
    }

    async setLocalDescription(_desc) {
      this.signalingState = "have-local-offer";
    }

    async setRemoteDescription(desc) {
      // Simulate async delay during which cand-1 and cand-2 have already arrived.
      await new Promise((resolve) => setTimeout(resolve, 25));
      this.remoteDescription = desc;
      remoteDescriptionApplied = true;
      this.signalingState = "stable";

      // Send cand-3 right after setRemoteDescription resolves, then open DC.
      signalingInstance.dispatchEvent(
        new MessageEvent("message", {
          data: JSON.stringify({
            type: "webrtc_candidate",
            candidate: { candidate: "cand-3", sdpMid: "0" },
          }),
        }),
      );
      setTimeout(() => {
        this.connectionState = "connected";
        this.iceConnectionState = "connected";
        createdDc.readyState = "open";
        createdDc.dispatchEvent(new Event("open"));
      }, 10);
    }

    async addIceCandidate(candidate) {
      if (!this.remoteDescription) {
        throw new Error("InvalidStateError: remote description not set");
      }
      await new Promise((resolve) => setTimeout(resolve, 5));
      appliedCandidates.push(candidate.candidate);
    }

    close() {
      this.connectionState = "closed";
      this.iceConnectionState = "closed";
      this.signalingState = "closed";
    }
  }

  globalThis.WebSocket = FakeWebSocketWrapper;
  globalThis.RTCPeerConnection = FakeRTCPeerConnection;

  try {
    const wire = await plugin.connect({
      url: "wss://relay.example.com/p2p",
      token: "device-secret-token",
    });
    assert.equal(remoteDescriptionApplied, true);
    assert.deepEqual(
      appliedCandidates,
      ["cand-1", "cand-2", "cand-3"],
      "early and post-answer ICE candidates must be applied in strict order after setRemoteDescription",
    );

    const received = [];
    wire.addEventListener("message", (event) => received.push(event.data));
    createdDc.dispatchEvent(new MessageEvent("message", { data: "hello-browser" }));
    assert.deepEqual(received, ["hello-browser"]);
    wire.close();
  } finally {
    globalThis.WebSocket = origWebSocket;
    globalThis.RTCPeerConnection = origRTCPeerConnection;
  }
});
