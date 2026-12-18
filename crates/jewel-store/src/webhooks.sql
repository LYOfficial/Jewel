-- SPDX-License-Identifier: GPL-3.0-or-later
-- Immutable destinations. Enqueue only identifiers and state, never user
-- text, branch contents, credentials, deployment health or provider replies.
CREATE TABLE IF NOT EXISTS webhooks (
    id TEXT PRIMARY KEY, repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    host TEXT NOT NULL, sealed BLOB NOT NULL, events TEXT NOT NULL,
    paused INTEGER NOT NULL DEFAULT 0, dropped INTEGER NOT NULL DEFAULT 0,
    last_claim INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS webhook_repo ON webhooks(repository_id);
CREATE TABLE IF NOT EXISTS webhook_deliveries (
    seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    hook TEXT NOT NULL REFERENCES webhooks(id) ON DELETE CASCADE,
    event TEXT NOT NULL, payload TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    state TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0,
    due INTEGER NOT NULL DEFAULT (unixepoch()), leased INTEGER NOT NULL DEFAULT 0,
    status INTEGER, error TEXT
);
CREATE INDEX IF NOT EXISTS webhook_due ON webhook_deliveries(hook,due,seq) WHERE state='pending';
CREATE INDEX IF NOT EXISTS webhook_history ON webhook_deliveries(hook,seq);
CREATE INDEX IF NOT EXISTS webhook_backlog ON webhook_deliveries(hook,state,seq);

-- Only fingerprints of updates requested in quarantine. A JSON null denotes
-- a large push for which only the final post-receive subset is authoritative.
CREATE TABLE IF NOT EXISTS webhook_receives (
    receipt TEXT PRIMARY KEY, remaining TEXT NOT NULL, expires INTEGER NOT NULL
);

-- Saturation of a remote destination cannot block local work or grow the
-- database indefinitely. RAISE(IGNORE) skips only this row in an INSERT SELECT.
CREATE TRIGGER IF NOT EXISTS webhook_bound BEFORE INSERT ON webhook_deliveries
WHEN EXISTS (SELECT 1 FROM webhook_deliveries WHERE hook=NEW.hook AND state='pending' LIMIT 1 OFFSET 1023)
BEGIN
    UPDATE webhooks SET dropped=dropped+1 WHERE id=NEW.hook;
    SELECT RAISE(IGNORE);
END;
CREATE TRIGGER IF NOT EXISTS webhook_trim AFTER UPDATE OF state ON webhook_deliveries
WHEN NEW.state!='pending' BEGIN
    DELETE FROM webhook_deliveries WHERE seq IN (SELECT seq FROM webhook_deliveries
        WHERE hook=NEW.hook AND state!='pending' ORDER BY seq DESC LIMIT -1 OFFSET 100);
END;

-- One fan-out point shared by transactional events. No backfill on upgrade.
CREATE VIEW IF NOT EXISTS webhook_events(repository_id,event,payload) AS SELECT NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS webhook_fanout INSTEAD OF INSERT ON webhook_events BEGIN
    INSERT INTO webhook_deliveries(hook,event,payload)
        SELECT id,NEW.event,NEW.payload FROM webhooks WHERE repository_id=NEW.repository_id AND NOT paused
        AND NEW.event IN (SELECT value FROM json_each(events));
END;
CREATE TRIGGER IF NOT EXISTS webhook_pr_created AFTER INSERT ON pull_requests
WHEN NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=NEW.id) BEGIN
    INSERT INTO webhook_events VALUES(NEW.repository_id,'pr',json_object('id',NEW.id,'action','created','state',NEW.state));
END;
CREATE TRIGGER IF NOT EXISTS webhook_pr_changed AFTER UPDATE OF state,title,body ON pull_requests
WHEN (OLD.state!=NEW.state OR OLD.title!=NEW.title OR OLD.body!=NEW.body)
AND NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=NEW.id) BEGIN
    INSERT INTO webhook_events VALUES(NEW.repository_id,'pr',json_object('id',NEW.id,'action','updated','state',NEW.state));
END;
CREATE TRIGGER IF NOT EXISTS webhook_review AFTER INSERT ON reviews BEGIN
    INSERT INTO webhook_events SELECT repository_id,'review',json_object('id',NEW.id,'pr_id',NEW.pull_request_id,'decision',NEW.decision)
        FROM pull_requests WHERE id=NEW.pull_request_id AND NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=NEW.pull_request_id);
END;
DROP TRIGGER IF EXISTS webhook_run_created;
DROP TRIGGER IF EXISTS webhook_run_changed;
CREATE TRIGGER webhook_run_created AFTER INSERT ON runs
WHEN NEW.state IN (SELECT name FROM run_state_names) BEGIN
    INSERT INTO webhook_events SELECT repository_id,'run',json_object('id',NEW.id,'state',NEW.state) FROM tasks WHERE id=NEW.task_id;
END;
CREATE TRIGGER webhook_run_changed AFTER UPDATE OF state ON runs
WHEN OLD.state!=NEW.state AND NEW.state IN (SELECT name FROM run_state_names) BEGIN
    INSERT INTO webhook_events SELECT repository_id,'run',json_object('id',NEW.id,'state',NEW.state) FROM tasks WHERE id=NEW.task_id;
END;
CREATE TRIGGER IF NOT EXISTS webhook_deploy_created AFTER INSERT ON deployments BEGIN
    INSERT INTO webhook_events SELECT t.repository_id,'deploy',json_object('id',NEW.id,'run_id',NEW.run_id,'state',NEW.state)
        FROM runs r JOIN tasks t ON t.id=r.task_id WHERE r.id=NEW.run_id;
END;
CREATE TRIGGER IF NOT EXISTS webhook_deploy_changed AFTER UPDATE OF state ON deployments WHEN OLD.state!=NEW.state BEGIN
    INSERT INTO webhook_events SELECT t.repository_id,'deploy',json_object('id',NEW.id,'run_id',NEW.run_id,'state',NEW.state)
        FROM runs r JOIN tasks t ON t.id=r.task_id WHERE r.id=NEW.run_id;
END;
