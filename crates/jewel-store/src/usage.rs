// SPDX-License-Identifier: GPL-3.0-or-later
//! Account for reservations and settlements in one UTC reporting window.
use super::*;
use std::{collections::BTreeMap, future::poll_fn};

#[derive(Serialize, utoipa::ToSchema)]
pub struct UsageReport {
    /// UTC date of the read snapshot, including when querying a past month.
    pub as_of: String,
    /// Last 30 UTC dates or one requested calendar month, through today.
    pub days: Vec<UsageBucket>,
    pub repositories: Vec<UsageBucket>,
    pub models: Vec<UsageBucket>,
}

#[derive(Default, Serialize, utoipa::ToSchema)]
pub struct UsageBucket {
    pub label: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost: UsageCost,
}

/// Estimates in millionths of a US cent. Decimal strings preserve exact
/// values above the JavaScript safe integer range.
#[derive(Default, Serialize, utoipa::ToSchema)]
pub struct UsageCost {
    pub settled_requests: i64,
    pub reserved_requests: i64,
    pub unpriced_requests: i64,
    #[serde(serialize_with = "amount")]
    #[schema(value_type = String, pattern = "^(0|[1-9][0-9]*)$")]
    pub settled_microcents: i128,
    #[serde(serialize_with = "amount")]
    #[schema(value_type = String, pattern = "^(0|[1-9][0-9]*)$")]
    pub reserved_microcents: i128,
}

fn amount<S: serde::Serializer>(value: &i128, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

// Aggregate tokens in SQL before joining labels. Keep price and settlement
// groups distinct so no SQL REAL arithmetic or per-request rounding is needed.
#[derive(sqlx::FromRow)]
struct Segment {
    day: String,
    repo_id: Option<String>,
    repository: Option<String>,
    model_id: String,
    model: Option<String>,
    requests: i64,
    input_tokens: i64,
    output_tokens: i64,
    price_in: Option<i64>,
    price_out: Option<i64>,
    settled: Option<bool>,
}

fn corrupt() -> StoreError {
    StoreError::Database(sqlx::Error::Protocol("invalid gateway usage totals".into()))
}

impl UsageBucket {
    fn add(&mut self, s: &Segment) -> Result<(), StoreError> {
        if s.requests < 1 || s.input_tokens < 0 || s.output_tokens < 0 {
            return Err(corrupt());
        }
        self.requests = self.requests.checked_add(s.requests).ok_or_else(corrupt)?;
        self.input_tokens = self
            .input_tokens
            .checked_add(s.input_tokens)
            .ok_or_else(corrupt)?;
        self.output_tokens = self
            .output_tokens
            .checked_add(s.output_tokens)
            .ok_or_else(corrupt)?;
        match (s.price_in, s.price_out, s.settled) {
            (None, None, None) => self.cost.unpriced_requests += s.requests,
            (Some(input @ 0..=10_000_000), Some(output @ 0..=10_000_000), Some(settled))
                if input + output > 0 =>
            {
                let cost = i128::from(s.input_tokens) * i128::from(input)
                    + i128::from(s.output_tokens) * i128::from(output);
                if settled {
                    self.cost.settled_microcents += cost;
                    self.cost.settled_requests += s.requests;
                } else {
                    self.cost.reserved_microcents += cost;
                    self.cost.reserved_requests += s.requests;
                }
            }
            _ => return Err(corrupt()),
        }
        Ok(())
    }

    fn tokens(&self) -> i128 {
        i128::from(self.input_tokens) + i128::from(self.output_tokens)
    }
}

fn top(usage: BTreeMap<String, UsageBucket>) -> Vec<UsageBucket> {
    // Stable ties preserve the previous name, ID order, even for recycled names.
    let mut rows: Vec<_> = usage.into_values().collect();
    rows.sort_by(|a, b| {
        b.tokens()
            .cmp(&a.tokens())
            .then_with(|| a.label.cmp(&b.label))
    });
    rows.truncate(10);
    rows
}

impl Store {
    pub async fn admin_usage(&self, session: &str) -> Result<UsageReport, StoreError> {
        self.admin_usage_window(session, None).await
    }

    pub async fn admin_usage_window(
        &self,
        session: &str,
        month: Option<&str>,
    ) -> Result<UsageReport, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        // Pin the clock too: midnight must not move only one ranking.
        let now: String = sqlx::query_scalar("SELECT CURRENT_TIMESTAMP")
            .fetch_one(&mut *tx)
            .await?;
        if let Some(month) = month {
            let bytes = month.as_bytes();
            if bytes.len() != 7
                || bytes[4] != b'-'
                || !bytes[..4].iter().all(u8::is_ascii_digit)
                || !matches!(&bytes[5..], [b'0', b'1'..=b'9'] | [b'1', b'0'..=b'2'])
                || month < "1970-01"
                || month > &now[..7]
            {
                return Err(StoreError::InvalidValue("usage month".into()));
            }
        }
        let (from, through): (String, String) = sqlx::query_as(
            "SELECT coalesce(?2||'-01', date(?1,'-29 days')),
             min(?1,coalesce(datetime(?2||'-01','+1 month','-1 second'),?1))",
        )
        .bind(&now)
        .bind(month)
        .fetch_one(&mut *tx)
        .await?;
        let dates: Vec<String> = sqlx::query_scalar(
            "WITH RECURSIVE dates(day) AS (
               SELECT ?1 UNION ALL SELECT date(day,'+1 day') FROM dates WHERE day<date(?2)
             ) SELECT day FROM dates",
        )
        .bind(&from)
        .bind(&through)
        .fetch_all(&mut *tx)
        .await?;
        let mut days: BTreeMap<_, _> = dates
            .into_iter()
            .map(|label| {
                (
                    label.clone(),
                    UsageBucket {
                        label,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let mut repositories = BTreeMap::new();
        let mut models = BTreeMap::new();
        let mut rows = sqlx::query_as::<_, Segment>(
            "WITH segments AS (
               SELECT substr(g.created_at,1,10) day, g.run_id, g.model_id,
                 p.input_cents_per_million price_in, p.output_cents_per_million price_out, p.settled,
                 count(*) requests, sum(g.input_tokens) input_tokens, sum(g.output_tokens) output_tokens
               FROM gateway_usage g LEFT JOIN gateway_usage_prices p ON p.usage_id=g.id
               WHERE g.created_at BETWEEN ?1 AND ?2
               GROUP BY day,g.run_id,g.model_id,price_in,price_out,p.settled
             ) SELECT s.*,r.id repo_id,r.owner||'/'||r.name repository,m.name model
               FROM segments s LEFT JOIN runs a ON a.id=s.run_id LEFT JOIN tasks t ON t.id=a.task_id
               LEFT JOIN repositories r ON r.id=t.repository_id LEFT JOIN model_profiles m ON m.id=s.model_id",
        ).bind(&from).bind(&through).fetch(&mut *tx);
        while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            let s = row?;
            days.get_mut(&s.day).ok_or_else(corrupt)?.add(&s)?;
            if let (Some(id), Some(name)) = (&s.repo_id, &s.repository) {
                repositories
                    .entry(id.clone())
                    .or_insert_with(|| UsageBucket {
                        label: name.clone(),
                        ..Default::default()
                    })
                    .add(&s)?;
            }
            if let Some(name) = &s.model {
                models
                    .entry(s.model_id.clone())
                    .or_insert_with(|| UsageBucket {
                        label: name.clone(),
                        ..Default::default()
                    })
                    .add(&s)?;
            }
        }
        drop(rows);
        tx.commit().await?;
        let report = UsageReport {
            as_of: now[..10].to_owned(),
            days: days.into_values().collect(),
            repositories: top(repositories),
            models: top(models),
        };
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        tx.commit().await?;
        Ok(report)
    }
}
