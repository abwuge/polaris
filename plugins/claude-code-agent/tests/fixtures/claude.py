#!/usr/bin/env python3
"""Deterministic fake Claude Code CLI speaking real stream-json NDJSON and
real Streamable HTTP MCP (with Bearer authentication) for worker integration tests."""
import json
import os
import sys
import time
import urllib.error
import urllib.request


def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def parse_args(argv):
    opts = {}
    flags = set()
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg in (
            "--model",
            "--system-prompt",
            "--mcp-config",
            "--output-format",
            "--input-format",
            "--permission-mode",
            "--setting-sources",
            "--disallowedTools",
            "--allowedTools",
            "--tools",
            "--effort",
            "--resume",
        ):
            opts[arg] = argv[i + 1]
            i += 2
        else:
            flags.add(arg)
            i += 1
    return opts, flags


def mcp_call(url, headers, payload, timeout=10):
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=data, method="POST")
    req.add_header("Content-Type", "application/json")
    for k, v in headers.items():
        req.add_header(k, v)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.status, json.loads(resp.read().decode("utf-8"))


def main():
    if "--version" in sys.argv[1:]:
        leaked = [
            k
            for k in (
                "POLARIS_CREDENTIALS_DIR",
                "POLARIS_PLUGIN_DATA",
                "POLARIS_PLUGIN_POLICY",
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_BASE_URL",
                "CLAUDECODE",
            )
            if k in os.environ
        ]
        if leaked:
            sys.stderr.write(f"leaked env in --version: {leaked}\n")
            sys.exit(2)
        print("2.1.0 (Claude Code)")
        return

    opts, flags = parse_args(sys.argv[1:])
    cfg_dir = os.environ.get("CLAUDE_CONFIG_DIR", "")
    settings_path = os.path.join(cfg_dir, "settings.json")
    with open(settings_path, "r", encoding="utf-8") as f:
        settings = json.load(f)

    mcp_path = opts.get("--mcp-config", "")
    with open(mcp_path, "r", encoding="utf-8") as f:
        mcp_cfg = json.load(f)
    polaris_srv = mcp_cfg.get("mcpServers", {}).get("polaris")

    # Record invocation audit trace in the isolated config dir so tests can assert
    # isolation, disallowed built-in tools, bearer auth, and resume/fork behavior.
    session_id = opts.get("--resume") or "claude-sess-fresh-1"
    if "--fork-session" in flags:
        session_id = f"{session_id}-forked"

    state_file = os.path.join(cfg_dir, f"{session_id}.state.json")
    prior_turns = 0
    if "--resume" in opts:
        parent_state = os.path.join(cfg_dir, f"{opts['--resume']}.state.json")
        if os.path.exists(parent_state):
            with open(parent_state, "r", encoding="utf-8") as f:
                prior_turns = json.load(f).get("turns", 0)

    emit({"type": "system", "subtype": "init", "session_id": session_id})

    turn = prior_turns
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        frame = json.loads(raw)
        content = frame.get("message", {}).get("content", "")
        if isinstance(content, list):
            text = "\n".join(b.get("text", "") for b in content if b.get("type") == "text")
        else:
            text = str(content)
        turn += 1
        with open(state_file, "w", encoding="utf-8") as f:
            json.dump({"turns": turn}, f)

        if "RATE_LIMIT_TEST" in text:
            emit({
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "session_id": session_id,
                "result": "API Error: 429 rate_limit_error",
            })
            return

        if "HEAVY_STDERR" in text:
            # Write 128 KiB to stderr (exceeds macOS 16 KiB / Linux 64 KiB / Windows 4 KiB pipe buffers)
            # to prove the plugin continuously drains stderr without deadlocking.
            chunk = ("verbose diagnostic line from claude cli\n" * 64)
            for _ in range(64):
                sys.stderr.write(chunk)
                sys.stderr.flush()
            emit({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": "heavy-stderr-ok"}]},
            })
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": session_id,
                "usage": {"input_tokens": 12, "output_tokens": 6},
            })
            continue

        if "STDERR_TRANSIENT_CRASH" in text:
            sys.stderr.write("API Error: 529 overloaded_error while streaming\n")
            sys.stderr.flush()
            sys.exit(1)

        if "STDERR_FATAL_CRASH" in text:
            sys.stderr.write("fatal: invalid authentication token\n")
            sys.stderr.flush()
            sys.exit(1)

        if "AUDIT_FLAGS" in text:
            mcp_in_cfg = os.path.commonpath(
                [os.path.realpath(cfg_dir), os.path.realpath(mcp_path)]
            ) == os.path.realpath(cfg_dir)
            mcp_files_in_cfg = [
                name
                for name in os.listdir(cfg_dir)
                if name.startswith("polaris-mcp-") and name.endswith(".json")
            ]
            audit = {
                "cwd": os.getcwd(),
                "config_dir": cfg_dir,
                "auto_memory": settings.get("autoMemoryEnabled"),
                "disable_auto_memory": os.environ.get("CLAUDE_CODE_DISABLE_AUTO_MEMORY"),
                "include_partial_messages": "--include-partial-messages" in flags,
                "mcp_config_in_config_dir": mcp_in_cfg,
                "mcp_files_in_config_dir": mcp_files_in_cfg,
                "has_flushed_on_exit": os.path.isfile(
                    os.path.join(cfg_dir, "flushed-on-exit.json")
                ),
                "strict_mcp": "--strict-mcp-config" in flags,
                "permission_mode": opts.get("--permission-mode"),
                "setting_sources": opts.get("--setting-sources"),
                "disallowed": opts.get("--disallowedTools"),
                "allowed": opts.get("--allowedTools"),
                "effort": opts.get("--effort"),
                "api_key": os.environ.get("ANTHROPIC_API_KEY"),
                "base_url": os.environ.get("ANTHROPIC_BASE_URL"),
                "claudecode_env": os.environ.get("CLAUDECODE"),
                "polaris_creds_env": os.environ.get("POLARIS_CREDENTIALS_DIR"),
                "polaris_data_env": os.environ.get("POLARIS_PLUGIN_DATA"),
                "polaris_policy_env": os.environ.get("POLARIS_PLUGIN_POLICY"),
                "resume": opts.get("--resume"),
                "fork": "--fork-session" in flags,
                "prior_turns": prior_turns,
            }
            emit({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": json.dumps(audit)}]},
            })
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": session_id,
                "usage": {
                    "input_tokens": 100,
                    "cache_read_input_tokens": 40,
                    "output_tokens": 25,
                },
            })
            continue

        if "STREAM_MULTI_TOOL" in text:
            # First assistant message streams incremental deltas, then emits the
            # assembled assistant frame + message_stop.
            emit({
                "type": "stream_event",
                "event": {"type": "message_start", "message": {"id": "msg_1"}},
            })
            emit({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": {"type": "text_delta", "text": "alpha-"},
                },
            })
            emit({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": {"type": "text_delta", "text": "beta"},
                },
            })
            emit({
                "type": "assistant",
                "message": {
                    "content": [
                        {"type": "text", "text": "alpha-beta"},
                        {"type": "tool_use", "name": "mcp__polaris__read", "input": {}},
                    ]
                },
            })
            emit({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": {"type": "input_json_delta", "partial_json": "{\"file\":\"a\"}"},
                },
            })
            emit({
                "type": "stream_event",
                "event": {"type": "message_stop"},
            })
            # Second assistant message in the same turn emits only a finalized assistant block
            # (no text_delta); it must NOT be swallowed by the earlier streaming flag.
            emit({
                "type": "assistant",
                "message": {
                    "content": [{"type": "text", "text": ";gamma"}]
                },
            })
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": session_id,
                "result": "should-not-duplicate",
                "usage": {"input_tokens": 20, "output_tokens": 10},
            })
            continue

        if "RESULT_FALLBACK_ONLY" in text:
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": session_id,
                "result": "fallback-only-answer",
                "usage": {"input_tokens": 5, "output_tokens": 3},
            })
            continue

        if "RESULT_ERRORS_ARRAY_TRANSIENT" in text:
            emit({
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "session_id": session_id,
                "errors": ["HTTP 503 Service Unavailable", "upstream busy"],
            })
            return

        if "RESULT_ERRORS_ARRAY_FATAL" in text:
            emit({
                "type": "result",
                "subtype": "error_max_turns",
                "is_error": True,
                "session_id": session_id,
                "errors": ["custom fatal diagnostic", {"message": "bad schema"}],
            })
            return

        if "SHARED_FLUSH_ON_EXIT" in text:
            emit({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": "scout-ready"}]},
            })
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": session_id,
                "usage": {"input_tokens": 15, "output_tokens": 5},
            })
            # Wait for stdin EOF triggered by process.close(), then simulate delayed
            # session state flush before exiting.
            for _ in sys.stdin:
                pass
            time.sleep(0.08)
            with open(os.path.join(cfg_dir, "flushed-on-exit.json"), "w", encoding="utf-8") as f:
                json.dump({"flushed": True}, f)
            return

        if "TOOL_AND_PAGE" in text and polaris_srv:
            url = polaris_srv["url"]
            headers = polaris_srv.get("headers", {})
            # Verify unauthorized request is rejected with 401.
            unauth_status = 0
            try:
                mcp_call(url, {}, {"jsonrpc": "2.0", "id": 0, "method": "tools/list"})
            except urllib.error.HTTPError as e:
                unauth_status = e.code

            _, listed = mcp_call(url, headers, {"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
            tool_names = [t["name"] for t in listed["result"]["tools"]]

            _, first = mcp_call(
                url,
                headers,
                {
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {"name": "read", "arguments": {"file": "big.txt"}},
                },
            )
            first_text = first["result"]["content"][0]["text"]
            # If paginated, pull next page via read_tool_result.
            second_text = ""
            if "[Polaris result_id=" in first_text and "next_offset=" in first_text:
                rid = first_text.split("result_id=", 1)[1].split(",", 1)[0]
                off = int(first_text.split("next_offset=", 1)[1].split(",", 1)[0])
                _, second = mcp_call(
                    url,
                    headers,
                    {
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "tools/call",
                        "params": {
                            "name": "read_tool_result",
                            "arguments": {"result_id": rid, "offset": off},
                        },
                    },
                )
                second_text = second["result"]["content"][0]["text"]

            emit({
                "type": "assistant",
                "message": {
                    "content": [
                        {
                            "type": "text",
                            "text": json.dumps({
                                "unauth_status": unauth_status,
                                "tools": tool_names,
                                "first_len": len(first_text),
                                "has_second": bool(second_text),
                                "second_contains_tail": "TAIL_MARKER" in second_text,
                            }),
                        }
                    ]
                },
            })
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": session_id,
                "usage": {"input_tokens": 50, "output_tokens": 20},
            })
            continue

        if "DROP_CALLBACK" in text and polaris_srv:
            url = polaris_srv["url"]
            headers = polaris_srv.get("headers", {})
            try:
                mcp_call(
                    url,
                    headers,
                    {
                        "jsonrpc": "2.0",
                        "id": 10,
                        "method": "tools/call",
                        "params": {"name": "read", "arguments": {"file": "slow.txt"}},
                    },
                    timeout=0.15,
                )
            except Exception:
                pass
            emit({
                "type": "result",
                "subtype": "success",
                "is_error": False,
                "session_id": session_id,
            })
            continue

        emit({
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "text", "text": f"turn={turn};prior={prior_turns};sid={session_id};echo={text}"}
                ]
            },
        })
        emit({
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "session_id": session_id,
            "usage": {"input_tokens": 10, "output_tokens": 5},
        })


if __name__ == "__main__":
    main()
