// SPDX-License-Identifier: GPL-3.0-or-later
//! Admission limits, not invoices. A Run shares one balance per model across
//! roles, retries, and replacement credentials, including revoked credentials.
use super::*;
use sqlx::{Sqlite, Transaction};

pub(super) async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::raw_sql(
        "CREATE INDEX IF NOT EXISTS gateway_tokens_by_run_model ON gateway_tokens(run_id,model_id);
         CREATE TABLE IF NOT EXISTS gateway_budgets(
            model_id TEXT PRIMARY KEY REFERENCES model_profiles(id), revision TEXT NOT NULL,
            input_cents_per_million INTEGER NOT NULL CHECK(input_cents_per_million BETWEEN 0 AND 10000000),
            output_cents_per_million INTEGER NOT NULL CHECK(output_cents_per_million BETWEEN 0 AND 10000000),
            run_max_cents INTEGER NOT NULL CHECK(run_max_cents BETWEEN 0 AND 10000000),
            CHECK(input_cents_per_million+output_cents_per_million>0 OR run_max_cents=0));
         CREATE TABLE IF NOT EXISTS gateway_token_limits(
            token_id TEXT PRIMARY KEY REFERENCES gateway_tokens(id) ON DELETE CASCADE,
            input_cents_per_million INTEGER NOT NULL, output_cents_per_million INTEGER NOT NULL,
            max_cents INTEGER NOT NULL CHECK(max_cents BETWEEN 0 AND 10000000));
         CREATE TABLE IF NOT EXISTS gateway_usage_prices(
            usage_id TEXT PRIMARY KEY REFERENCES gateway_usage(id) ON DELETE CASCADE,
            input_cents_per_million INTEGER NOT NULL CHECK(input_cents_per_million BETWEEN 0 AND 10000000),
            output_cents_per_million INTEGER NOT NULL CHECK(output_cents_per_million BETWEEN 0 AND 10000000),
            settled INTEGER NOT NULL DEFAULT 0 CHECK(settled IN (0,1)),
            CHECK(input_cents_per_million+output_cents_per_million>0));",
    ).execute(pool).await?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GatewayRates {
    #[schema(minimum = 0, maximum = 10000000)]
    pub input_cents_per_million: i64,
    #[schema(minimum = 0, maximum = 10000000)]
    pub output_cents_per_million: i64,
    /// US cents for one Run using this model. Zero blocks all new calls.
    #[schema(minimum = 0, maximum = 10000000)]
    pub run_max_cents: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct GatewayBudget {
    pub revision: String,
    pub rates: Option<GatewayRates>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GatewayBudgetChange {
    pub expected_revision: String,
    // Missing configuration must never silently turn off a spending limit.
    pub enabled: bool,
    pub rates: Option<GatewayRates>,
}

impl GatewayRates {
    fn validate(&self) -> Result<(), StoreError> {
        let prices = [self.input_cents_per_million, self.output_cents_per_million];
        if !(0..=10_000_000).contains(&self.run_max_cents)
            || !prices.iter().all(|n| (0..=10_000_000).contains(n))
            || prices == [0, 0]
        {
            return Err(StoreError::InvalidValue("gateway rates".into()));
        }
        Ok(())
    }

    // Compare in millionths of a cent, without rounding individual requests.
    fn check(&self, used: (i64, i64), request: (i64, i64)) -> Result<(), StoreError> {
        let cost =
            |n: i64, delta: i64, rate: i64| (i128::from(n) + i128::from(delta)) * i128::from(rate);
        if self.run_max_cents == 0
            || used.0 < 0
            || used.1 < 0
            || cost(used.0, request.0, self.input_cents_per_million)
                + cost(used.1, request.1, self.output_cents_per_million)
                > i128::from(self.run_max_cents) * 1_000_000
        {
            return Err(StoreError::GatewayBudgetExceeded);
        }
        Ok(())
    }
}

async fn budget(
    tx: &mut Transaction<'_, Sqlite>,
    model: &str,
) -> Result<GatewayBudget, StoreError> {
    let (revision, input, output, cap): (String, i64, i64, i64) = sqlx::query_as(
        "SELECT coalesce(b.revision,'0'),coalesce(b.input_cents_per_million,0),
            coalesce(b.output_cents_per_million,0),coalesce(b.run_max_cents,0)
         FROM model_profiles m LEFT JOIN gateway_budgets b ON m.id=b.model_id WHERE m.id=?",
    )
    .bind(model)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    Ok(GatewayBudget {
        revision,
        rates: (input != 0 || output != 0).then_some(GatewayRates {
            input_cents_per_million: input,
            output_cents_per_million: output,
            run_max_cents: cap,
        }),
    })
}

impl Store {
    pub async fn gateway_budget(
        &self,
        session: &str,
        model: &str,
    ) -> Result<GatewayBudget, StoreError> {
        let mut tx = self.pool.begin().await?;
        admin_session(&mut tx, session).await?;
        budget(&mut tx, model).await
    }

    pub async fn set_gateway_budget(
        &self,
        session: &str,
        model: &str,
        change: GatewayBudgetChange,
    ) -> Result<GatewayBudget, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let actor = admin_session(&mut tx, session).await?;
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM personal_model_revocations WHERE model_id=?)",
        )
        .bind(model)
        .fetch_one(&mut *tx)
        .await?
        {
            return Err(StoreError::Forbidden);
        }
        if change.enabled != change.rates.is_some() {
            return Err(StoreError::InvalidValue("gateway budget".into()));
        }
        if let Some(rates) = &change.rates {
            rates.validate()?;
        }
        let old = budget(&mut tx, model).await?;
        if change.expected_revision != old.revision || old.rates == change.rates {
            return Err(StoreError::Conflict);
        }
        // Retain a revision even after disabling, to prevent stale initial writes.
        let rates = change.rates.as_ref();
        sqlx::query("INSERT INTO gateway_budgets(model_id,revision,input_cents_per_million,output_cents_per_million,run_max_cents)
            VALUES(?,hex(randomblob(16)),?,?,?) ON CONFLICT(model_id) DO UPDATE SET revision=excluded.revision,
            input_cents_per_million=excluded.input_cents_per_million,output_cents_per_million=excluded.output_cents_per_million,
            run_max_cents=excluded.run_max_cents")
            .bind(model).bind(rates.map_or(0, |r| r.input_cents_per_million))
            .bind(rates.map_or(0, |r| r.output_cents_per_million)).bind(rates.map_or(0, |r| r.run_max_cents))
            .execute(&mut *tx).await?;
        let next = budget(&mut tx, model).await?;
        schedules::audit(
            &mut tx,
            serde_json::json!({"event":"gateway.budget","actor":actor,"model_id":model,
            "previous":old,"current":next}),
        )
        .await?;
        tx.commit().await?;
        Ok(next)
    }
}

pub(super) async fn pin(
    tx: &mut Transaction<'_, Sqlite>,
    model: &str,
    token: &str,
    cap: i64,
) -> Result<(), StoreError> {
    let rates = budget(tx, model)
        .await?
        .rates
        .filter(|r| (0..=r.run_max_cents).contains(&cap))
        .ok_or_else(|| StoreError::InvalidValue("gateway token amount".into()))?;
    sqlx::query("INSERT INTO gateway_token_limits(token_id,input_cents_per_million,output_cents_per_million,max_cents) VALUES(?,?,?,?)")
        .bind(token).bind(rates.input_cents_per_million).bind(rates.output_cents_per_million).bind(cap)
        .execute(&mut **tx).await?;
    Ok(())
}

pub(super) struct Admission {
    pub input_tokens: i64,
    pub prices: Option<GatewayRates>,
}

pub(super) async fn admit(
    tx: &mut Transaction<'_, Sqlite>,
    token: &GatewayTokenRecord,
    input_bytes: i64,
    output_tokens: i64,
) -> Result<Admission, StoreError> {
    let pin = sqlx::query_as::<_, (i64, i64, i64)>(
        "SELECT input_cents_per_million,output_cents_per_million,max_cents FROM gateway_token_limits WHERE token_id=?",
    ).bind(&token.id).fetch_optional(&mut **tx).await?;
    let shared = budget(tx, &token.model_id).await?.rates;
    // Priced calls reserve one input token per serialized byte instead of
    // assuming four bytes per token. Provider usage replaces this estimate.
    let input_tokens = if pin.is_some() || shared.is_some() {
        input_bytes
    } else {
        input_bytes / 4 + i64::from(input_bytes % 4 != 0)
    };
    let request = (input_tokens, output_tokens);
    let pinned = pin.map(|(input, output, cap)| GatewayRates {
        input_cents_per_million: input,
        output_cents_per_million: output,
        run_max_cents: cap,
    });
    if let Some(rates) = &pinned {
        rates.check((token.used_input, token.used_output), request)?;
    }
    if let Some(rates) = &shared {
        let used = sqlx::query_as("SELECT sum(used_input),sum(used_output) FROM gateway_tokens WHERE run_id=? AND model_id=?")
            .bind(&token.run_id).bind(&token.model_id).fetch_one(&mut **tx).await?;
        rates.check(used, request)?;
    }
    // The shared price at admission takes precedence. A credential ceiling
    // continues to constrain spending but must not count a call twice.
    Ok(Admission {
        input_tokens,
        prices: shared.or(pinned),
    })
}
