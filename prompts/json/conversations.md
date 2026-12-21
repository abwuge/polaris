Use {"step":"conversation","action":"search","query":"literal or empty","intent":"reason"}. For another action replace search and query with the matching fields below, keeping step and intent. Pass UUIDs as strings. Continue with returned offset or cursor.

{"action":"locate_messages","task_id":"UUID","query":"text"}
{"action":"read","task_id":"UUID","include_activity":false,"view":"transcript","cursor":{"seq":0,"offset":0}}
{"action":"trace_publication","task_id":"UUID","report_id":"UUID"}
{"action":"find_activity","query":"file or distinctive text"}
{"action":"send","task_id":"UUID","recipient":null,"content":"message"}
{"action":"record_todo","id":"new UUID","title":"title","description":"follow-up","message_id":null}
{"action":"get_todo","id":"UUID"}
{"action":"update_todo","id":"UUID","title":"title","description":"current details","closed":false}
{"action":"autonomous_set_long_term_task","enabled":true,"focus":"remaining stages or delayed outcome to check during patrol","task_id":null}
{"action":"autonomous_resolve_item","item_id":"UUID","reason":"why this active card is obsolete or already landed","evidence":"verified source/commit/authorization basis","commit_sha":null,"superseded_by_task_id":null}

Use recipient null for the assistant or a member UUID for that member. A read cursor is optional. Reuse an exact returned cursor for a located message or observation.
