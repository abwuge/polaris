#!/usr/bin/env node
// Drive one authorized audit task through the installed Polaris protocol.
// The device token is read locally and never logged. No npm dependencies.
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { randomUUID } from "node:crypto";

const args = {};
for (let i = 2; i < process.argv.length; i += 2) {
  if (!process.argv[i]?.startsWith("--") || process.argv[i + 1] === undefined) {
    throw new Error("Expected --option value pairs");
  }
  args[process.argv[i].slice(2)] = process.argv[i + 1];
}
for (const required of ["goal-file", "workspace", "provider", "model", "out"]) {
  if (!args[required]) throw new Error("Missing --" + required);
}
const data = args["data-dir"] || path.join(os.homedir(), ".polaris");
const state = JSON.parse(fs.readFileSync(path.join(data, "server.json"), "utf8"));
const token = fs.readFileSync(path.join(data, "device-token"), "utf8").trim();
const info = await (await fetch("http://127.0.0.1:" + state.port + "/info")).json();
fs.mkdirSync(path.dirname(args.out), { recursive: true });
const log = fs.createWriteStream(args.out, { flags: "w" });
const began = performance.now();
let seq = 0;
let task = null;
let started = false;
let settled = false;
let stopping = false;
const socket = new WebSocket("ws://127.0.0.1:" + state.port + "/ws");
const record = (value) => {
  const item = { elapsed_s: Number(((performance.now() - began) / 1000).toFixed(3)), ...value };
  log.write(JSON.stringify(item) + "\n");
  if (["task_started", "task_status", "error", "done"].includes(value.type)) {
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
  record({ type: "done", task_id: task, code });
  log.end(() => { process.exitCode = code; });
};
const timer = setTimeout(() => {
  stopping = true;
  record({ type: "error", message: "Audit deadline reached; stopping this audit task only", task_id: task });
  if (task) send({ type: "stop_task", task_id: task });
  setTimeout(() => finish(2), 5000).unref();
}, Number(args.timeout || 900) * 1000);
const heartbeat = setInterval(() => {
  if (socket.readyState === WebSocket.OPEN) send({ type: "ping" });
}, 20000);
socket.addEventListener("open", () => send({
  type: "hello", token, client_id: randomUUID(), client_kind: "cli", protocol_version: info.protocol,
}));
socket.addEventListener("message", ({ data: text }) => {
  const frame = JSON.parse(text);
  const event = frame.payload;
  if (event.type === "hello_accepted") {
    send({
      type: "start_task",
      request_id: randomUUID(),
      goal: fs.readFileSync(args["goal-file"], "utf8"),
      workspace: path.resolve(args.workspace),
      use_memory: args.memory === "true",
      reasoning: {
        provider_id: args.provider,
        model: args.model,
        effort: args.effort || "high",
        all_roles: true,
      },
    });
  } else if (event.type === "hello_rejected" || event.type === "err") {
    record({ type: "error", message: event.reason || event.message });
    finish(1);
  } else if (event.type === "task_started" && !started) {
    started = true;
    task = event.task_id;
    record({ type: "task_started", task_id: task, provider: args.provider, model: args.model });
    send({ type: "subscribe_task", task_id: task });
  } else if (event.task_id === task && event.type === "task_event") {
    const e = event.event;
    const k = e.kind;
    record({
      type: "event", seq: e.seq, timestamp: e.timestamp, agent_id: e.agent_id,
      kind: k.type, role: k.role, status: k.status, tool: k.tool,
      exit_code: k.exit_code, error: k.error,
      input_tokens: k.input_tokens, output_tokens: k.output_tokens,
      cached_input_tokens: k.cached_input_tokens,
    });
  } else if (event.task_id === task && event.type === "task_progress") {
    record({ type: "progress", progress: event.progress });
  } else if (event.task_id === task && event.type === "task_snapshot") {
    record({ type: "snapshot", status: event.status, agents: event.agents.map(a => ({ id: a.id, role: a.role, status: a.status })) });
    if (["succeeded", "failed", "aborted", "halted"].includes(event.status)) finish(event.status === "succeeded" ? 0 : 1);
  } else if (event.task_id === task && event.type === "task_status_changed") {
    record({ type: "task_status", status: event.status });
    if (["succeeded", "failed", "aborted", "halted"].includes(event.status)) finish(event.status === "succeeded" && !stopping ? 0 : 1);
  }
});
socket.addEventListener("error", () => { record({ type: "error", message: "WebSocket error" }); finish(1); });
socket.addEventListener("close", () => { if (!settled) { record({ type: "error", message: "WebSocket closed" }); finish(1); } });
