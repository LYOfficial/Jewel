-- SPDX-License-Identifier: GPL-3.0-or-later
-- Keep the authoritative repository row (and therefore its ID and address).
-- The generation survives restoration even when both changes share a timestamp.
CREATE TABLE IF NOT EXISTS repository_trash_versions (
    repository_id TEXT PRIMARY KEY NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    generation TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS repository_trash (
    repository_id TEXT PRIMARY KEY NOT NULL REFERENCES repositories(id),
    revision TEXT NOT NULL,
    deleted_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE VIEW IF NOT EXISTS active_repositories AS
    SELECT r.* FROM repositories r
    WHERE NOT EXISTS (SELECT 1 FROM repository_trash WHERE repository_id=r.id);
CREATE VIEW IF NOT EXISTS repository_trash_states AS
    SELECT r.id AS repository_id,r.owner,r.name,t.deleted_at,
        json_array(r.id,r.owner,r.name,r.default_branch,b.version,v.generation,t.revision,t.deleted_at) AS revision
    FROM repositories r LEFT JOIN default_branch_versions b ON b.repository_id=r.id
    LEFT JOIN repository_trash_versions v ON v.repository_id=r.id
    LEFT JOIN repository_trash t ON t.repository_id=r.id;
CREATE VIEW IF NOT EXISTS trashed_repository_paths AS
    SELECT r.id,r.owner,r.name FROM repository_trash t JOIN repositories r ON r.id=t.repository_id;

CREATE TRIGGER IF NOT EXISTS trash_revoke_tokens AFTER INSERT ON repository_trash BEGIN
    DELETE FROM git_tokens WHERE repository_id=NEW.repository_id;
    DELETE FROM agent_git_tokens WHERE repository_id=NEW.repository_id;
END;

-- Unlike a new creation, a legacy database may contain case variants. Guard
-- the whole address, including moves from a different repository and REPLACE.
CREATE TRIGGER IF NOT EXISTS trash_freeze_repository BEFORE UPDATE ON repositories
WHEN EXISTS (SELECT 1 FROM repository_trash WHERE repository_id IN (OLD.id,NEW.id))
    OR EXISTS (SELECT 1 FROM trashed_repository_paths
        WHERE owner=NEW.owner COLLATE NOCASE AND name=NEW.name COLLATE NOCASE)
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
CREATE TRIGGER IF NOT EXISTS trash_reserve_repository BEFORE INSERT ON repositories
WHEN EXISTS (SELECT 1 FROM repository_trash WHERE repository_id=NEW.id)
    OR EXISTS (SELECT 1 FROM trashed_repository_paths
        WHERE owner=NEW.owner COLLATE NOCASE AND name=NEW.name COLLATE NOCASE)
BEGIN
    -- Import publication does not check rows_affected; it must roll back.
    SELECT RAISE(ABORT,'repository trashed') WHERE EXISTS (
        SELECT 1 FROM import_installs WHERE item_id=NEW.id);
    SELECT RAISE(IGNORE);
END;
CREATE TRIGGER IF NOT EXISTS trash_reserve_creation BEFORE INSERT ON repository_creations
WHEN EXISTS (SELECT 1 FROM trashed_repository_paths WHERE id=NEW.id OR
    (owner=NEW.owner COLLATE NOCASE AND name=NEW.name COLLATE NOCASE))
BEGIN SELECT RAISE(IGNORE); END;
CREATE TRIGGER IF NOT EXISTS trash_reserve_rename BEFORE INSERT ON repository_rename_intents
WHEN EXISTS (SELECT 1 FROM trashed_repository_paths WHERE id=NEW.repository_id OR
    (owner=NEW.owner COLLATE NOCASE AND name COLLATE NOCASE IN (NEW.previous,NEW.target)))
BEGIN SELECT RAISE(IGNORE); END;
CREATE TRIGGER IF NOT EXISTS trash_move_rename BEFORE UPDATE OF repository_id,owner,previous,target ON repository_rename_intents
WHEN EXISTS (SELECT 1 FROM trashed_repository_paths WHERE id=NEW.repository_id OR
    (owner=NEW.owner COLLATE NOCASE AND name COLLATE NOCASE IN (NEW.previous,NEW.target)))
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;

-- Scope strings do not have foreign keys: workflow values use the ID, model
-- profiles the literal path. Import installation also claims a path by name.
CREATE TRIGGER IF NOT EXISTS trash_workflow_insert BEFORE INSERT ON workflow_values
WHEN EXISTS (SELECT 1 FROM repository_trash WHERE NEW.scope='repository:'||repository_id)
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
CREATE TRIGGER IF NOT EXISTS trash_workflow_update BEFORE UPDATE OF scope ON workflow_values
WHEN EXISTS (SELECT 1 FROM repository_trash WHERE NEW.scope='repository:'||repository_id)
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
CREATE TRIGGER IF NOT EXISTS trash_model_insert BEFORE INSERT ON model_profiles
WHEN EXISTS (SELECT 1 FROM trashed_repository_paths WHERE NEW.scope='repository:'||owner||'/'||name)
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
CREATE TRIGGER IF NOT EXISTS trash_model_update BEFORE UPDATE OF scope ON model_profiles
WHEN EXISTS (SELECT 1 FROM trashed_repository_paths WHERE NEW.scope='repository:'||owner||'/'||name)
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
CREATE TRIGGER IF NOT EXISTS trash_import_insert BEFORE INSERT ON import_items
WHEN NEW.state IN ('queued','running','succeeded') AND EXISTS (
    SELECT 1 FROM trashed_repository_paths WHERE id=NEW.id OR
        (owner=NEW.target_owner COLLATE NOCASE AND name=NEW.target_name COLLATE NOCASE))
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
CREATE TRIGGER IF NOT EXISTS trash_import_update BEFORE UPDATE ON import_items
WHEN NEW.state IN ('queued','running','succeeded') AND EXISTS (
    SELECT 1 FROM trashed_repository_paths WHERE id=NEW.id OR
        (owner=NEW.target_owner COLLATE NOCASE AND name=NEW.target_name COLLATE NOCASE))
BEGIN SELECT RAISE(ABORT,'repository trashed'); END;
CREATE TRIGGER IF NOT EXISTS trash_reserve_install BEFORE INSERT ON import_installs
WHEN EXISTS (SELECT 1 FROM import_items i JOIN trashed_repository_paths r
    ON r.id=i.id OR (r.owner=i.target_owner COLLATE NOCASE AND r.name=i.target_name COLLATE NOCASE)
    WHERE i.id=NEW.item_id)
BEGIN SELECT RAISE(IGNORE); END;
