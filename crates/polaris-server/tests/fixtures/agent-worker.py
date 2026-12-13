#!/usr/bin/env python3
"""Reject raw inference, expose a role-bound tool and one final usage receipt."""
import json
import os
import sys

sessions = {}
home = os.environ["POLARIS_PLUGIN_DATA"]
for line in sys.stdin:
    message = json.loads(line)
    if "Cancel" in message:
        continue
    request = message["Request"]
    method, data = request["method"], request["data"]
    assert "model" not in request
    result = None
    if method == "ready":
        result = True
    elif method == "models":
        result = [{"id": "selected", "name": "Agent", "reasoning_efforts": ["mid", "extra"],
                   "default_reasoning_effort": "mid"}]
    elif method == "agent_start":
        session, profile, assignment = data
        assert session not in sessions
        assert profile["id"] == "local"
        assert assignment["model"] == {"model": "selected", "reasoning_effort": "extra"}
        assert any(tool["name"] == "read" for tool in assignment["tools"])
        assert "review" in assignment["goal"]
        sessions[session] = False
    elif method == "agent_poll":
        if os.path.isfile(os.path.join(home, "hold")):
            with open(os.path.join(home, "calls"), "a") as log:
                print(method, file=log)
            # Intentionally leave this poll outstanding until host revocation.
            continue
        if sessions[data]:
            result = [{"text": "confirmed receipt"}, {"finished": {"usage": {
                "input_tokens": 123, "output_tokens": 7, "embedding_tokens": 0}}}]
        else:
            result = [{"tool": {"name": "read", "call_id": data, "arguments": json.dumps({
                "file": "sample", "intent": "review the sample"})}}]
    elif method == "agent_input":
        session, event = data
        receipt = event["tool_result"]
        assert not sessions[session] and receipt["call_id"] == session
        assert not receipt["is_error"] and "evidence-234" in receipt["content"]
        assert "sentinel" not in receipt["content"] and receipt["content"].count("[REDACTED]") == 2
        sessions[session] = True
    elif method == "agent_close":
        del sessions[data]
    elif method == "agent_forget":
        pass
    else:
        raise RuntimeError("unexpected agent operation " + method)
    with open(os.path.join(home, "calls"), "a") as log:
        print(method, file=log)
    print(json.dumps({"id": request["id"], "result": {"Ok": result}}), flush=True)
