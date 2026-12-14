import type { Command, Frame, ServerEvent } from "./generated";
import { DEFAULT_SETTINGS, PROTOCOL_VERSION } from "./generated";
import { requestTimeoutMs } from "../runtime-settings";

import { connectWire, type WireOptions, type TextWire } from "./wire";
import { t } from "../i18n";

export interface ConnectOptions extends WireOptions {
  clientKind: "desktop_native" | "web" | "cli";
  transport: string;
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

export class PolarisClient {
  #seq = 0;
  #wire: TextWire;
  #tuning: typeof defaultTuning;
  #onEvent?: (event: ServerEvent) => void;
  #pending = new Map<number, PendingRequest>();
  #closed = false;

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
    const timeoutMs = requestTimeoutMs(command.type, this.#tuning());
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
      pending.reject(new ConnectionLost("connection closed"));
    }
    this.#pending.clear();
    this.#wire.close();
  }

  bindEvents(onClose?: (reason: string) => void): void {
    const notifyClose = (reason: string) => {
      if (this.#closed) return;
      this.#closed = true;
      for (const pending of this.#pending.values()) {
        window.clearTimeout(pending.timer);
        pending.reject(new ConnectionLost("connection closed"));
      }
      this.#pending.clear();
      this.#wire.close();
      onClose?.(reason);
    };

    const handleMessage = (event: MessageEvent) => {
      if (typeof event.data !== "string") {
        return;
      }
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
