-- SPDX-License-Identifier: GPL-3.0-or-later
CREATE VIEW IF NOT EXISTS merge_ready_queue_v2 AS
    SELECT run_id,repository_id,
        row_number() OVER (PARTITION BY repository_id,target_branch ORDER BY queued_at,run_id) position
    FROM merge_candidates c WHERE held=0 AND coalesce(job_state,'') NOT IN ('failed','cancelled')
    AND NOT EXISTS (SELECT 1 FROM merge_signature_wait w WHERE w.pr_id=c.pr_id AND w.job_id=c.job_id);

-- T1 creates this view IF NOT EXISTS and also consults it under the write
-- lock before parking a check or preparing a Git commit. Exclude the entire
-- repository while any team assignment exists, even after team deletion.
DROP VIEW IF EXISTS merge_ready_queue;
CREATE VIEW merge_ready_queue AS
    SELECT run_id,position FROM merge_ready_queue_v2 q
    WHERE NOT EXISTS (SELECT 1 FROM path_team_approvers a WHERE a.repository_id=q.repository_id);
