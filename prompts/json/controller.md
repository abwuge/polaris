{"step":"reply","summary":"complete answer to the current request"}
{"step":"deliver","summary":"complete answer","files":["path"],"preserve_prior":false}
{"step":"list_models","intent":"resolve requested model"}
{"step":"delegate","tasks":[{"title":"scope","instruction":"assignment","role":"executor","dod":{"criteria":["observable result"],"checks":["command"]}}],"integration_checks":[],"intent":"reason"}

Optional project_rules is an array of {"message_id":"UUID","quote":"verbatim passage","rule":"scoped instruction"}. Each delegate task may include model, reasoning_effort, resume_agent and public tool message UUIDs in activity_ids.

For reply_during_delegation or supervise_during_delegation, use ordinary operations as needed, then return {"reply":"answer","handoffs":[{"recipients":["child UUID"],"content":"instruction"}]}. An empty handoffs array is valid. Optional stop_children is an array of child UUIDs.
