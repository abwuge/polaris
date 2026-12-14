Use {"step":"conversation","action":"search","query":"literal or empty","intent":"reason"}. For another action replace search and query with the matching fields below, keeping step and intent. Pass UUIDs as strings. Continue with returned offset or cursor.

{"action":"locate_messages","task_id":"UUID","query":"text"}
{"action":"read","task_id":"UUID","include_activity":false,"view":"transcript","cursor":{"seq":0,"offset":0}}
{"action":"trace_publication","task_id":"UUID","report_id":"UUID"}
{"action":"find_activity","query":"file or distinctive text"}
{"action":"send","task_id":"UUID","recipient":null,"content":"message"}
{"action":"record_todo","id":"new UUID","title":"title","description":"follow-up","message_id":null}
{"action":"get_todo","id":"UUID"}
{"action":"update_todo","id":"UUID","title":"title","description":"current details","closed":false}

Use recipient null for the assistant or a member UUID for that member. A read cursor is optional. Reuse an exact returned cursor for a located message or observation.
