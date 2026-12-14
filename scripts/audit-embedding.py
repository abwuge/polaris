#!/usr/bin/env python3
"""Exercise the real local embedding worker's lazy load, idle unload and reuse."""
import argparse
import importlib.util
import json
import hashlib
import struct
import math
import os
from pathlib import Path
import select
import subprocess
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--binary", type=Path, required=True)
parser.add_argument("--manifest", type=Path, required=True)
parser.add_argument("--model-dir", required=True)
parser.add_argument("--workdir", type=Path, required=True)
parser.add_argument("--out", type=Path, required=True)
parser.add_argument("--idle", type=int, default=2)
parser.add_argument("--baseline-eager", action="store_true")
args = parser.parse_args()
if args.idle < 1:
    parser.error("--idle must be positive")
args.workdir.mkdir(parents=True, exist_ok=True)
args.out.parent.mkdir(parents=True, exist_ok=True)
spec = importlib.util.spec_from_file_location("resources", Path(__file__).with_name("audit-resources.py"))
resources = importlib.util.module_from_spec(spec)
spec.loader.exec_module(resources)
config = {field["id"]: field["default"] for field in json.loads(args.manifest.read_text())["settings"]}
config.update({"model-dir": args.model_dir, "idle-unload-secs": str(args.idle)})
env = dict(os.environ, POLARIS_PLUGIN_DATA=str(args.workdir.resolve()))
worker = subprocess.Popen([str(args.binary.resolve())], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=args.out.with_suffix(".stderr.log").open("w"))
seq = 0
received = bytearray()
started = time.monotonic()
records = []


def rpc(method, data, timeout=60):
    global seq
    seq += 1
    request = {"Request": {"id": seq, "method": method, "data": data}}
    worker.stdin.write(json.dumps(request).encode() + b"\n")
    worker.stdin.flush()
    deadline = time.monotonic() + timeout
    while True:
        while b"\n" in received:
            line, _, rest = received.partition(b"\n")
            received[:] = rest
            response = json.loads(line)
            if response["id"] == seq and "result" in response:
                result = response["result"]
                if "Err" in result:
                    raise RuntimeError(result["Err"])
                return result["Ok"]
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([worker.stdout], [], [], remaining)[0]:
            raise TimeoutError(method)
        chunk = os.read(worker.stdout.fileno(), 65536)
        if not chunk:
            raise RuntimeError("Worker closed before " + method)
        received.extend(chunk)


def record(stage, **fields):
    process_rows = subprocess.check_output(["ps", "-axo", "pid=,ppid="], text=True)
    parents = {}
    for row in process_rows.splitlines():
        pid, ppid = map(int, row.split())
        parents[pid] = ppid
    selected = {worker.pid}
    while True:
        expanded = selected | {pid for pid, ppid in parents.items() if ppid in selected}
        if expanded == selected:
            break
        selected = expanded
    tree = []
    for pid in sorted(selected):
        try:
            tree.append({"pid": pid, **resources.usage(pid)})
        except (OSError, ProcessLookupError):
            pass
    totals = {key: sum(item.get(key, 0) for item in tree)
              for key in ("footprint_bytes", "resident_bytes", "cpu_s", "read_bytes", "write_bytes", "logical_write_bytes")}
    item = {"stage": stage, "elapsed_s": round(time.monotonic() - started, 4),
            "resources": resources.usage(worker.pid), "processes": tree, "tree_totals": totals, **fields}
    records.append(item)
    print(json.dumps(item), flush=True)
    return item


try:
    rpc("configure", {"settings": config, "transport": None})
    deadline = time.monotonic() + 60
    while True:
        status = rpc("prepare", False)
        if "idle" in status or (args.baseline_eager and "ready" in status):
            break
        if "failed" in status or time.monotonic() >= deadline:
            raise RuntimeError(status)
        time.sleep(0.2)
    record("prepared", status=status)
    request = {"texts": ["Preserve the first occurrence of each name.", "Same context and evidence should be reused."], "query": True}
    first = rpc("embed", request)["vectors"]
    assert len(first) == 2 and all(len(v) == 384 and all(math.isfinite(x) for x in v) for v in first)
    vector_hash = hashlib.sha256(b"".join(struct.pack("<f", x) for v in first for x in v)).hexdigest()
    loaded = record("loaded", dimensions=384, vector_sha256=vector_hash)
    # Repeat prepare calls as the live maintenance loop does. They must not load
    # the model again after the idle timeout.
    deadline = time.monotonic() + args.idle + 2
    while time.monotonic() < deadline:
        status = rpc("prepare", False)
        time.sleep(0.2)
    if not args.baseline_eager:
        assert "unloaded" in status, status
    unloaded = record("after_idle" if args.baseline_eager else "unloaded", status=status)
    if not args.baseline_eager:
        assert len(loaded["processes"]) == 2, loaded["processes"]
        assert len(unloaded["processes"]) == 1, unloaded["processes"]
    second = rpc("embed", request)["vectors"]
    delta = max(abs(a - b) for x, y in zip(first, second) for a, b in zip(x, y))
    assert delta < 1e-6, delta
    record("reloaded", max_vector_delta=delta)
    rpc("deactivate", None)
    time.sleep(0.2)
    record("deactivated")
    args.out.write_text(json.dumps({"status": "passed", "records": records}, indent=2) + "\n")
finally:
    worker.terminate()
    try:
        worker.wait(timeout=5)
    except subprocess.TimeoutExpired:
        worker.kill()
        worker.wait()
