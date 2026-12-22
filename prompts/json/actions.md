Return exactly one JSON decision object without prose or fences. Use one operation below. For already determined read, inspect, replace, edit or run operations you may return {"steps":[...]} instead. They execute in order until a failure or new guidance. Place optional metadata at the top level.

{"step":"read","file":"path","intent":"reason"}
{"step":"inspect","path":".","pattern":null,"intent":"reason"}
{"step":"replace","file":"path","old":"unique text","new":"replacement","intent":"reason"}
{"step":"edit","file":"path","contents":"full new contents","intent":"reason"}
{"step":"run","command":"test command","required":true,"intent":"property to verify"}
{"step":"agent_send","recipient":"parent or child UUID","content":"message","intent":"reason"}
{"step":"critique","problem":"brief problem (<=1 KiB)","proposed_change":"proposed approach (<=4 KiB)","alternatives":[],"constraints":[],"intent":"reason"}
{"step":"report","current_action":"current work","completed":[],"self_assessment":"status"}
{"step":"done","summary":"result and evidence","commit_message":"optional commit message when leaving worktree edits"}
{"step":"blocked","reason":"concise 1-2 plain-sentence blocker and required human action (last resort only)"}

For read and inspect, max_bytes and offset are optional. Use the file's next_offset for UTF-8 byte ranges. For inspect, pattern is a literal or null and offset counts prior matches.
