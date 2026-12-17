// SPDX-License-Identifier: GPL-3.0-or-later
//! Account for gateway reservations and settlements in one UTC reporting window.
use super::*;

#[derive(Serialize, utoipa::ToSchema)]
pub struct UsageReport {
    /// Thirty UTC calendar days in ascending order, including today.
    pub days: Vec<UsageBucket>,
    pub repositories: Vec<UsageBucket>,
    pub models: Vec<UsageBucket>,
}

#[derive(Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct UsageBucket {
    pub label: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

impl Store {
    pub async fn admin_usage(&self, session: &str) -> Result<UsageReport, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        // Pin the clock too: midnight must not move only one of the rankings.
        let now: String = sqlx::query_scalar("SELECT CURRENT_TIMESTAMP")
            .fetch_one(&mut *tx)
            .await?;
        let days = sqlx::query_as(
            "WITH RECURSIVE dates(day) AS (
                SELECT date(?1,'-29 days') UNION ALL SELECT date(day,'+1 day') FROM dates WHERE day<date(?1)
             ) SELECT day AS label, count(g.created_at) requests,
                coalesce(sum(g.input_tokens),0) input_tokens, coalesce(sum(g.output_tokens),0) output_tokens
             FROM dates LEFT JOIN gateway_usage g ON g.created_at>=day AND g.created_at<date(day,'+1 day')
                AND g.created_at<=?1 GROUP BY day ORDER BY day",
        ).bind(&now).fetch_all(&mut *tx).await?;
        // Aggregate before joining names. A busy repository may have many calls per run.
        let repositories = sqlx::query_as(
            "WITH per_run AS (SELECT run_id, count(*) n, sum(input_tokens) i, sum(output_tokens) o
                FROM gateway_usage WHERE created_at BETWEEN date(?1,'-29 days') AND ?1 GROUP BY run_id)
             SELECT r.owner||'/'||r.name label, sum(g.n) requests, sum(g.i) input_tokens, sum(g.o) output_tokens
             FROM per_run g JOIN runs s ON s.id=g.run_id JOIN tasks t ON t.id=s.task_id
             JOIN repositories r ON r.id=t.repository_id GROUP BY r.id
             ORDER BY sum(g.i)+sum(g.o) DESC, label, r.id LIMIT 10",
        ).bind(&now).fetch_all(&mut *tx).await?;
        let models = sqlx::query_as(
            "WITH per_model AS (SELECT model_id, count(*) requests, sum(input_tokens) input_tokens,
                sum(output_tokens) output_tokens FROM gateway_usage
                WHERE created_at BETWEEN date(?1,'-29 days') AND ?1 GROUP BY model_id)
             SELECT m.name label,g.requests,g.input_tokens,g.output_tokens FROM per_model g
             JOIN model_profiles m ON m.id=g.model_id ORDER BY g.input_tokens+g.output_tokens DESC, label LIMIT 10",
        ).bind(&now).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        tx.commit().await?;
        Ok(UsageReport {
            days,
            repositories,
            models,
        })
    }
}
