// SPDX-License-Identifier: GPL-3.0-or-later
//! Organization-wide Git roles. The revision also covers removal and re-addition.
use super::*;
use sqlx::{Sqlite, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS organization_roster_versions(
        organization_id TEXT PRIMARY KEY REFERENCES organizations(id) ON DELETE CASCADE,
        revision TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS roster_insert AFTER INSERT ON organization_memberships BEGIN
            INSERT INTO organization_roster_versions VALUES(NEW.organization_id,hex(randomblob(16)))
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;
        CREATE TRIGGER IF NOT EXISTS roster_delete AFTER DELETE ON organization_memberships BEGIN
            INSERT INTO organization_roster_versions VALUES(OLD.organization_id,hex(randomblob(16)))
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;
        CREATE TRIGGER IF NOT EXISTS roster_update AFTER UPDATE ON organization_memberships BEGIN
            INSERT INTO organization_roster_versions VALUES(OLD.organization_id,hex(randomblob(16))), (NEW.organization_id,hex(randomblob(16)))
            ON CONFLICT(organization_id) DO UPDATE SET revision=excluded.revision;
        END;")
        .execute(pool).await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[schema(as = OrganizationCandidate)]
struct Candidate {
    user_id: String,
    username: String,
    role: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Roster {
    revision: String,
    items: Vec<Candidate>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleChange {
    pub user_id: String,
    pub expected_revision: String,
    #[schema(pattern = "^(team_only|guest|reporter|developer|maintainer|owner|none)$")]
    pub role: String,
}

async fn roster(tx: &mut Transaction<'_, Sqlite>, org: &str) -> Result<Roster, StoreError> {
    let revision = sqlx::query_scalar(
        "SELECT coalesce(v.revision,'0') FROM organizations o
        LEFT JOIN organization_roster_versions v ON v.organization_id=o.id WHERE o.id=?",
    )
    .bind(org)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    let items = sqlx::query_as(
        "SELECT u.id AS user_id,u.username,m.role FROM users u
        JOIN auth_accounts a ON a.user_id=u.id
        LEFT JOIN organization_memberships m ON m.organization_id=? AND m.user_id=u.id
        WHERE u.kind='human' AND NOT u.is_superadmin ORDER BY m.role IS NULL,u.username",
    )
    .bind(org)
    .fetch_all(&mut **tx)
    .await?;
    Ok(Roster { revision, items })
}

impl Store {
    pub async fn organization_members(
        &self,
        session: &str,
        org: &str,
    ) -> Result<Roster, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        roster(&mut tx, org).await
    }

    pub async fn change_organization_role(
        &self,
        session: &str,
        org: &str,
        change: &RoleChange,
    ) -> Result<Roster, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        let role = match change.role.as_str() {
            "none" => None,
            value @ ("team_only" | "guest" | "reporter" | "developer" | "maintainer" | "owner") => {
                Some(value)
            }
            _ => return Err(StoreError::InvalidValue("organization role".into())),
        };
        let current = roster(&mut tx, org).await?;
        let member = current
            .items
            .iter()
            .find(|m| m.user_id == change.user_id)
            .ok_or(StoreError::NotFound)?;
        if current.revision != change.expected_revision || member.role.as_deref() == role {
            return Err(StoreError::Conflict);
        }
        if let Some(value) = role {
            sqlx::query(
                "INSERT INTO organization_memberships(organization_id,user_id,role) VALUES(?,?,?)
                ON CONFLICT(organization_id,user_id) DO UPDATE SET role=excluded.role",
            )
            .bind(org)
            .bind(&member.user_id)
            .bind(value)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "DELETE FROM organization_memberships WHERE organization_id=? AND user_id=?",
            )
            .bind(org)
            .bind(&member.user_id)
            .execute(&mut *tx)
            .await?;
        }
        let result = roster(&mut tx, org).await?;
        if result.revision == current.revision {
            return Err(StoreError::Conflict);
        }
        schedules::audit(&mut tx, serde_json::json!({"event":"organization.role", "actor":actor,
            "organization_id":org,"user_id":member.user_id,"previous":member.role,"role":role,"revision":result.revision})).await?;
        tx.commit().await?;
        Ok(result)
    }
}
