// Exercise the CLI without a live server, credentials or model traffic.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const cli = fileURLToPath(new URL("./audit-task.mjs", import.meta.url));
const task = "20000000-0000-4000-8000-000000000001";
const secret = "not-for-logs";

function mockServer() {
  const id = process.env.TEST_TASK;
  const secret = process.env.TEST_SECRET;
  const mode = process.env.TEST_MODE;
  globalThis.fetch = async () => ({ json: async () => ({ protocol: "test" }) });
  globalThis.WebSocket = class extends EventTarget {
    constructor() {
      super();
      queueMicrotask(() => this.dispatchEvent(new Event("open")));
    }
    reply(payload) {
      queueMicrotask(() => this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ payload }) })));
    }
    send(raw) {
      const { payload: p } = JSON.parse(raw);
      console.log("sent", p.type);
      if (p.type === "hello") {
        this.reply({ type: "hello_accepted" });
        this.reply({ type: "hello_accepted" });
      }
      if (p.type === "start_task") {
        if (mode === "refused") return this.reply({ type: "err", message: secret });
        console.log("plan", p.reasoning.model, p.reasoning.effort, p.reasoning.all_roles);
        this.reply({ type: "task_started", task_id: id });
      }
      if (p.type === "subscribe_task") {
        const progress = (count, input, output, cached, unknown) => ({
          recorded_usage: {
            metered_events: count, input_tokens: input, output_tokens: output,
            cached_input_tokens: cached, input_tokens_without_cache_breakdown: unknown,
          },
          subtree_usage: { input_tokens: 9999 }, private_detail: secret,
        });
        const finished = mode === "finished";
        const snapshot = {
          type: "task_snapshot", task_id: id, status: mode === "followup" || finished ? "succeeded" : "running",
          messages: [{ content: secret }], goal_text: secret, agents: [{ result: secret }],
          models: [{ role: "assistant", connection_id: secret, model: "new-model", reasoning_effort: "adaptive" }],
          progress: finished ? progress(8, 123, 23, 14, 30) : progress(0, 0, 0, 0, 0),
          recent_events: [{ seq: finished ? 90 : 1, kind: { type: "tool_call", tool: "read", file: secret, error: secret } }],
        };
        this.reply(snapshot);
        if (finished || mode === "followup" || mode === "timeout") return;
        if (mode === "resync") {
          const second = { seq: 2, kind: { type: "role_activity", input_tokens: 40, output_tokens: 3, cached_input_tokens: 12 } };
          const third = { seq: 3, kind: { type: "role_activity", input_tokens: 5, output_tokens: 2 } };
          this.reply({ type: "task_event", task_id: id, event: second });
          this.reply({ type: "task_progress", task_id: id, progress: progress(1, 40, 3, 12, 0) });
          this.reply({ ...snapshot, recent_events: [...snapshot.recent_events, second, third],
            progress: progress(2, 45, 5, 12, 5) });
          this.reply({ type: "task_event", task_id: id, event: third });
          return this.reply({ type: "task_status_changed", task_id: id, status: "succeeded" });
        }
      } else if (p.type !== "send_message") {
        return;
      }
      this.reply({ type: "task_status_changed", task_id: id, status: "running" });
      this.reply({ type: "task_event", task_id: id, event: {
        seq: 2, kind: { type: "tool_call", tool: "run", command: secret, exit_code: 1, error: secret },
      } });
      this.reply({ type: "task_status_changed", task_id: id, status: "succeeded" });
    }
    close() {
      this.dispatchEvent(new Event("close"));
    }
  };
}

function run(t, mode) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "polaris-cli-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const out = path.join(root, "events.ndjson");
  const file = path.join(root, "goal");
  fs.writeFileSync(file, secret);
  fs.writeFileSync(path.join(root, "server.json"), '{"port":12345}');
  fs.writeFileSync(path.join(root, "device-token"), secret);
  if (mode === "existing") fs.writeFileSync(out, '{"kind":"keep"}\n');
  const args = ["watch", "finished", "resync"].includes(mode) ? ["--watch", task]
    : mode === "followup" ? ["--task", task, "--goal-file", file]
    : ["--goal-file", file, "--workspace", root, "--provider", secret, "--model", "new-model",
       "--effort", "adaptive", "--all-roles", "false"];
  const server = "data:text/javascript," + encodeURIComponent("(" + mockServer.toString() + ")()");
  const { status, stdout, stderr } = spawnSync(process.execPath,
    ["--import", server, cli, "--data-dir", root, "--out", out, "--timeout", mode === "timeout" ? "0.1" : "2", ...args],
    { encoding: "utf8", timeout: 5000, env: { ...process.env, TEST_TASK: task, TEST_SECRET: secret, TEST_MODE: mode } });
  const log = fs.readFileSync(out, "utf8");
  assert.ok(!(stdout + stderr + log).includes(secret));
  if (process.platform !== "win32" && mode !== "existing") assert.equal(fs.statSync(out).mode & 0o077, 0);
  return { status, stdout, entries: log.trim().split("\n").map(line => JSON.parse(line)) };
}

test("watch attaches once, captures snapshot and live receipts, and submits no work", t => {
  const { status, stdout, entries } = run(t, "watch");
  assert.equal(status, 0);
  assert.deepEqual(stdout.match(/sent \w+/g), ["sent hello", "sent subscribe_task"]);
  assert.deepEqual(entries.filter(e => e.kind === "runtime_event").map(e => e.seq), [1, 2]);
  assert.equal(entries.find(e => e.kind === "model_bindings").models[0].pinned_provider, null);
});

test("watching a finished task preserves lifetime usage outside the recent event window", t => {
  const { status, entries } = run(t, "finished");
  assert.equal(status, 0);
  assert.deepEqual(entries.filter(e => e.kind === "progress").map(e => e.recorded), [{
    metered_events: 8, input_tokens: 123, output_tokens: 23,
    cached_input_tokens: 14, input_tokens_without_cache_breakdown: 30,
  }]);
});

test("resync preserves cumulative progress and emits each runtime event once", t => {
  const { status, entries } = run(t, "resync");
  assert.equal(status, 0);
  const events = entries.filter(e => e.kind === "runtime_event");
  assert.deepEqual(events.map(e => e.seq), [1, 2, 3]);
  assert.equal(events.reduce((sum, e) => sum + (e.input_tokens ?? 0), 0), 45);
  assert.deepEqual(entries.filter(e => e.kind === "progress").map(e => e.recorded.input_tokens), [0, 40, 45]);
});

test("creation sends one selected model plan and records only safe fields", t => {
  const { status, stdout, entries } = run(t, "create");
  assert.equal(status, 0);
  assert.equal(stdout.match(/sent start_task/g).length, 1);
  assert.match(stdout, /plan new-model adaptive false/);
  assert.equal(entries.find(e => e.kind === "model_bindings").models[0].pinned_provider, true);
});

test("follow-up ignores old completion until the new turn begins", t => {
  const { status, stdout, entries } = run(t, "followup");
  assert.equal(status, 0);
  assert.deepEqual(stdout.match(/sent \w+/g), ["sent hello", "sent subscribe_task", "sent send_message"]);
  assert.deepEqual(entries.filter(e => e.kind === "task_status").map(e => e.status), ["running", "succeeded"]);
});

test("a timeout ends observation without cancelling real work", t => {
  const { status, stdout } = run(t, "timeout");
  assert.equal(status, 2);
  assert.doesNotMatch(stdout, /sent stop_task/);
});

test("errors omit server text and an existing log prevents submission", t => {
  assert.equal(run(t, "refused").status, 1);
  const { status, stdout, entries } = run(t, "existing");
  assert.notEqual(status, 0);
  assert.doesNotMatch(stdout, /sent /);
  assert.deepEqual(entries, [{ kind: "keep" }]);
});
