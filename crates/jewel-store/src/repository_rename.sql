-- SPDX-License-Identifier: GPL-3.0-or-later
-- A logout must invalidate publication without erasing recovery evidence.
CREATE TABLE IF NOT EXISTS repository_rename_intents (
    repository_id TEXT PRIMARY KEY REFERENCES repositories(id),
    owner TEXT NOT NULL, previous TEXT NOT NULL, target TEXT NOT NULL,
    nonce TEXT NOT NULL UNIQUE, actor TEXT NOT NULL, session_hash TEXT NOT NULL,
    committed INTEGER NOT NULL DEFAULT 0 CHECK(committed IN (0,1)),
    CHECK(previous <> target COLLATE NOCASE)
);

-- Old clone URLs must never acquire a different destination, even if the
-- repository is renamed again or eventually deleted.
CREATE TABLE IF NOT EXISTS retired_repository_names (
    owner TEXT NOT NULL COLLATE NOCASE, name TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY(owner,name)
);
CREATE VIEW IF NOT EXISTS reserved_repository_names(owner,name) AS
    SELECT owner,name FROM retired_repository_names
    UNION ALL SELECT owner,previous FROM repository_rename_intents
    UNION ALL SELECT owner,target FROM repository_rename_intents;

-- These writers check RETURNING or rows_affected. Skip a conflicting row so
-- even an older binary takes the same path as an occupied repository name.
CREATE TRIGGER IF NOT EXISTS reserve_rename_creation BEFORE INSERT ON repository_creations
WHEN EXISTS (SELECT 1 FROM reserved_repository_names
    WHERE owner=NEW.owner COLLATE NOCASE AND name=NEW.name COLLATE NOCASE)
BEGIN SELECT RAISE(IGNORE); END;
CREATE TRIGGER IF NOT EXISTS reserve_rename_import BEFORE INSERT ON import_installs
WHEN EXISTS (SELECT 1 FROM import_items i JOIN reserved_repository_names n
    ON n.owner=i.target_owner COLLATE NOCASE AND n.name=i.target_name COLLATE NOCASE
    WHERE i.id=NEW.item_id)
BEGIN SELECT RAISE(IGNORE); END;
CREATE TRIGGER IF NOT EXISTS reserve_rename_insert BEFORE INSERT ON repositories
WHEN EXISTS (SELECT 1 FROM reserved_repository_names
    WHERE owner=NEW.owner COLLATE NOCASE AND name=NEW.name COLLATE NOCASE)
BEGIN
    -- Import publication does not check the row count. A stale install must
    -- abort its transaction rather than publish Git without a database row.
    SELECT RAISE(ABORT,'repository name reserved') WHERE EXISTS (
        SELECT 1 FROM import_installs WHERE item_id=NEW.id);
    SELECT RAISE(IGNORE);
END;
CREATE TRIGGER IF NOT EXISTS reserve_rename_update BEFORE UPDATE OF owner,name ON repositories
WHEN EXISTS (SELECT 1 FROM reserved_repository_names
    WHERE owner=NEW.owner COLLATE NOCASE AND name=NEW.name COLLATE NOCASE)
AND NOT EXISTS (SELECT 1 FROM repository_rename_intents WHERE repository_id=OLD.id
    AND owner=OLD.owner AND owner=NEW.owner AND previous=OLD.name AND target=NEW.name AND NOT committed)
BEGIN SELECT RAISE(ABORT,'repository name reserved'); END;

-- Keep the existing run, retry and deployment fences across upgrades. Old
-- default-branch writers also need to stop before preparing a HEAD change.
CREATE VIEW IF NOT EXISTS switching_repositories(repository_id) AS
    SELECT repository_id FROM default_branch_intents
    UNION ALL SELECT repository_id FROM repository_rename_intents;
DROP VIEW IF EXISTS switching_runs;
CREATE VIEW switching_runs AS
    SELECT r.id FROM runs r JOIN tasks t ON t.id=r.task_id
    JOIN switching_repositories s ON s.repository_id=t.repository_id;
CREATE TRIGGER IF NOT EXISTS reserve_rename_default BEFORE INSERT ON default_branch_intents
WHEN EXISTS (SELECT 1 FROM repository_rename_intents WHERE repository_id=NEW.repository_id)
BEGIN SELECT RAISE(ABORT,'repository rename pending'); END;
