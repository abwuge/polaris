{"step":"list_models","intent":"inspect available models and objective metadata"}
{"step":"delegate","tasks":[{"title":"scope","instruction":"assignment","role":"executor","dod":{"criteria":["observable result"],"checks":["command"]}}],"integration_checks":[],"auto_merge":true,"intent":"reason"}
{"step":"agent_cancel","agent_id":"child UUID","reason":"optional reason","intent":"reason"}
{"step":"agent_status","agent_id":null,"intent":"inspect child status"}
{"step":"agent_merge","agent_id":"child UUID","action":"merge","intent":"merge or discard retained child worktree"}
{"step":"idle","reason":"optional reason"}

`delegate` returns spawned child handles immediately so you can keep working in parallel. It may include `shared_context` and `auto_merge` (default `true`). Each task may include `model`, `reasoning_effort`, `resume_agent`, and `activity_ids`.
