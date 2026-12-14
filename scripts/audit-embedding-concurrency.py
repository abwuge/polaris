#!/usr/bin/env python3
"""Test cancellation and idle expiry against a private local embedding worker.

The probe starts a new process group with private plugin data and a preinstalled
model. It pauses only its own verified --encoder child. No server is required.
"""
import argparse
import json
import math
import os
from pathlib import Path
import select
import signal
import subprocess
import tempfile
import time


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


class Rpc:
    def __init__(self, process, timeout):
        self.process = process
        self.timeout = timeout
        self.seq = 0
        self.buffer = bytearray()

    def write(self, frame):
        self.process.stdin.write(json.dumps(frame).encode() + b"\n")
        self.process.stdin.flush()

    def send(self, method, data=None):
        self.seq += 1
        self.write({"Request": {"id": self.seq, "method": method, "data": data}})
        return self.seq

    def receive(self, expected):
        # A must never reply. B must remain pending through both barriers.
        end = time.monotonic() + self.timeout
        while b"\n" not in self.buffer:
            left = end - time.monotonic()
            if left <= 0 or not select.select([self.process.stdout], [], [], left)[0]:
                raise TimeoutError(f"no reply for request {expected}")
            chunk = os.read(self.process.stdout.fileno(), 65536)
            require(chunk, "embedding worker closed unexpectedly")
            self.buffer.extend(chunk)
        line, _, self.buffer = self.buffer.partition(b"\n")
        reply = json.loads(line)
        require(reply["id"] == expected, f"unexpected reply {reply['id']}, awaiting {expected}")
        result = reply["result"]
        if "Err" in result:
            raise RuntimeError(result["Err"])
        return result["Ok"]

    def call(self, method, data=None):
        return self.receive(self.send(method, data))


def children(worker):
    require(worker.poll() is None, "probe worker stopped")
    result = subprocess.run(["pgrep", "-P", str(worker.pid)], capture_output=True, text=True)
    require(result.returncode in (0, 1), "cannot inspect probe subprocesses")
    return [int(pid) for pid in result.stdout.split()]


def encoder_state(worker, binary, pid):
    require(children(worker) == [pid], "encoder exited or changed while a request was active")
    info = subprocess.check_output(
        ["ps", "-ww", "-p", str(pid), "-o", "ppid=,pgid=,state=,command="], text=True
    )
    parent, group, state, command = info.strip().split(None, 3)
    require(int(parent) == int(group) == worker.pid, "not a private probe child")
    path, _, mode = command.rpartition(" ")
    require(mode == "--encoder" and binary.samefile(path), "unexpected encoder executable")
    return state


def vector(batch):
    require(batch["tokens"] == 0 and len(batch["vectors"]) == 1, "unexpected embedding batch")
    values = batch["vectors"][0]
    require(len(values) == 384 and all(map(math.isfinite, values)), "invalid embedding vector")
    return values


def run(args, worker, result):
    rpc = Rpc(worker, args.timeout)
    start = time.monotonic()

    def record(stage, **values):
        row = {"stage": stage, "elapsed_s": round(time.monotonic() - start, 3), **values}
        result["records"].append(row)
        print(json.dumps(row), flush=True)

    def barrier():
        require(rpc.call("describe")[1] == "local-memory-embeddings", "unexpected worker")

    barrier()
    settings = {item["id"]: item["default"] for item in json.loads(args.manifest.read_text())["settings"]}
    settings.update({"model-dir": str(args.model_dir), "idle-unload-secs": str(args.idle)})
    rpc.call("configure", {"settings": settings, "transport": None})
    deadline = start + args.timeout
    while True:
        status = rpc.call("prepare", False)
        if "idle" in status:
            break
        require("failed" not in status and time.monotonic() < deadline, status)
        time.sleep(0.1)
    require(not children(worker), "prepare eagerly launched an encoder")
    query = {"texts": ["A query must survive cancellation of a different request."], "query": True}
    warm = vector(rpc.call("embed", query))
    pids = children(worker)
    require(len(pids) == 1, "expected one private encoder")
    pid = pids[0]
    encoder_state(worker, args.binary, pid)
    record("warm", encoder_pid=pid)
    try:
        os.kill(pid, signal.SIGSTOP)
        deadline = time.monotonic() + args.timeout
        while not encoder_state(worker, args.binary, pid).startswith("T"):
            require(time.monotonic() < deadline, "failed to pause private encoder")
            time.sleep(0.01)
        a = rpc.send("embed", {"texts": ["background indexing"], "query": False})
        barrier()
        time.sleep(args.idle + 0.25)
        require(encoder_state(worker, args.binary, pid).startswith("T"), "encoder resumed early")
        record("background_past_idle", encoder_pid=pid, request=a)

        b = rpc.send("embed", query)
        barrier()
        # Give the parent time to admit B before cancelling A. A queued idle
        # writer must not prevent this second request from taking a lease.
        time.sleep(0.1)
        rpc.write({"Cancel": {"id": a}})
        barrier()
        time.sleep(args.idle + 0.25)
        require(encoder_state(worker, args.binary, pid).startswith("T"), "encoder resumed early")
        record("query_past_idle_after_cancel", encoder_pid=pid, request=b, cancelled=a)
    finally:
        # The private group also identifies the child if its parent just died.
        try:
            if os.getpgid(pid) == worker.pid:
                os.kill(pid, signal.SIGCONT)
        except ProcessLookupError:
            pass

    resumed = vector(rpc.receive(b))
    last_start = time.monotonic()
    subsequent = vector(rpc.call("embed", query))
    last_reply = time.monotonic()
    encoder_state(worker, args.binary, pid)
    delta = max(abs(x - y) for values in [resumed, subsequent] for x, y in zip(values, warm))
    require(delta < 1e-6, "query vector changed after cancellation")
    record("resumed", encoder_pid=pid, max_vector_delta=delta)
    deadline = last_start + 2 * args.idle + args.timeout
    while True:
        status = rpc.call("prepare", False)
        if not children(worker) and "unloaded" in status:
            break
        require(time.monotonic() < deadline, "encoder did not unload after real inactivity")
        time.sleep(0.1)
    unloaded = time.monotonic()
    require(unloaded - last_start >= args.idle, "premature idle unload")
    record("unloaded", idle_observed_s=round(unloaded - last_reply, 3))
    rpc.call("deactivate")
    result["status"] = "passed"


def interrupt(signum, _frame):
    # Unwind the SIGCONT guard if the enclosing test runner times out.
    raise InterruptedError(f"signal {signum}")


def main():
    signal.signal(signal.SIGTERM, interrupt)
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ["binary", "manifest", "model-dir", "workdir", "out"]:
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--idle", type=int, default=1)
    parser.add_argument("--timeout", type=int, default=60)
    args = parser.parse_args()
    if args.idle < 1 or args.timeout < 1 or not args.model_dir.is_dir():
        parser.error("positive idle and timeout, plus an existing model directory, are required")
    args.binary = args.binary.resolve(strict=True)
    args.model_dir = args.model_dir.resolve(strict=True)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.workdir.mkdir(parents=True, exist_ok=True)
    result = {"status": "failed", "idle_seconds": args.idle, "records": []}
    with tempfile.TemporaryDirectory(dir=args.workdir.resolve(), prefix="embedding-probe-") as home:
        env = {key: os.environ[key] for key in (
            "PATH", "LANG", "LC_ALL", "DYLD_LIBRARY_PATH", "LD_LIBRARY_PATH", "ORT_DYLIB_PATH"
        ) if key in os.environ}
        env.update(HOME=home, TMPDIR=home, POLARIS_PLUGIN_DATA=home,
                   POLARIS_CREDENTIALS_DIR=str(Path(home) / "credentials"))
        worker = subprocess.Popen([str(args.binary)], env=env, cwd=home, start_new_session=True,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        try:
            result["worker_pid"] = worker.pid
            run(args, worker, result)
        finally:
            try:
                worker.stdin.close()
            except BrokenPipeError:
                pass
            try:
                worker.wait(timeout=5)
            except subprocess.TimeoutExpired:
                worker.kill()
                worker.wait()
            result["worker_exit"] = worker.returncode
            if worker.returncode:
                result["status"] = "failed"
            args.out.write_text(json.dumps(result, indent=2) + "\n")
        require(worker.returncode == 0, "worker failed to shut down cleanly")


if __name__ == "__main__":
    main()
