CREATE TABLE IF NOT EXISTS acquisitions(
    id TEXT PRIMARY KEY,task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL,topic TEXT NOT NULL,sources TEXT NOT NULL,
    anchor TEXT UNIQUE REFERENCES chat_messages(id) ON DELETE CASCADE);
CREATE INDEX IF NOT EXISTS acquisition_branches ON acquisitions(task_id,agent_id);
CREATE INDEX IF NOT EXISTS acquisition_topics ON acquisitions(topic);
CREATE TABLE IF NOT EXISTS acquisition_reads(
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,agent_id TEXT NOT NULL,
    node TEXT NOT NULL REFERENCES acquisitions(id) ON DELETE CASCADE,topic TEXT NOT NULL DEFAULT '',prompt_anchor TEXT NOT NULL,PRIMARY KEY(task_id,agent_id,node,topic));
CREATE TABLE IF NOT EXISTS acquisition_vectors(topic TEXT PRIMARY KEY,space TEXT NOT NULL,vector BLOB NOT NULL,tokens INTEGER NOT NULL,retry_after INTEGER);
CREATE TRIGGER IF NOT EXISTS acquisition_prune AFTER DELETE ON acquisitions BEGIN
    DELETE FROM acquisition_vectors WHERE topic=OLD.topic AND NOT EXISTS(SELECT 1 FROM acquisitions WHERE topic=OLD.topic) AND NOT EXISTS(SELECT 1 FROM acquisition_reads WHERE topic=OLD.topic);
END;
CREATE TABLE IF NOT EXISTS acquisition_epochs(workspace TEXT PRIMARY KEY,revision INTEGER NOT NULL);
CREATE TRIGGER IF NOT EXISTS acq_acquisitions_insert AFTER INSERT ON acquisitions BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=NEW.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_acquisitions_update AFTER UPDATE ON acquisitions BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=NEW.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_acquisitions_delete AFTER DELETE ON acquisitions BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=OLD.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_memory_tasks_insert AFTER INSERT ON memory_tasks BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=NEW.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_memory_tasks_update AFTER UPDATE ON memory_tasks BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=NEW.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_memory_tasks_delete AFTER DELETE ON memory_tasks BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=OLD.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_chat_messages_update AFTER UPDATE ON chat_messages WHEN OLD.body!=NEW.body AND EXISTS(SELECT 1 FROM acquisitions WHERE anchor=NEW.id) BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=NEW.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_vectors_insert AFTER INSERT ON acquisition_vectors BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT DISTINCT t.workspace,1 FROM tasks t JOIN acquisition_labels a ON a.task_id=t.id WHERE a.topic=NEW.topic ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_vectors_update AFTER UPDATE ON acquisition_vectors BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT DISTINCT t.workspace,1 FROM tasks t JOIN acquisition_labels a ON a.task_id=t.id WHERE a.topic=NEW.topic ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS acq_vectors_delete AFTER DELETE ON acquisition_vectors BEGIN INSERT INTO acquisition_epochs(workspace,revision) SELECT DISTINCT t.workspace,1 FROM tasks t JOIN acquisition_labels a ON a.task_id=t.id WHERE a.topic=OLD.topic ON CONFLICT(workspace) DO UPDATE SET revision=revision+1; END;

CREATE INDEX IF NOT EXISTS acquisition_read_topics ON acquisition_reads(topic);
CREATE TRIGGER IF NOT EXISTS acquisition_read_topic AFTER INSERT ON acquisition_reads WHEN NEW.topic!='' BEGIN
 INSERT INTO acquisition_epochs(workspace,revision) SELECT workspace,1 FROM tasks WHERE id=NEW.task_id ON CONFLICT(workspace) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS acquisition_read_prune AFTER DELETE ON acquisition_reads WHEN OLD.topic!='' BEGIN
 DELETE FROM acquisition_vectors WHERE topic=OLD.topic AND NOT EXISTS(SELECT 1 FROM acquisition_reads WHERE topic=OLD.topic) AND NOT EXISTS(SELECT 1 FROM acquisitions WHERE topic=OLD.topic);
END;

CREATE VIEW IF NOT EXISTS acquisition_public_topics AS
SELECT n.id,n.topic,n.task_id
FROM acquisitions n
LEFT JOIN memory_tasks mt ON mt.task_id=n.task_id
LEFT JOIN chat_messages m ON m.id=n.anchor
WHERE coalesce(mt.enabled,1)=1 AND (n.anchor IS NULL OR
 (m.task_id=n.task_id AND coalesce(json_extract(m.body,'$.private'),0)=0 AND json_extract(m.body,'$.reply_to') IS NULL AND json_array_length(m.body,'$.recipients')=0));

CREATE VIEW IF NOT EXISTS acquisition_labels AS
SELECT id,topic,task_id FROM acquisition_public_topics
UNION ALL SELECT r.node,r.topic,r.task_id FROM acquisition_reads r JOIN acquisition_public_topics p ON p.id=r.node
LEFT JOIN memory_tasks mt ON mt.task_id=r.task_id WHERE r.topic!='' AND coalesce(mt.enabled,1)=1;

CREATE TRIGGER IF NOT EXISTS acquisition_anchor_changed AFTER UPDATE OF body ON chat_messages WHEN
 json_extract(OLD.body,'$.content') IS NOT json_extract(NEW.body,'$.content')
 OR json_extract(OLD.body,'$.private') IS NOT json_extract(NEW.body,'$.private')
 OR json_extract(OLD.body,'$.recipients') IS NOT json_extract(NEW.body,'$.recipients')
 OR json_extract(OLD.body,'$.reply_to') IS NOT json_extract(NEW.body,'$.reply_to')
BEGIN
 DELETE FROM acquisitions WHERE anchor=NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS acquisition_memory_update AFTER UPDATE ON memory_records BEGIN
 UPDATE acquisitions SET sources=(SELECT json_group_array(json(value)) FROM json_each(acquisitions.sources)
   WHERE json_extract(value,'$.id') IS NOT OLD.id)
 WHERE anchor IS NULL AND EXISTS(SELECT 1 FROM json_each(acquisitions.sources) WHERE json_extract(value,'$.source')='memory' AND json_extract(value,'$.id')=OLD.id);
 DELETE FROM acquisitions WHERE anchor IS NULL AND sources='[]';
END;

CREATE TRIGGER IF NOT EXISTS acquisition_memory_delete AFTER DELETE ON memory_records BEGIN
 UPDATE acquisitions SET sources=(SELECT json_group_array(json(value)) FROM json_each(acquisitions.sources)
   WHERE json_extract(value,'$.id') IS NOT OLD.id)
 WHERE anchor IS NULL AND EXISTS(SELECT 1 FROM json_each(acquisitions.sources) WHERE json_extract(value,'$.source')='memory' AND json_extract(value,'$.id')=OLD.id);
 DELETE FROM acquisitions WHERE anchor IS NULL AND sources='[]';
END;
