// SPDX-License-Identifier: GPL-3.0-or-later
//! Dashboard lists share one SQLite snapshot with the live session and grants.
use super::{
    job_control::Operator, AuthUserRecord, OrganizationRecord, PullRequestRecord, ReplayReader,
    RunRecord, Store, StoreError, TaskRecord, UserRecord,
};
use sqlx::{Sqlite, Transaction};

pub struct DashboardRead {
    pub(super) tx: Transaction<'static, Sqlite>,
    pub(super) operator: Operator,
    pub(super) user: Option<String>,
}

impl Store {
    pub async fn dashboard(&self, session: Option<&str>) -> Result<DashboardRead, StoreError> {
        let reader = ReplayReader::capture(session)?;
        let mut tx = self.pool.begin().await?;
        let operator = reader.operator(&mut tx).await?;
        Ok(DashboardRead {
            tx,
            operator,
            user: session.map(|_| reader.actor().to_owned()),
        })
    }
}

impl DashboardRead {
    pub fn admin(&self) -> bool {
        matches!(self.operator, Operator::Admin)
    }

    pub async fn identity(&mut self) -> Result<Option<AuthUserRecord>, StoreError> {
        let Some(id) = &self.user else {
            return Ok(None);
        };
        let user =
            sqlx::query_as("SELECT id,username,display_name,kind,created_at FROM users WHERE id=?")
                .bind(id)
                .fetch_one(&mut *self.tx)
                .await?;
        Ok(Some(AuthUserRecord {
            user,
            is_superadmin: self.admin(),
            must_change_password: false,
        }))
    }

    // Instance automation retains the directory, but never a human inbox or SSH access.
    pub async fn users(&mut self) -> Result<Vec<UserRecord>, StoreError> {
        if self.operator.member().is_some() {
            return Err(StoreError::Forbidden);
        }
        Ok(sqlx::query_as(
            "SELECT id, username, display_name, kind, created_at FROM users ORDER BY username",
        )
        .fetch_all(&mut *self.tx)
        .await?)
    }

    pub async fn organizations(&mut self) -> Result<Vec<OrganizationRecord>, StoreError> {
        if self.operator.member().is_some() {
            return Err(StoreError::Forbidden);
        }
        Ok(
            sqlx::query_as("SELECT id, name, slug, created_at FROM organizations ORDER BY name")
                .fetch_all(&mut *self.tx)
                .await?,
        )
    }

    pub async fn tasks(&mut self) -> Result<Vec<TaskRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT t.*, r.owner AS repository_owner, r.name AS repository_name
            FROM tasks t JOIN repositories r ON r.id=t.repository_id WHERE ?1 IS NULL OR r.id IN
            (SELECT id FROM repository_git_access WHERE user_id=?1 AND project_access) ORDER BY t.created_at DESC")
            .bind(self.operator.member()).fetch_all(&mut *self.tx).await?)
    }

    pub async fn task(&mut self, id: &str) -> Result<TaskRecord, StoreError> {
        let task = Store::task_in(&mut self.tx, id).await?;
        if let Some(user) = self.operator.member() {
            sqlx::query(
                "SELECT 1 FROM repository_git_access WHERE user_id=? AND id=? AND project_access",
            )
            .bind(user)
            .bind(&task.repository_id)
            .fetch_optional(&mut *self.tx)
            .await?
            .ok_or(StoreError::Forbidden)?;
        }
        Ok(task)
    }

    pub async fn runs(&mut self) -> Result<Vec<RunRecord>, StoreError> {
        let query = match self.operator.member() {
            Some(user) => sqlx::query_as("SELECT r.* FROM runs r JOIN personal_runs p ON p.run_id=r.id WHERE p.user_id=? ORDER BY r.created_at DESC").bind(user),
            None => sqlx::query_as("SELECT * FROM runs ORDER BY created_at DESC"),
        };
        Ok(query.fetch_all(&mut *self.tx).await?)
    }

    pub async fn pulls(&mut self) -> Result<Vec<PullRequestRecord>, StoreError> {
        Ok(sqlx::query_as("SELECT * FROM forge_pulls WHERE ?1 IS NULL OR repository_id IN
            (SELECT id FROM repository_git_access WHERE user_id=?1 AND project_access) ORDER BY created_at DESC")
            .bind(self.operator.member()).fetch_all(&mut *self.tx).await?)
    }
}
