// SPDX-License-Identifier: GPL-3.0-or-later
//! A release is bound before merge. Only the reviewed merge transaction can queue it.
use super::{Store, StoreError};
use jewel_core::RunState;
use serde::Serialize;
use sqlx::{Sqlite, Transaction};

pub(super) async fn migrate(pool: &sqlx::SqlitePool) -> Result<(), StoreError> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS release_transfers (
        deployment_id TEXT PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
        digest TEXT NOT NULL, total INTEGER NOT NULL CHECK(total>0),
        confirmed INTEGER NOT NULL CHECK(confirmed BETWEEN 0 AND total),
        resumed_at INTEGER NOT NULL, manifests INTEGER NOT NULL,
        rtt_us INTEGER, bytes_per_second INTEGER, estimate_ms INTEGER, elapsed_ms INTEGER,
        updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TransferProgress {
    pub total: i64,
    pub confirmed: i64,
    pub resumed_at: i64,
    pub manifests: i64,
    pub rtt_us: Option<i64>,
    pub bytes_per_second: Option<i64>,
    pub estimate_ms: Option<i64>,
    pub elapsed_ms: Option<i64>,
    pub updated_at: String,
}

#[derive(Debug, Serialize)]
pub struct DeploymentDetail {
    #[serde(flatten)]
    pub record: super::DeploymentRecord<Option<String>>,
    pub release_phase: Option<String>,
    pub transfer: Option<TransferProgress>,
}

pub enum RelayUpdate {
    Manifest {
        total: u64,
        received: u64,
    },
    Sending {
        offset: u64,
        rtt_us: u64,
        bytes_per_second: u64,
        estimate_ms: u64,
    },
    Confirmed {
        offset: u64,
        end: u64,
        elapsed_ms: u64,
    },
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ManagedRelease {
    pub run_id: String,
    pub server_id: String,
    pub config_digest: String,
    pub deployment_id: Option<String>,
    pub follow_up_task_id: Option<String>,
    pub phase: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseOutcome {
    Healthy,
    RolledBack,
    RollbackFailed,
    Failed,
}

impl Store {
    /// Keep the latest target-confirmed offset and its Run event in the same transaction.
    /// A fresh manifest can move backwards if the target lost its partial archive.
    pub async fn record_transfer(
        &self,
        id: &str,
        digest: &str,
        update: RelayUpdate,
        message: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run: String = sqlx::query_scalar(
            "SELECT run_id FROM run_releases WHERE deployment_id=? AND phase='transferring'",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::Conflict)?;
        let changed = match update {
            RelayUpdate::Manifest { total, received } => {
                sqlx::query("INSERT INTO release_transfers(deployment_id,digest,total,confirmed,resumed_at,manifests)
                    VALUES(?,?,?,?,?,1) ON CONFLICT(deployment_id) DO UPDATE SET
                    confirmed=excluded.confirmed,resumed_at=excluded.confirmed,manifests=manifests+1,
                    estimate_ms=NULL,elapsed_ms=NULL,updated_at=CURRENT_TIMESTAMP
                    WHERE digest=excluded.digest AND total=excluded.total")
                    .bind(id).bind(digest).bind(total as i64).bind(received as i64).bind(received as i64)
                    .execute(&mut *tx).await?
            }
            RelayUpdate::Sending { offset, rtt_us, bytes_per_second, estimate_ms } => {
                sqlx::query("UPDATE release_transfers SET rtt_us=?,bytes_per_second=?,estimate_ms=?,elapsed_ms=NULL,updated_at=CURRENT_TIMESTAMP
                    WHERE deployment_id=? AND digest=? AND confirmed=? AND confirmed<total")
                    .bind(rtt_us as i64).bind(bytes_per_second as i64).bind(estimate_ms as i64)
                    .bind(id).bind(digest).bind(offset as i64).execute(&mut *tx).await?
            }
            RelayUpdate::Confirmed { offset, end, elapsed_ms } => {
                sqlx::query("UPDATE release_transfers SET confirmed=?,elapsed_ms=?,updated_at=CURRENT_TIMESTAMP
                    WHERE deployment_id=? AND digest=? AND confirmed=? AND confirmed<? AND estimate_ms IS NOT NULL AND elapsed_ms IS NULL")
                    .bind(end as i64).bind(elapsed_ms as i64).bind(id).bind(digest).bind(offset as i64)
                    .bind(end as i64).execute(&mut *tx).await?
            }
        };
        if changed.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        sqlx::query(
            "INSERT INTO run_events(run_id,sequence,state,message)
            SELECT ?,coalesce(max(sequence),-1)+1,'Deploying',? FROM run_events WHERE run_id=?",
        )
        .bind(&run)
        .bind(message)
        .bind(&run)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn bind_release(
        &self,
        run: &str,
        server: &str,
        digest: &str,
        actor: &str,
    ) -> Result<(), StoreError> {
        self.bind_release_for(run, server, digest, actor, false)
            .await
    }

    pub async fn bind_release_for(
        &self,
        run: &str,
        server: &str,
        digest: &str,
        actor: &str,
        delegated: bool,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if delegated && !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM authorized_run_servers WHERE run_id=? AND user_id=? AND server_id=? AND deploy)")
            .bind(run).bind(actor).bind(server).fetch_one(&mut *tx).await? {return Err(StoreError::Forbidden);}
        super::proxy::check_release(&mut tx, server, run, Some(digest)).await?;
        let result = sqlx::query("INSERT OR IGNORE INTO run_releases(run_id, server_id, config_digest, delegated_by)
            SELECT r.id, s.id, ?, ? FROM runs r, servers s WHERE r.id = ? AND r.state IN ('Created','Queued','Planning','Working','Reviewing')
            AND NOT EXISTS(SELECT 1 FROM merge_intents WHERE run_id=r.id)
            AND NOT EXISTS(SELECT 1 FROM publication_intents WHERE run_id=r.id)
            AND s.id = ? AND s.role = 'deploy' AND s.status = 'ready' AND s.host_key_confirmed = 1")
            .bind(digest).bind(delegated.then_some(actor)).bind(run).bind(server).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidTransition(
                "release already bound or target not ready".into(),
            ));
        }
        sqlx::query("INSERT INTO audit_log(event) VALUES (?)")
            .bind(serde_json::json!({"event":"release.bound","actor":actor,"run_id":run,"server_id":server,"config_digest":digest}).to_string())
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn release(&self, run: &str) -> Result<ManagedRelease, StoreError> {
        sqlx::query_as("SELECT * FROM run_releases WHERE run_id = ?")
            .bind(run)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn is_managed_deployment(&self, id: &str) -> Result<bool, StoreError> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM run_releases WHERE deployment_id = ?)")
                .bind(id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub(super) async fn record_merge(
        tx: &mut Transaction<'_, Sqlite>,
        run: &str,
        revision: &str,
    ) -> Result<(), StoreError> {
        let server: Option<String> = sqlx::query_scalar(
            "SELECT server_id FROM run_releases WHERE run_id=? AND phase='bound'",
        )
        .bind(run)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(server) = server else {
            return Self::transition_in(tx, run, RunState::Merged, &format!("merged {revision}"))
                .await;
        };
        let id = uuid::Uuid::now_v7().to_string();
        Self::transition_in(
            tx,
            run,
            RunState::Merged,
            &format!("merged {revision}; deployment {id} queued"),
        )
        .await?;
        sqlx::query("INSERT INTO deployments(id, run_id, server_id, revision, state, health) VALUES (?, ?, ?, ?, 'queued', 'pending')")
            .bind(&id).bind(run).bind(server).bind(revision).execute(&mut **tx).await?;
        sqlx::query("UPDATE run_releases SET deployment_id=?, phase='queued' WHERE run_id=?")
            .bind(id)
            .bind(run)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    pub async fn pending_releases(&self) -> Result<Vec<ManagedRelease>, StoreError> {
        Ok(sqlx::query_as(
            "SELECT b.* FROM run_releases b JOIN deployments d ON d.id=b.deployment_id
            WHERE b.phase IN ('queued','executing','transferring') ORDER BY d.rowid",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn start_release_plan(&self, id: &str) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !Self::release_allowed(&mut tx, id).await? {
            return Err(StoreError::InvalidTransition("server_access_denied".into()));
        }
        let binding: ManagedRelease =
            sqlx::query_as("SELECT * FROM run_releases WHERE deployment_id=?")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        super::proxy::check_release(
            &mut tx,
            &binding.server_id,
            &binding.run_id,
            Some(&binding.config_digest),
        )
        .await?;
        let updated = sqlx::query("UPDATE run_releases SET phase='executing' WHERE deployment_id=? AND phase='transferring'")
            .bind(id).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn release_allowed(
        tx: &mut Transaction<'_, Sqlite>,
        id: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM run_releases b WHERE b.deployment_id=? AND b.delegated_by IS NOT NULL
            AND NOT EXISTS(SELECT 1 FROM authorized_run_servers a WHERE a.user_id=b.delegated_by AND a.run_id=b.run_id AND a.server_id=b.server_id AND a.deploy))")
            .bind(id).fetch_one(&mut **tx).await?)
    }

    pub async fn release_authorized(&self, id: &str) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        Self::release_allowed(&mut tx, id).await
    }

    pub async fn finish_release(
        &self,
        id: &str,
        outcome: ReleaseOutcome,
        reason: &str,
    ) -> Result<(), StoreError> {
        self.reconcile_release(id, outcome, reason, false).await
    }

    pub async fn reconcile_release(
        &self,
        id: &str,
        outcome: ReleaseOutcome,
        reason: &str,
        failed_during_deploy: bool,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let binding: ManagedRelease =
            sqlx::query_as("SELECT * FROM run_releases WHERE deployment_id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NotFound)?;
        if binding.phase == "finished" {
            return Ok(());
        }
        if binding.phase != "executing"
            && !(binding.phase == "transferring" && outcome == ReleaseOutcome::Failed)
        {
            return Err(StoreError::Conflict);
        }
        let run = &binding.run_id;
        let (state, health) = match outcome {
            ReleaseOutcome::Healthy => ("succeeded", "healthy"),
            ReleaseOutcome::RolledBack => ("rolled_back", "failed"),
            _ => ("failed", "failed"),
        };
        let mut follow_up = None;
        if outcome == ReleaseOutcome::Failed {
            Self::transition_in(&mut tx, run, RunState::DeployFailed, reason).await?;
            Self::transition_in(
                &mut tx,
                run,
                RunState::NeedsHuman,
                "deployment did not complete; verify target",
            )
            .await?;
        } else {
            if outcome == ReleaseOutcome::Healthy || !failed_during_deploy {
                Self::transition_in(
                    &mut tx,
                    run,
                    RunState::Verifying,
                    "node reported health check result",
                )
                .await?;
            }
            if outcome == ReleaseOutcome::Healthy {
                Self::transition_in(
                    &mut tx,
                    run,
                    RunState::Succeeded,
                    "deployment health check passed",
                )
                .await?;
            } else {
                let failure = if failed_during_deploy {
                    RunState::DeployFailed
                } else {
                    RunState::VerifyFailed
                };
                Self::transition_in(&mut tx, run, failure, reason).await?;
                Self::transition_in(
                    &mut tx,
                    run,
                    RunState::RollingBack,
                    "node attempted rollback",
                )
                .await?;
                if outcome == ReleaseOutcome::RolledBack {
                    Self::transition_in(
                        &mut tx,
                        run,
                        RunState::RolledBack,
                        "rollback health check passed",
                    )
                    .await?;
                } else {
                    Self::transition_in(
                        &mut tx,
                        run,
                        RunState::NeedsHuman,
                        "rollback failed; inspect target",
                    )
                    .await?;
                }
            }
        }
        if outcome != ReleaseOutcome::Healthy {
            let task_id = uuid::Uuid::now_v7().to_string();
            sqlx::query("INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                SELECT ?,t.repository_id,'Investigate failed deployment',json_object('deployment_id',d.id,'run_id',r.id,'revision',d.revision,'server_id',d.server_id,'rollback_revision',d.rollback_revision,'result',?,'reason',?,'checkpoint_ref','refs/jewel/runs/'||r.id),'single','human_required',t.max_rework
                FROM deployments d JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id WHERE d.id=?")
                .bind(&task_id).bind(format!("{outcome:?}")).bind(reason).bind(id).execute(&mut *tx).await?;
            follow_up = Some(task_id);
        }
        sqlx::query(
            "UPDATE deployments SET state=?, health=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
        )
        .bind(state)
        .bind(health)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE run_releases SET phase='finished', follow_up_task_id=? WHERE deployment_id=?",
        )
        .bind(follow_up)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if outcome == ReleaseOutcome::Healthy {
            super::proxy::check_release(
                &mut tx,
                &binding.server_id,
                run,
                Some(&binding.config_digest),
            )
            .await?;
            super::proxy::advance(&mut tx, id, &binding.server_id).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CreatePullRequestInput, CreateReviewInput, CreateServerInput, CreateTaskInput,
        CreateUserInput,
    };

    #[tokio::test]
    async fn release_requires_publication_and_reconciles_failure_only_once(
    ) -> Result<(), StoreError> {
        let path = std::env::temp_dir().join(format!("jewel-release-{}.db", uuid::Uuid::now_v7()));
        let store = Store::connect(&path).await?;
        store
            .create_repository("repo", "acme", "api", "main", "private")
            .await?;
        store
            .create_user(
                "admin",
                &CreateUserInput {
                    username: "admin",
                    display_name: "Admin",
                    kind: "human",
                },
            )
            .await?;
        store
            .create_task(
                "task",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "api",
                    title: "Publish",
                    description: "Ship",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await?;
        store
            .create_server(
                "target",
                &CreateServerInput {
                    name: "deploy",
                    host: "localhost",
                    port: 22,
                    user: "jewel",
                    role: "deploy",
                    region: "test",
                    host_key_confirmed: true,
                    host_key_fingerprint: "SHA256:test",
                    labels: "[]",
                    capacity: 1,
                },
            )
            .await?;
        store.create_run("first", "task").await?;
        assert!(store
            .bind_release("first", "target", "digest", "admin")
            .await
            .is_err());
        store.update_server_status("target", "ready").await?;
        for (run, outcome) in [
            ("first", ReleaseOutcome::Healthy),
            ("second", ReleaseOutcome::RolledBack),
            ("third", ReleaseOutcome::RollbackFailed),
            ("fourth", ReleaseOutcome::Failed),
            ("step-failed", ReleaseOutcome::RolledBack),
            ("next", ReleaseOutcome::Healthy),
        ] {
            if run != "first" {
                store.create_run(run, "task").await?;
            }
            store.bind_release(run, "target", "digest", "admin").await?;
            for next in [
                RunState::Queued,
                RunState::Planning,
                RunState::Working,
                RunState::PrCreated,
                RunState::Reviewing,
            ] {
                store.transition_run(run, next, "start").await?;
            }
            assert!(store
                .transition_run(run, RunState::Approved, "manual")
                .await
                .is_err());
            store
                .create_pull_request(
                    run,
                    &CreatePullRequestInput {
                        owner: "acme",
                        repository: "api",
                        title: "Release",
                        body: "",
                        source_branch: &format!("agent/{run}"),
                        target_branch: "main",
                    },
                )
                .await?;
            store
                .create_review(
                    run,
                    &CreateReviewInput {
                        pull_request_id: run,
                        reviewer_id: "admin",
                        decision: "approve",
                        body: "Ship",
                        source_oid: "source",
                        target_oid: "target",
                    },
                )
                .await?;
            assert!(store
                .merge_pull_request(run, "source", "target", || Err(StoreError::Conflict))
                .await
                .is_err());
            assert_eq!(store.run(run).await?.state, "Reviewing");
            assert!(store.pending_releases().await?.is_empty());
            if run == "first" {
                let prepare = || {
                    Ok(crate::PreparedMerge {
                        tree_oid: "tree".into(),
                        merge_oid: run.into(),
                    })
                };
                let paths = crate::empty_paths();
                let attempt = store
                    .prepare_checked(run, "source", "target", None, &paths, prepare)
                    .await?;
                assert!(!store.run_allows_control(&store.run(run).await?).await?);
                assert!(store
                    .acquire_run_takeover("late", run, "admin", 60)
                    .await
                    .is_err());
                assert!(store
                    .create_review(
                        "late",
                        &CreateReviewInput {
                            pull_request_id: run,
                            reviewer_id: "admin",
                            decision: "request_changes",
                            body: "",
                            source_oid: "source",
                            target_oid: "target",
                        }
                    )
                    .await
                    .is_err());
                assert!(!store.resolve_merge(&attempt, true, |_| Ok(false)).await?);
                assert!(store.run_allows_control(&store.run(run).await?).await?);
                assert!(store.pending_releases().await?.is_empty());
                let next = store
                    .prepare_checked(run, "source", "target", None, &paths, prepare)
                    .await?;
                assert!(store
                    .resolve_merge(&attempt, false, |_| panic!("stale publisher"))
                    .await
                    .is_err());
                sqlx::query("CREATE TRIGGER fail_deploy BEFORE INSERT ON deployments BEGIN SELECT RAISE(ABORT,'interrupted'); END")
                    .execute(store.pool()).await?;
                assert!(matches!(
                    store.resolve_merge(&next, false, |_| Ok(true)).await,
                    Err(StoreError::Database(_))
                ));
                assert_eq!(store.run(run).await?.state, "Reviewing");
                assert_eq!(store.release(run).await?.phase, "bound");
                sqlx::query("DROP TRIGGER fail_deploy")
                    .execute(store.pool())
                    .await?;
                let (a, b) = tokio::join!(
                    store.resolve_merge(&next, true, |_| Ok(true)),
                    store.resolve_merge(&next, true, |_| Ok(true))
                );
                assert_ne!(a?, b?);
                assert_eq!(store.pending_releases().await?.len(), 1);
                assert_eq!(
                    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM deployments WHERE run_id=?")
                        .bind(run)
                        .fetch_one(store.pool())
                        .await?,
                    1
                );
            } else {
                store
                    .merge_pull_request(run, "source", "target", || Ok(run.to_owned()))
                    .await?;
            }
            let id = store.release(run).await?.deployment_id.unwrap();
            assert!(!store.run_allows_control(&store.run(run).await?).await?);
            let deploy = store.claim_deployment(&id).await?;
            assert!(!store.run_allows_control(&store.run(run).await?).await?);
            assert_eq!(deploy.revision, run);
            let protected = store.protected_revisions("target", 1).await?;
            assert!(protected.iter().any(|r| r == run));
            assert!(protected.iter().any(|r| r == "first"));
            assert_eq!(
                deploy.rollback_revision.as_deref(),
                (run != "first").then_some("first")
            );
            assert!(store.claim_deployment(&id).await.is_err());
            if run == "first" {
                let manifest = |received| RelayUpdate::Manifest {
                    total: 100,
                    received,
                };
                store
                    .record_transfer(&id, "sha", manifest(20), "resume")
                    .await?;
                store
                    .record_transfer(
                        &id,
                        "sha",
                        RelayUpdate::Sending {
                            offset: 20,
                            rtt_us: 1500,
                            bytes_per_second: 4096,
                            estimate_ms: 75,
                        },
                        "send",
                    )
                    .await?;
                let sent = store.visible_deployment(&id, None).await?;
                assert_eq!(sent.release_phase.as_deref(), Some("transferring"));
                assert_eq!(sent.transfer.unwrap().confirmed, 20);
                let confirm = || RelayUpdate::Confirmed {
                    offset: 20,
                    end: 100,
                    elapsed_ms: 89,
                };
                store.record_transfer(&id, "sha", confirm(), "ack").await?;
                let count = store.run_events(run).await?.len();
                assert!(store
                    .record_transfer(&id, "sha", confirm(), "duplicate")
                    .await
                    .is_err());
                assert!(store
                    .record_transfer(&id, "other", manifest(0), "wrong")
                    .await
                    .is_err());
                assert_eq!(store.run_events(run).await?.len(), count);
                let progress = store.visible_deployment(&id, None).await?.transfer.unwrap();
                assert_eq!((progress.confirmed, progress.elapsed_ms), (100, Some(89)));
                store
                    .record_transfer(&id, "sha", manifest(0), "target reset")
                    .await?;
                let reset = store.visible_deployment(&id, None).await?.transfer.unwrap();
                assert_eq!(
                    (reset.confirmed, reset.manifests, reset.estimate_ms),
                    (0, 2, None)
                );
                store
                    .record_transfer(&id, "sha", manifest(100), "verified")
                    .await?;
            }
            assert!(store
                .finish_release(&id, ReleaseOutcome::Healthy, "premature")
                .await
                .is_err());
            if outcome != ReleaseOutcome::Failed {
                store.start_release_plan(&id).await?;
                assert!(store
                    .record_transfer(
                        &id,
                        "sha",
                        RelayUpdate::Manifest {
                            total: 100,
                            received: 0
                        },
                        "late"
                    )
                    .await
                    .is_err());
            }
            let (a, b) = tokio::join!(
                store.reconcile_release(&id, outcome, "node status", run == "step-failed"),
                store.reconcile_release(&id, outcome, "node status", run == "step-failed")
            );
            a?;
            b?;
            let binding = store.release(run).await?;
            assert_eq!(binding.phase, "finished");
            assert_eq!(
                binding.follow_up_task_id.is_some(),
                outcome != ReleaseOutcome::Healthy
            );
            let expected = match outcome {
                ReleaseOutcome::Healthy => "Succeeded",
                ReleaseOutcome::RolledBack => "RolledBack",
                _ => "NeedsHuman",
            };
            assert_eq!(store.run(run).await?.state, expected);
            if run == "step-failed" {
                let events = store.run_events(run).await?;
                assert!(events.iter().any(|event| event.state == "DeployFailed"));
                assert!(!events.iter().any(|event| event.state == "Verifying"));
                let original = store.proxy_targets().await?.remove(0);
                assert_eq!(original.revision, "first");
                store
                    .approve_proxy("admin", "app.test", &original.id, 8080, "acme-http01", None)
                    .await?;
            }
        }
        assert_eq!(store.tasks().await?.len(), 5);
        sqlx::query("UPDATE users SET is_superadmin=1 WHERE id='admin'")
            .execute(store.pool())
            .await?;
        let inbox = store.notifications("admin", 1, 10, false).await?;
        assert_eq!(inbox.total, 4);
        assert!(inbox.items.iter().all(|item| item.kind == "deployment"));
        assert_eq!(
            inbox
                .items
                .iter()
                .filter(|item| item.state == "rolled_back")
                .count(),
            2
        );
        let targets = store.proxy_targets().await?;
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].revision, "next");
        let rejected = store.release("second").await?.deployment_id.unwrap();
        assert!(store
            .approve_proxy("admin", "failed.app.test", &rejected, 8080, "none", None)
            .await
            .is_err());
        let pending = store.proxy_routes().await?.remove(0);
        assert!(pending.current);
        assert_eq!(pending.deployment_id, targets[0].id);
        store
            .create_repository("another", "acme", "other", "main", "private")
            .await?;
        store
            .create_task(
                "other-task",
                &CreateTaskInput {
                    owner: "acme",
                    repository: "other",
                    title: "Publish",
                    description: "Ship",
                    mode: "single",
                    merge_policy: "human_required",
                    max_rework: 2,
                },
            )
            .await?;
        store.create_run("cross-repo", "other-task").await?;
        assert!(matches!(
            store
                .bind_release("cross-repo", "target", "digest", "admin")
                .await,
            Err(StoreError::InvalidTransition(_))
        ));
        store.create_run("different", "task").await?;
        assert!(store
            .bind_release("different", "target", "changed", "admin")
            .await
            .is_err());
        store
            .bind_release("different", "target", "digest", "admin")
            .await?;
        assert!(pending.due(1));
        let expiry = 4_000_000_000;
        store
            .finish_certificate(&pending, Ok((b"opaque-blob", expiry)))
            .await?;
        let issued = store.proxy_routes().await?.remove(0);
        assert!(!issued.due(expiry - 30 * 86400 - 1));
        assert!(issued.due(expiry - 30 * 86400));
        store.finish_certificate(&issued, Err("CA offline")).await?;
        let retry = store.proxy_routes().await?.remove(0);
        assert_eq!(retry.certificate, issued.certificate);
        assert_eq!(retry.expires, issued.expires);
        assert_eq!(retry.failures, 1);
        assert!(!retry.due(retry.retry_at - 1));
        store
            .change_proxy("admin", "app.test", &retry.generation, "disable")
            .await?;
        assert!(store
            .finish_certificate(&retry, Ok((b"late", expiry)))
            .await
            .is_err());
        assert!(!store.proxy_routes().await?[0].due(expiry));
        let events: Vec<String> = sqlx::query_scalar(
            "SELECT event FROM audit_log WHERE event LIKE '%\"kind\":\"proxy\"%'",
        )
        .fetch_all(&store.pool)
        .await?;
        assert_eq!(events.len(), 5);
        assert!(!events.join("").contains("opaque-blob"));
        assert!(store
            .protected_revisions("target", 1)
            .await?
            .iter()
            .any(|v| v == "next"));
        assert!(store.protected_revisions("other", 1).await?.is_empty());
        store.pool.close().await;
        let _ = std::fs::remove_file(path);
        Ok(())
    }
}
