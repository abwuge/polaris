#!/usr/bin/env node
// Observe an existing task or submit one authorized, useful task to Polaris.
// The device token is read locally and never logged. No npm dependencies.
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { randomUUID } from "node:crypto";

import { parseArgs } from "node:util";

const options = ["goal-file", "out", "workspace", "provider", "model", "effort", "data-dir",
  "memory", "temporary", "all-roles", "task", "watch", "timeout"];
const { values: args } = parseArgs({
  options: Object.fromEntries(options.map(name => [name, { type: "string" }])),
});
const watching = args.watch !== undefined;
const followup = args.task !== undefined;
const creating = !watching && !followup;
const deadline = Number(args.timeout ?? 900);
if (!Number.isFinite(deadline) || deadline <= 0 || deadline * 1000 > 2_147_483_647) {
  throw new Error("Expected a positive --timeout in seconds, up to 2147483.");
}
const required = watching ? ["watch"] : followup
  ? ["task", "goal-file"] : ["goal-file", "workspace", "provider", "model"];
for (const name of ["out", ...required]) {
  if (!args[name]?.trim()) throw new Error("Missing --" + name);
}
for (const name of ["all-roles", "memory", "temporary"]) {
  if (name in args && !["true", "false"].includes(args[name])) throw new Error("Invalid --" + name);
}
if (!creating) {
  const allowed = new Set([...required, "out", "data-dir", "timeout"]);
  if (Object.keys(args).some(key => !allowed.has(key))) throw new Error("Incompatible task options.");
}
const goal = watching ? null : fs.readFileSync(args["goal-file"], "utf8");
if (!watching && !goal.trim()) throw new Error("Empty task.");
const messageId = followup ? randomUUID() : null;
const terminal = (status) => ["succeeded", "failed", "aborted", "halted"].includes(status);
const data = args["data-dir"] || process.env.POLARIS_HOME || path.join(os.homedir(), ".polaris");
const state = JSON.parse(fs.readFileSync(path.join(data, "server.json"), "utf8"));
const token = fs.readFileSync(path.join(data, "device-token"), "utf8").trim();
if (!Number.isInteger(state.port) || state.port < 1 || state.port > 65535) throw new Error("Invalid local server port.");
const info = await (await fetch("http://127.0.0.1:" + state.port + "/info", { redirect: "error" })).json();
fs.mkdirSync(path.dirname(args.out), { recursive: true });
// Reserve a new private log before sending any work.
const log = fs.createWriteStream(args.out, { fd: fs.openSync(args.out, "wx", 0o600) });
const began = performance.now();
let seq = 0;
let task = (args.task ?? args.watch)?.toLowerCase() ?? null;
let started = watching;
let enteredRound = false;
let settled = false;
let submitted = false;
const socket = new WebSocket("ws://127.0.0.1:" + state.port + "/ws");
const record = (value) => {
  const item = { at: new Date().toISOString(), elapsed_s: Number(((performance.now() - began) / 1000).toFixed(3)), ...value };
  log.write(JSON.stringify(item) + "\n");
  if (["task_started", "task_status", "error", "done"].includes(value.kind)) {
    console.log(JSON.stringify(item));
  }
};
const send = (payload) => socket.send(JSON.stringify({ seq: seq++, correlation: null, payload }));
const finish = (code) => {
  if (settled) return;
  settled = true;
  clearTimeout(timer);
  clearInterval(heartbeat);
  socket.close();
  record({ kind: "done", task_id: task, code });
  log.end(() => { process.exitCode = code; });
};
const timer = setTimeout(() => {
  record({ kind: "error", message: "Observer timed out. Work continues independently.", task_id: task });
  finish(2);
}, deadline * 1000);
const heartbeat = setInterval(() => {
  if (socket.readyState === WebSocket.OPEN) send({ type: "ping" });
}, 20000);
socket.addEventListener("open", () => send({
  type: "hello", token, client_id: randomUUID(), client_kind: "cli", protocol_version: info.protocol,
}));
// This subscription follows one task. Both snapshot and live events arrive
// in sequence order, and a refresh can replay the tail already written.
let lastEventSeq = 0;
const recordEvent = ({ seq, kind }) => {
  if (seq <= lastEventSeq) return;
  lastEventSeq = seq;
  record({
    kind: "runtime_event", seq, event: kind.type,
    role: kind.role ?? kind.node?.role, status: kind.status ?? kind.node?.status,
    tool: kind.tool, exit_code: kind.exit_code, has_error: kind.error != null,
    input_tokens: kind.input_tokens, output_tokens: kind.output_tokens,
    cached_input_tokens: kind.cached_input_tokens,
  });
};
const recordProgress = ({ recorded_usage }) => {
  const { metered_events, input_tokens, output_tokens, cached_input_tokens, input_tokens_without_cache_breakdown } = recorded_usage;
  record({ kind: "progress", recorded: {
    metered_events, input_tokens, output_tokens, cached_input_tokens, input_tokens_without_cache_breakdown,
  } });
};
const recordModels = (models) => record({
  kind: "model_bindings",
  models: models.map(({ role, model, reasoning_effort, connection_id }) => ({
    role, model, effort: reasoning_effort ?? null,
    pinned_provider: creating ? connection_id === args.provider : null,
  })),
});
socket.addEventListener("message", ({ data: text }) => {
  if (settled) return;
  const frame = JSON.parse(text);
  const event = frame.payload;
  if (event.type === "hello_accepted") {
    if (submitted) return;
    submitted = true;
    if (!creating) return send({ type: "subscribe_task", task_id: task });
    record({ kind: "request_sent" });
    send({
      type: "start_task",
      request_id: randomUUID(),
      goal,
      workspace: path.resolve(args.workspace),
      use_memory: args.memory === "true",
      temporary: args.temporary === "true",
      reasoning: {
        provider_id: args.provider,
        model: args.model,
        effort: args.effort || "high",
        all_roles: args["all-roles"] !== "false",
      },
    });
  } else if (event.type === "hello_rejected" || event.type === "err") {
    record({ kind: "error", message: "Polaris rejected the request. Check the local task or connection.", task_id: task });
    finish(1);
  } else if (event.type === "task_started" && creating && !started) {
    started = true;
    task = event.task_id;
    record({ kind: "task_started", task_id: task, model: args.model });
    send({ type: "subscribe_task", task_id: task });
  } else if (event.task_id === task && event.type === "task_event") {
    recordEvent(event.event);
  } else if (event.task_id === task && event.type === "task_progress") {
    recordProgress(event.progress);
  } else if (event.task_id === task && event.type === "task_models_changed") {
    send({ type: "get_task_models", task_id: task });
  } else if (event.task_id === task && event.type === "task_models") {
    recordModels(event.models);
  } else if (event.task_id === task && event.type === "task_snapshot") {
    record({ kind: "subscribed", task_id: task, status: event.status });
    recordModels(event.models);
    for (const e of event.recent_events) recordEvent(e);
    recordProgress(event.progress);
    if (followup && !started) {
      if (!terminal(event.status)) {
        record({ kind: "error", message: "Expected an idle conversation", task_id: task });
        return finish(1);
      }
      started = true;
      record({ kind: "followup_sent", task_id: task });
      return send({
        type: "send_message", task_id: task, message_id: messageId, content: goal,
        recipients: [], broadcast: false, confirmation: null,
      });
    }
  } else if (event.task_id === task && event.type === "task_status_changed") {
    record({ kind: "task_status", status: event.status });
  }
  if (event.task_id === task && ["task_snapshot", "task_status_changed"].includes(event.type)) {
    // Ignore the old terminal snapshot and any repeated delivery until our new turn starts.
    if (started && event.status === "running") enteredRound = true;
    if ((!followup || enteredRound) && terminal(event.status)) {
      finish(event.status === "succeeded" ? 0 : 1);
    }
  }
});
socket.addEventListener("error", () => { record({ kind: "error", message: "WebSocket error" }); finish(1); });
socket.addEventListener("close", () => { if (!settled) { record({ kind: "error", message: "WebSocket closed" }); finish(1); } });
