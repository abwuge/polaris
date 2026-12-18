import type { Command, Frame, ServerEvent } from "./generated";
import { DEFAULT_SETTINGS, PROTOCOL_VERSION } from "./generated";
import { requestTimeoutMs } from "../runtime-settings";

import { connectWire, type WireOptions, type TextWire } from "./wire";
import { t } from "../i18n";

export interface ConnectOptions extends WireOptions {
  clientKind: "desktop_native" | "web" | "cli";
  transport: string;
  heartbeatIntervalMs?: number;
  heartbeatTimeoutMs?: number;
  onEvent?: (event: ServerEvent) => void;
  onClose?: (reason: string) => void;
}

type PendingRequest = {
  resolve: (event: ServerEvent) => void;
  reject: (error: Error) => void;
  timer: number;
};

export class ConnectionLost extends Error {}

const defaultTuning = () => DEFAULT_SETTINGS.tuning;
const DEFAULT_HEARTBEAT_INTERVAL_MS = 20_000;
const DEFAULT_HEARTBEAT_TIMEOUT_MS = 5_000;

export class PolarisClient {
  #seq = 0;
  #wire: TextWire;
  #tuning: typeof defaultTuning;
  #onEvent?: (event: ServerEvent) => void;
  #pending = new Map<number, PendingRequest>();
  #closed = false;
  #lastActivityAt = Date.now();
  #heartbeatTimer = 0;
  #probeInflight: Promise<boolean> | null = null;
  #notifyClose: ((reason: string) => void) | null = null;

  constructor(wire: TextWire, onEvent?: (event: ServerEvent) => void, tuning = defaultTuning) {
    this.#tuning = tuning;
    this.#wire = wire;
    this.#onEvent = onEvent;
  }

  static async connect(options: ConnectOptions, tuning = defaultTuning): Promise<PolarisClient> {
    const wire = await connectWire(options.transport, options);
    const client = new PolarisClient(wire, options.onEvent, tuning);
    client.bindEvents(options.onClose);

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
          hello.type === "hello_rejected" ? hello.reason : t("session.error.invalidAuth"),
        );
      }
      client.#startHeartbeat(
        options.heartbeatIntervalMs ?? DEFAULT_HEARTBEAT_INTERVAL_MS,
        options.heartbeatTimeoutMs ?? DEFAULT_HEARTBEAT_TIMEOUT_MS,
      );
      return client;
    } catch (error) {
      client.close();
      throw error;
    }
  }

  send(command: Command): number {
    if (this.#closed) throw new ConnectionLost("connection closed");
    const seq = this.#seq++;
    const frame: Frame<Command> = {
      seq,
      correlation: null,
      payload: command,
    };
    this.#wire.send(JSON.stringify(frame));
    return seq;
  }

  request(command: Command): Promise<ServerEvent> {
    return this.#requestWithTimeout(command, requestTimeoutMs(command.type, this.#tuning()));
  }

  #requestWithTimeout(command: Command, timeoutMs: number): Promise<ServerEvent> {
    const seq = this.send(command);
    return new Promise((resolve, reject) => {
      const timer = window.setTimeout(() => {
        this.#pending.delete(seq);
        reject(new Error("request timeout"));
      }, timeoutMs);
      this.#pending.set(seq, { resolve, reject, timer });
    });
  }

  /**
   * Actively probe the live connection with a short-timeout Ping.
   * If the socket is a half-open zombie (e.g. after laptop sleep or Wi-Fi drop),
   * close it immediately so the reconnect state machine takes over.
   */
  probeHealth(timeoutMs = 3_500): Promise<boolean> {
    if (this.#closed) return Promise.resolve(false);
    if (this.#probeInflight) return this.#probeInflight;
    const probe = (async () => {
      try {
        await this.#requestWithTimeout({ type: "ping" }, timeoutMs);
        return !this.#closed;
      } catch {
        this.#notifyClose?.("heartbeat timeout");
        return false;
      } finally {
        this.#probeInflight = null;
      }
    })();
    this.#probeInflight = probe;
    return probe;
  }

  #startHeartbeat(intervalMs: number, timeoutMs: number): void {
    if (intervalMs <= 0 || this.#closed) return;
    this.#stopHeartbeat();
    this.#heartbeatTimer = window.setInterval(() => {
      if (this.#closed) {
        this.#stopHeartbeat();
        return;
      }
      if (Date.now() - this.#lastActivityAt >= intervalMs) {
        void this.probeHealth(timeoutMs);
      }
    }, intervalMs);
  }

  #stopHeartbeat(): void {
    if (this.#heartbeatTimer) {
      window.clearInterval(this.#heartbeatTimer);
      this.#heartbeatTimer = 0;
    }
  }

  close(): void {
    if (this.#closed) return;
    this.#closed = true;
    this.#stopHeartbeat();
    this.#notifyClose = null;
    for (const pending of this.#pending.values()) {
      window.clearTimeout(pending.timer);
      pending.reject(new ConnectionLost("connection closed"));
    }
    this.#pending.clear();
    this.#wire.close();
  }

  bindEvents(onClose?: (reason: string) => void): void {
    const notifyClose = (reason: string) => {
      if (this.#closed) return;
      this.#closed = true;
      this.#stopHeartbeat();
      this.#notifyClose = null;
      for (const pending of this.#pending.values()) {
        window.clearTimeout(pending.timer);
        pending.reject(new ConnectionLost("connection closed"));
      }
      this.#pending.clear();
      this.#wire.close();
      onClose?.(reason);
    };
    this.#notifyClose = notifyClose;

    const handleMessage = (event: MessageEvent) => {
      if (typeof event.data !== "string") {
        return;
      }
      this.#lastActivityAt = Date.now();
      let frame: Frame<ServerEvent>;
      try {
        frame = JSON.parse(event.data) as Frame<ServerEvent>;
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
