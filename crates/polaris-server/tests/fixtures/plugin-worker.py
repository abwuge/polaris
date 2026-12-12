#!/usr/bin/env python3
import json, os, sys
sessions = set()
configured = {}
calls = 0
for line in sys.stdin:
    message = json.loads(line)
    if "Cancel" in message:
        continue
    request = message["Request"]
    method, data = request["method"], request["data"]
    try:
        if method == "describe":
            value = [3, os.path.basename(os.environ["POLARIS_PLUGIN_DATA"])]
        elif method == "configure":
            configured = data["settings"]
            value = None
        elif method == "prepare":
            value = "ready"
        elif method == "deactivate":
            value = None
        elif method == "agent_usage":
            assert data == "agent-profile"
            value = [{"name": "model group", "buckets": [
                {"name": "weekly", "remaining_fraction": 0.0, "reset_time": "2026-12-23T00:00:00Z"},
                {"name": "hourly", "remaining_fraction": None, "reset_time": None},
            ]}]
        elif method == "embed":
            calls += 1
            value = {"vectors": [[3.0, 4.0] for _ in data["texts"]], "tokens": calls}
        elif method == "model_binding":
            value = {"identity": 42, "sessions": True, "remote_compaction": True, "image_generation": False,
                     "native_tools": True, "single_dispatch": True}
        elif method == "open_session":
            assert data[2] == 42 and data[0] not in sessions
            sessions.add(data[0])
            value = None
        elif method == "close_session":
            sessions.discard(data)
            with open(os.path.join(os.environ["POLARIS_PLUGIN_DATA"], "closed"), "a") as f:
                f.write(data + "\n")
            value = None
        elif method == "complete":
            assert data[1] in sessions
            print(json.dumps({"id": request["id"], "event": {"Text": data[1]}}), flush=True)
            value = {"Ok": {"text": data[1], "tool_calls": [], "usage": {
                "input_tokens": 1, "output_tokens": 1, "cached_input_tokens": None, "embedding_tokens": 0}}}
        elif method == "die":
            sys.exit(0)
        else:
            raise ValueError("unexpected method: " + method)
        result = {"Ok": value}
    except Exception as error:
        result = {"Err": str(error)}
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
