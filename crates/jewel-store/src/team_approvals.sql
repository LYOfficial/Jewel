-- SPDX-License-Identifier: GPL-3.0-or-later
-- Keep the assignment even if the team disappears: neither deleting the team
-- nor reusing its name may remove or satisfy a required approval.
CREATE TABLE IF NOT EXISTS path_team_approvers (
    repository_id TEXT NOT NULL REFERENCES path_policies(repository_id),
    pattern TEXT NOT NULL, team_id TEXT NOT NULL, username TEXT NOT NULL,
    PRIMARY KEY(repository_id,pattern,team_id)
);
CREATE INDEX IF NOT EXISTS path_rules_by_team ON path_team_approvers(team_id,repository_id);

-- A rolled-back binary can reconcile a durable Git receipt, but it cannot
-- evaluate a team rule, including whether a proposed tree matches its paths.
CREATE TRIGGER IF NOT EXISTS require_team_policy_writer BEFORE UPDATE ON path_policies
WHEN EXISTS (SELECT 1 FROM path_team_approvers WHERE repository_id=OLD.repository_id)
BEGIN SELECT RAISE(ABORT,'team policy requires upgrade'); END;
CREATE TRIGGER IF NOT EXISTS require_team_policy_reader BEFORE INSERT ON merge_intents
WHEN EXISTS (SELECT 1 FROM path_team_approvers a JOIN path_policies p USING(repository_id)
    WHERE a.repository_id=NEW.repository_id AND NEW.team_policy_revision IS NOT p.revision)
BEGIN SELECT RAISE(ABORT,'team policy requires upgrade'); END;

-- This is also the source of eligible recipients for signature notifications.
-- Direct, inherited and public Git access do not qualify a team for signing.
CREATE VIEW IF NOT EXISTS eligible_team_approvers AS
    SELECT g.repository_id,t.id AS team_id,o.slug||'/'||t.name AS username,m.user_id
    FROM team_grants g JOIN repositories r ON r.id=g.repository_id
    JOIN organization_teams t ON t.id=g.team_id
    JOIN organizations o ON o.id=t.organization_id AND o.slug=r.owner
    JOIN team_members m ON m.team_id=t.id
    JOIN organization_memberships om ON om.organization_id=o.id AND om.user_id=m.user_id
    JOIN users u ON u.id=m.user_id JOIN auth_accounts a ON a.user_id=u.id
    WHERE g.role IN ('read','write') AND u.kind='human' AND NOT u.is_superadmin
        AND NOT a.must_change_password;

CREATE TABLE IF NOT EXISTS team_signatures (
    pr_id TEXT NOT NULL REFERENCES pull_requests(id), repository_id TEXT NOT NULL,
    edit_revision INTEGER NOT NULL, source_oid TEXT NOT NULL, target_oid TEXT NOT NULL,
    policy_revision INTEGER NOT NULL, pattern TEXT NOT NULL, team_id TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id), created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY(pr_id,edit_revision,source_oid,target_oid,policy_revision,pattern,team_id,user_id),
    FOREIGN KEY(repository_id,pattern,team_id)
        REFERENCES path_team_approvers(repository_id,pattern,team_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS signatures_by_assignment ON team_signatures(repository_id,pattern,team_id);
CREATE INDEX IF NOT EXISTS signatures_by_member ON team_signatures(user_id,team_id);

-- Keep the two-column wait compatible with older writers. REPLACE retires
-- this evidence even when the old binary parks the same PR and job again.
CREATE TABLE IF NOT EXISTS team_wait_policies (
    pr_id TEXT PRIMARY KEY NOT NULL REFERENCES merge_signature_wait(pr_id) ON DELETE CASCADE,
    policy_revision INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS team_wait_matches (
    pr_id TEXT NOT NULL REFERENCES team_wait_policies(pr_id) ON DELETE CASCADE,
    team_id TEXT NOT NULL, pending INTEGER NOT NULL,
    PRIMARY KEY(pr_id,team_id)
);
CREATE INDEX IF NOT EXISTS waits_by_team ON team_wait_matches(team_id,pr_id);

-- Only an unversioned wait needs the conservative repository-wide fallback.
-- Recheck these on every upgrade, including after a downgrade, without
-- discarding successful jobs or disturbing a checked, empty match set.
CREATE VIEW IF NOT EXISTS unchecked_team_waits AS
    SELECT w.pr_id,a.team_id,p.repository_id FROM merge_signature_wait w
    JOIN pull_requests p ON p.id=w.pr_id JOIN path_policies v USING(repository_id)
    JOIN path_team_approvers a USING(repository_id)
    LEFT JOIN team_wait_policies m ON m.pr_id=w.pr_id
    WHERE m.policy_revision IS NOT v.revision;
DELETE FROM merge_signature_wait WHERE pr_id IN (SELECT pr_id FROM unchecked_team_waits);

DROP VIEW IF EXISTS team_approval_waits;
CREATE VIEW team_approval_waits AS
    SELECT m.pr_id,m.team_id,p.repository_id FROM team_wait_matches m
    JOIN pull_requests p ON p.id=m.pr_id
    UNION ALL SELECT pr_id,team_id,repository_id FROM unchecked_team_waits;

DROP TRIGGER IF EXISTS record_team_signature;
CREATE TRIGGER record_team_signature AFTER INSERT ON team_signatures BEGIN
    INSERT INTO audit_log(event) VALUES(json_object('event','path_approval.signed',
        'actor',NEW.user_id,'pull_request_id',NEW.pr_id,'repository_id',NEW.repository_id,
        'team_id',NEW.team_id,'pattern',NEW.pattern,'policy_revision',NEW.policy_revision,
        'edit_revision',NEW.edit_revision,'source_oid',NEW.source_oid,'target_oid',NEW.target_oid));
    DELETE FROM merge_signature_wait WHERE pr_id=NEW.pr_id AND EXISTS (
        SELECT 1 FROM team_approval_waits WHERE pr_id=NEW.pr_id AND team_id=NEW.team_id);
END;

-- A live join alone would resurrect signatures on re-grant. T1 also removes
-- team_members when a user leaves the organization or loses their account.
-- Wake parked PRs even for unsigned members so their recipients are rebuilt.
CREATE TRIGGER IF NOT EXISTS revoke_team_member_signatures AFTER DELETE ON team_members BEGIN
    DELETE FROM team_signatures WHERE team_id=OLD.team_id AND user_id=OLD.user_id;
    DELETE FROM merge_signature_wait WHERE pr_id IN
        (SELECT pr_id FROM team_approval_waits WHERE team_id=OLD.team_id);
END;
CREATE TRIGGER IF NOT EXISTS move_team_member_signatures AFTER UPDATE ON team_members
WHEN OLD.team_id<>NEW.team_id OR OLD.user_id<>NEW.user_id BEGIN
    DELETE FROM team_signatures WHERE team_id=OLD.team_id AND user_id=OLD.user_id;
    DELETE FROM merge_signature_wait WHERE pr_id IN
        (SELECT pr_id FROM team_approval_waits WHERE team_id IN (OLD.team_id,NEW.team_id));
END;
CREATE TRIGGER IF NOT EXISTS wake_new_team_member AFTER INSERT ON team_members BEGIN
    DELETE FROM merge_signature_wait WHERE pr_id IN
        (SELECT pr_id FROM team_approval_waits WHERE team_id=NEW.team_id);
END;
CREATE TRIGGER IF NOT EXISTS revoke_team_grant_signatures AFTER DELETE ON team_grants BEGIN
    DELETE FROM team_signatures WHERE team_id=OLD.team_id AND repository_id=OLD.repository_id;
    DELETE FROM merge_signature_wait WHERE pr_id IN
        (SELECT pr_id FROM team_approval_waits WHERE team_id=OLD.team_id AND repository_id=OLD.repository_id);
END;
CREATE TRIGGER IF NOT EXISTS move_team_grant_signatures AFTER UPDATE ON team_grants
WHEN OLD.team_id<>NEW.team_id OR OLD.repository_id<>NEW.repository_id BEGIN
    DELETE FROM team_signatures WHERE team_id=OLD.team_id AND repository_id=OLD.repository_id;
    DELETE FROM merge_signature_wait WHERE pr_id IN
        (SELECT pr_id FROM team_approval_waits WHERE (team_id=OLD.team_id AND repository_id=OLD.repository_id)
            OR (team_id=NEW.team_id AND repository_id=NEW.repository_id));
END;
CREATE TRIGGER IF NOT EXISTS wake_new_team_grant AFTER INSERT ON team_grants BEGIN
    DELETE FROM merge_signature_wait WHERE pr_id IN
        (SELECT pr_id FROM team_approval_waits WHERE team_id=NEW.team_id AND repository_id=NEW.repository_id);
END;
CREATE TRIGGER IF NOT EXISTS suspend_team_signer AFTER UPDATE OF must_change_password ON auth_accounts
WHEN OLD.must_change_password<>NEW.must_change_password BEGIN
    DELETE FROM team_signatures WHERE user_id=OLD.user_id AND NEW.must_change_password;
    DELETE FROM merge_signature_wait WHERE pr_id IN
        (SELECT w.pr_id FROM team_approval_waits w JOIN team_members m USING(team_id) WHERE m.user_id=OLD.user_id);
END;
