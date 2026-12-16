-- SPDX-License-Identifier: GPL-3.0-or-later
-- Use the latest attempt, never the last successful snapshot shown on a card.
CREATE VIEW IF NOT EXISTS server_storage_v1 AS
SELECT s.id, s.status, h.checked_at,
    CASE WHEN h.disk_available_bytes IS NULL OR h.disk_available_bytes<0 THEN 'unknown'
         WHEN h.disk_available_bytes<1073741824 THEN 'disk_critical'
         WHEN h.disk_available_bytes<2147483648 OR h.disk_available_bytes*10<h.disk_total_bytes THEN 'disk_low'
         ELSE 'ok' END AS disk,
    json_extract(h.workspace_cleanup,'$.failed')=1 OR json_extract(h.workspace_cleanup,'$.errors')>0 AS cleanup_error
FROM servers s LEFT JOIN probe_history h ON h.status='ready' AND h.id=(
    SELECT id FROM probe_history WHERE server_id=s.id ORDER BY id DESC LIMIT 1);

CREATE VIEW IF NOT EXISTS storage_alerts_v1 AS
SELECT id AS resource,disk AS kind,checked_at FROM server_storage_v1
    WHERE status='ready' AND disk IN ('disk_low','disk_critical')
UNION ALL
SELECT id,'cleanup_error',checked_at FROM server_storage_v1 WHERE status='ready' AND cleanup_error;

-- A failed probe hides the alerts. Only a successful sample can retire them.
-- Keep receipts independent: fixing cleanup must not re-issue a disk warning.
CREATE TRIGGER IF NOT EXISTS notify_storage_v1 AFTER INSERT ON probe_history WHEN NEW.status='ready' BEGIN
    DELETE FROM notification_items WHERE resource=NEW.server_id
        AND kind IN ('disk_low','disk_critical','cleanup_error')
        AND kind NOT IN (SELECT kind FROM storage_alerts_v1 WHERE resource=NEW.server_id);
    INSERT INTO notification_items(kind,resource,created_at)
        SELECT kind,resource,checked_at FROM storage_alerts_v1 WHERE resource=NEW.server_id
        ON CONFLICT(kind,resource) DO NOTHING;
END;

CREATE TRIGGER IF NOT EXISTS retire_storage_v1 AFTER DELETE ON servers BEGIN
    DELETE FROM notification_items WHERE resource=OLD.id AND kind IN ('disk_low','disk_critical','cleanup_error');
END;

INSERT INTO notification_items(kind,resource,created_at)
    SELECT kind,resource,checked_at FROM storage_alerts_v1 WHERE true
    ON CONFLICT(kind,resource) DO NOTHING;

-- Upgrade independently of the existing disk triggers. A busy inventory is
-- unknown, not a recovery: hide the occurrence but preserve its read receipts.
CREATE VIEW IF NOT EXISTS artifact_pressure_v1 AS
SELECT id,checked_at,
    CASE WHEN typeof(cap)!='integer' OR cap<=0 OR typeof(used)!='integer' OR used<0 THEN 'unknown'
         WHEN used>=cap THEN 'artifact_full'
         WHEN used*10>=cap*9 THEN 'artifact_low'
         ELSE 'ok' END AS level
FROM (SELECT s.id,h.checked_at,json_extract(h.artifact_quota,'$.limit_bytes') AS cap,
             json_extract(h.artifact_quota,'$.used_bytes') AS used
      FROM servers s LEFT JOIN probe_history h ON h.status='ready' AND h.id=(
          SELECT id FROM probe_history WHERE server_id=s.id ORDER BY id DESC LIMIT 1)
      WHERE s.status='ready');

CREATE TRIGGER IF NOT EXISTS notify_artifacts_v1 AFTER INSERT ON probe_history WHEN NEW.status='ready' BEGIN
    DELETE FROM notification_items WHERE resource=NEW.server_id AND kind IN ('artifact_low','artifact_full')
        AND EXISTS (SELECT 1 FROM artifact_pressure_v1 WHERE id=NEW.server_id AND level NOT IN ('unknown',kind));
    INSERT INTO notification_items(kind,resource,created_at)
        SELECT level,id,checked_at FROM artifact_pressure_v1 WHERE id=NEW.server_id AND level IN ('artifact_low','artifact_full')
        ON CONFLICT(kind,resource) DO NOTHING;
END;

CREATE TRIGGER IF NOT EXISTS retire_artifacts_v1 AFTER DELETE ON servers BEGIN
    DELETE FROM notification_items WHERE resource=OLD.id AND kind IN ('artifact_low','artifact_full');
END;

INSERT INTO notification_items(kind,resource,created_at)
    SELECT level,id,checked_at FROM artifact_pressure_v1 WHERE level IN ('artifact_low','artifact_full')
    ON CONFLICT(kind,resource) DO NOTHING;

-- Only a complete exclusive-cache measurement below 8 GiB idle retires an
-- episode. An absent Engine, older probe or failed request cannot prove GC.
CREATE VIEW IF NOT EXISTS build_cache_pressure_v1 AS
SELECT id,checked_at,
    CASE WHEN typeof(total)!='integer' OR typeof(idle)!='integer' OR idle<0 OR idle>total THEN 'unknown'
         WHEN idle>=8589934592 THEN 'cache_high' ELSE 'ok' END AS level
FROM (SELECT s.id,h.checked_at,json_extract(h.build_cache,'$.bytes') AS total,
             json_extract(h.build_cache,'$.idle_bytes') AS idle
      FROM servers s JOIN probe_history h ON h.status='ready' AND h.id=(
          SELECT id FROM probe_history WHERE server_id=s.id ORDER BY id DESC LIMIT 1)
      WHERE s.status='ready' AND h.build_cache IS NOT NULL);

CREATE TRIGGER IF NOT EXISTS notify_build_cache_v1 AFTER INSERT ON probe_history
WHEN NEW.status='ready' AND NEW.build_cache IS NOT NULL BEGIN
    DELETE FROM notification_items WHERE resource=NEW.server_id AND kind='cache_high'
        AND EXISTS (SELECT 1 FROM build_cache_pressure_v1 WHERE id=NEW.server_id AND level='ok');
    INSERT INTO notification_items(kind,resource,created_at)
        SELECT level,id,checked_at FROM build_cache_pressure_v1 WHERE id=NEW.server_id AND level='cache_high'
        ON CONFLICT(kind,resource) DO NOTHING;
END;

CREATE TRIGGER IF NOT EXISTS retire_build_cache_v1 AFTER DELETE ON servers BEGIN
    DELETE FROM notification_items WHERE resource=OLD.id AND kind='cache_high';
END;

INSERT INTO notification_items(kind,resource,created_at)
    SELECT level,id,checked_at FROM build_cache_pressure_v1 WHERE level='cache_high'
    ON CONFLICT(kind,resource) DO NOTHING;
