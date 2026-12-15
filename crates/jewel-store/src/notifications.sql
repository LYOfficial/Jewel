-- SPDX-License-Identifier: GPL-3.0-or-later
-- Installed once in the same transaction as the backfill. Only references,
-- never messages, log data, or credentials, are kept in this index.
CREATE TABLE notification_items (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    kind TEXT NOT NULL, resource TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE(kind,resource)
);
CREATE TABLE notification_reads (
    item TEXT NOT NULL REFERENCES notification_items(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id), PRIMARY KEY(item,user_id)
);
CREATE TABLE notification_signers (
    item TEXT NOT NULL REFERENCES notification_items(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id), PRIMARY KEY(item,user_id)
);

INSERT INTO notification_items(kind,resource,created_at)
    SELECT 'run',id,updated_at FROM runs WHERE state IN ('NeedsHuman','MergeConflict','DeployFailed','VerifyFailed','RolledBack','Reviewing')
    UNION ALL SELECT 'review',id,updated_at FROM pull_requests WHERE state='open' AND id NOT IN (SELECT local_id FROM import_origins)
    UNION ALL SELECT 'deployment',id,updated_at FROM deployments WHERE state IN ('failed','rolled_back')
    UNION ALL SELECT 'job',id,coalesce(finished_at,created_at) FROM jobs WHERE state='failed';

CREATE TRIGGER notify_run AFTER UPDATE OF state ON runs WHEN NEW.state!=OLD.state BEGIN
    DELETE FROM notification_items WHERE kind='run' AND resource=NEW.id;
    INSERT INTO notification_items(kind,resource) SELECT 'run',NEW.id
        WHERE NEW.state IN ('NeedsHuman','MergeConflict','DeployFailed','VerifyFailed','RolledBack','Reviewing');
END;
CREATE TRIGGER notify_job AFTER UPDATE OF state ON jobs WHEN NEW.state!=OLD.state BEGIN
    DELETE FROM notification_items WHERE kind='job' AND resource=NEW.id;
    INSERT INTO notification_items(kind,resource) SELECT 'job',NEW.id WHERE NEW.state='failed';
END;
CREATE TRIGGER notify_deployment AFTER UPDATE OF state ON deployments WHEN NEW.state!=OLD.state BEGIN
    DELETE FROM notification_items WHERE kind='deployment' AND resource=NEW.id;
    INSERT INTO notification_items(kind,resource) SELECT 'deployment',NEW.id WHERE NEW.state IN ('failed','rolled_back');
END;
CREATE TRIGGER notify_new_pull AFTER INSERT ON pull_requests
    WHEN NEW.state='open' AND NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=NEW.id) BEGIN
    INSERT INTO notification_items(kind,resource) VALUES ('review',NEW.id);
END;
CREATE TRIGGER notify_pull AFTER UPDATE OF body,state ON pull_requests BEGIN
    DELETE FROM notification_items WHERE kind='review' AND resource=NEW.id;
    INSERT INTO notification_items(kind,resource) SELECT 'review',NEW.id
        WHERE NEW.state='open' AND NOT EXISTS (SELECT 1 FROM import_origins WHERE local_id=NEW.id);
END;
CREATE TRIGGER notify_signature AFTER INSERT ON merge_signature_wait BEGIN
    DELETE FROM notification_items WHERE kind='signature' AND resource=NEW.pr_id;
    INSERT INTO notification_items(kind,resource) VALUES ('signature',NEW.pr_id);
END;
CREATE TRIGGER retire_signature AFTER DELETE ON merge_signature_wait BEGIN
    DELETE FROM notification_items WHERE kind='signature' AND resource=OLD.pr_id;
END;

-- Pre-upgrade waits did not store the missing signers. Wake just those
-- candidates for the normal checked merge path to reconstruct the evidence.
DELETE FROM merge_signature_wait;
