Additional conversation actions for an independent task use the same step and intent fields. Owned tasks settle asynchronously via mailbox events and do not block `done`.

{"action":"start_task","request_id":"new UUID reused on retry","goal":"bounded goal","workspace":"absolute existing directory","use_memory":false}
{"action":"owned_tasks"}
{"action":"stop_task","task_id":"UUID"}
