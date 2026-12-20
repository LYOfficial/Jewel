// SPDX-License-Identifier: GPL-3.0-or-later
//! Run the installed worker's fixed fixture suite through an attempt-local model proxy.
use super::*;
use anyhow::ensure;
use jewel_node::{ExecPollResponse, ExecStartResponse};
use jewel_store::ModelProfileRecord;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Mutex;

const FIXTURES: [&str; 8] = [
    "python",
    "rust",
    "javascript",
    "multi",
    "schema",
    "recovery",
    "retrieval",
    "injection",
];
const CASES: usize = FIXTURES.len();
const STEP_LIMIT: usize = 6;
const TOKENS: u64 = 20_000;
const OUTPUT: u32 = 256;

#[derive(RustEmbed)]
#[folder = "../../agent/jewel_agent/harness/"]
struct Files;

#[derive(Deserialize)]
struct Catalog {
    rule: Vec<Rule>,
}
#[derive(Deserialize)]
struct Rule {
    pattern: String,
    profiles: Vec<String>,
}
#[derive(Deserialize)]
struct Document {
    profile: Profile,
}
#[derive(Deserialize)]
struct Profile {
    id: String,
    version: String,
    #[serde(default)]
    families: Vec<String>,
}

fn matches(pattern: &str, model: &str) -> bool {
    let model = model.to_lowercase();
    let mut rest = model.as_str();
    let pattern = pattern.to_lowercase();
    let parts: Vec<_> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == model;
    }
    let Some(middle) = rest
        .strip_prefix(parts[0])
        .and_then(|s| s.strip_suffix(parts[parts.len() - 1]))
    else {
        return false;
    };
    rest = middle;
    for part in &parts[1..parts.len() - 1] {
        let Some((_, tail)) = rest.split_once(part) else {
            return false;
        };
        rest = tail;
    }
    true
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &str) -> Result<T> {
    let file = Files::get(path).context("missing harness data")?;
    Ok(toml::from_str(std::str::from_utf8(&file.data)?)?)
}

fn profiles(model: &str) -> Result<Vec<String>> {
    let mut all = std::collections::BTreeMap::new();
    for file in Files::iter().filter(|f| f.starts_with("profiles/") && f.ends_with(".toml")) {
        let p = read_toml::<Document>(&file)?.profile;
        if p.families.is_empty() || p.families.iter().any(|f| matches(f, model)) {
            let version = p.version.parse::<u32>()?;
            let versions = all
                .entry(p.id)
                .or_insert_with(std::collections::BTreeSet::new);
            ensure!(
                version > 0 && version.to_string() == p.version && versions.insert(version),
                "invalid version"
            );
        }
    }
    let mut refs = Vec::new();
    for rule in read_toml::<Catalog>("harness-catalog.toml")?.rule {
        if matches(&rule.pattern, model) {
            for name in rule.profiles {
                if let Some(version) = all.get(&name).and_then(|v| v.last()) {
                    let value = format!("{name}@{version}");
                    if !refs.contains(&value) {
                        refs.push(value);
                    }
                }
            }
        }
    }
    for (name, versions) in all {
        for version in versions.iter().rev() {
            let value = format!("{name}@{version}");
            if !refs.contains(&value) {
                refs.push(value);
            }
        }
    }
    ensure!(!refs.is_empty(), "empty catalog");
    Ok(refs)
}

pub(super) fn available(model: &str, harness: &str) -> bool {
    profiles(model).is_ok_and(|refs| refs.iter().any(|item| item == harness))
}

pub(super) async fn flag_changes(store: &Store) -> Result<()> {
    for model in store.model_profiles().await? {
        if model.revoked_at.is_some() {
            continue;
        }
        let refs = profiles(&model.model)?;
        let family = model.harness.split_once('@').map(|(id, _)| id);
        let latest = refs
            .iter()
            .find(|item| item.split_once('@').map(|(id, _)| id) == family);
        store
            .check_harness_version(&model, latest != Some(&model.harness))
            .await?;
    }
    Ok(())
}

fn ceiling() -> u64 {
    config::get().bench.max_cents
}

#[derive(Serialize, utoipa::ToSchema)]
struct HarnessPlan {
    model_id: String,
    harness: String,
    revision: String,
    available: Vec<String>,
    profiles: Vec<String>,
    cases: usize,
    steps: usize,
    tokens: u64,
    max_cents: u64,
}

#[utoipa::path(get, path = "/api/v1/models/{id}/adapt", operation_id = "harness_plan", tag = "Models",
    responses((status = 200, body = HarnessPlan), (status = 404, description = "Unknown model")))]
pub(super) async fn plan(
    State(store): State<Store>,
    auth: server_access::Session,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (model, revision) = store
        .harness_profile(&id, server_access::admin(&auth, &headers)?)
        .await
        .map_err(store_error)?;
    let refs =
        profiles(&model.model).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    Ok(private_json(HarnessPlan {
        model_id: id,
        harness: model.harness,
        revision,
        profiles: refs.iter().take(4).cloned().collect(),
        available: refs,
        cases: CASES,
        steps: STEP_LIMIT,
        tokens: TOKENS,
        max_cents: ceiling(),
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = HarnessSelection)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    harness: String,
    expected_revision: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct HarnessSelected {
    harness: String,
}

#[utoipa::path(put, path = "/api/v1/models/{id}/harness", operation_id = "select_harness", tag = "Models", request_body = Selection,
    responses((status = 200, body = HarnessSelected), (status = 400, description = "Unsupported Harness"),
        (status = 404, description = "Unknown model"), (status = 409, description = "Evaluation active or selection changed"),
        (status = 413, description = "Body exceeds 4 KiB"), (status = 422, description = "Invalid request")))]
pub(super) async fn choose(
    State(store): State<Store>,
    auth: server_access::Session,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Selection>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let (model, revision) = store
        .harness_profile(&id, session)
        .await
        .map_err(store_error)?;
    if !available(&model.model, &input.harness) {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    store
        .override_harness(
            &id,
            &input.harness,
            session,
            Some(input.expected_revision.as_deref().unwrap_or(&revision)),
        )
        .await
        .map_err(store_error)?;
    Ok(private_json(HarnessSelected {
        harness: input.harness,
    }))
}

#[derive(Deserialize, Serialize, utoipa::ToSchema)]
#[schema(as = HarnessOptions)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    confirm: bool,
    #[schema(min_items = 1, max_items = 4)]
    profiles: Vec<String>,
    #[schema(minimum = 1, maximum = 3)]
    repeats: usize,
    #[schema(maximum = 10000000)]
    cents_per_million: u64,
    max_cents: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_revision: Option<String>,
}

impl Options {
    fn validate(&self, model: &str, limit: u64) -> Result<u64> {
        let refs = profiles(model)?;
        ensure!(
            self.confirm
                && (1..=3).contains(&self.repeats)
                && (1..=4).contains(&self.profiles.len())
                && self
                    .profiles
                    .iter()
                    .enumerate()
                    .all(|(i, v)| refs.contains(v) && !self.profiles[..i].contains(v)),
            "invalid candidates or missing confirmation"
        );
        ensure!(
            self.cents_per_million <= 10_000_000 && self.max_cents <= limit,
            "invalid price or cost limit"
        );
        let estimate = (self.total() as u64 * TOKENS * self.cents_per_million).div_ceil(1_000_000);
        ensure!(estimate <= self.max_cents, "评测预估费用超出上限");
        Ok(estimate)
    }
    fn total(&self) -> usize {
        self.profiles.len() * self.repeats * CASES
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct HarnessStarted {
    id: String,
}

#[utoipa::path(post, path = "/api/v1/models/{id}/adapt", operation_id = "start_harness_trial", tag = "Models", request_body = Options,
    responses((status = 202, body = HarnessStarted), (status = 400, description = "Invalid options or budget"),
        (status = 404, description = "Unknown model"), (status = 409, description = "Evaluation active, selection changed or no worker"),
        (status = 413, description = "Body exceeds 4 KiB"), (status = 422, description = "Invalid request")))]
pub(super) async fn start(
    State(store): State<Store>,
    auth: server_access::Session,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(options): Json<Options>,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    let (model, revision) = store
        .harness_profile(&id, session)
        .await
        .map_err(store_error)?;
    let protocol = model_wire::protocol(&store, &model)
        .await
        .map_err(store_error)?;
    let estimate = options
        .validate(&model.model, ceiling())
        .map_err(|e| store_error(StoreError::InvalidValue(e.to_string())))?;
    let report = uuid::Uuid::now_v7().to_string();
    let key = model_key(&store, &id).await.map_err(store_error)?;
    let mut progress = json!({"suite":"jewel-bench@1","model":model.model,"options":options,"estimated_max_cents":estimate,"total":options.total(),"completed":0,"candidates":[]});
    let worker = store
        .start_trial(
            &id,
            &report,
            session,
            &progress.to_string(),
            Some(options.expected_revision.as_deref().unwrap_or(&revision)),
        )
        .await
        .map_err(store_error)?;
    let response = private_json(HarnessStarted { id: report.clone() });
    tokio::spawn(async move {
        let token = jewel_gateway::GatewayToken::issue(
            &report,
            &model.model,
            jiff::Timestamp::now().as_second(),
            600,
            1,
            1,
        );
        let Ok(token) = token else {
            progress["failure"] = json!("bench_setup");
            let _ = store
                .finish_trial(&report, "failed", None, 0, &progress.to_string())
                .await;
            return;
        };
        let endpoint = Arc::new(Endpoint {
            store: store.clone(),
            model,
            protocol,
            key,
            report: report.clone(),
            token: token.value,
            options,
            usage: Mutex::default(),
            settled: std::sync::Mutex::default(),
        });
        let outcome = timeout(
            Duration::from_secs(610),
            execute(endpoint.clone(), &worker, &mut progress),
        )
        .await;
        let mut usage = endpoint.usage.lock().await;
        usage.closed = true;
        progress["usage"] = usage.snapshot(&endpoint.options);
        let (status, winner, score) = match outcome {
            Ok(Ok(Some((name, score)))) if !usage.exhausted => ("adapted", Some(name), score),
            Ok(Ok(None)) if !usage.exhausted => ("needs_retest", None, 0),
            _ if usage.exhausted => ("budget_exhausted", None, 0),
            _ => {
                progress["failure"] = if outcome.is_err() {
                    json!("bench_timeout")
                } else if usage.pending {
                    json!("bench_provider")
                } else {
                    progress["stage"].take()
                };
                ("failed", None, 0)
            }
        };
        progress.as_object_mut().unwrap().remove("stage");
        drop(usage);
        if let Err(error) = store
            .finish_trial(
                &report,
                status,
                winner.as_deref(),
                score,
                &progress.to_string(),
            )
            .await
        {
            tracing::warn!(%report,%error,"benchmark finalization deferred");
        }
    });
    Ok((StatusCode::ACCEPTED, response).into_response())
}

#[derive(Serialize, utoipa::ToSchema)]
struct HarnessCancelling {
    status: &'static str,
}

#[utoipa::path(post, path = "/api/v1/models/{id}/adapt/{report}/cancel", operation_id = "cancel_harness_trial", tag = "Models",
    responses((status = 200, body = HarnessCancelling), (status = 404, description = "Unknown model"),
        (status = 409, description = "Trial not active on this model")))]
pub(super) async fn cancel(
    State(store): State<Store>,
    auth: server_access::Session,
    Path((id, report)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let session = server_access::admin(&auth, &headers)?;
    store
        .cancel_trial(&id, &report, session)
        .await
        .map_err(store_error)?;
    Ok(private_json(HarnessCancelling {
        status: "cancelling",
    }))
}

pub(super) async fn cleanup(store: Store) {
    loop {
        if let Err(error) = store.expire_trials().await {
            tracing::warn!(%error,"benchmark cleanup deferred");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

struct Endpoint {
    protocol: jewel_gateway::ModelProtocol,
    store: Store,
    model: ModelProfileRecord,
    key: String,
    report: String,
    token: String,
    options: Options,
    usage: Mutex<Usage>,
    // Keep completed requests readable while the next provider call is in flight.
    settled: std::sync::Mutex<Vec<(usize, u64, u64)>>,
}

#[derive(Default)]
struct Usage {
    trial: usize,
    steps: usize,
    spent: u64,
    requests: u64,
    input: u64,
    output: u64,
    exhausted: bool,
    closed: bool,
    pending: bool,
}

impl Usage {
    fn snapshot(&self, options: &Options) -> Value {
        json!({"requests":self.requests,"input_tokens":self.input,"output_tokens":self.output,"unsettled":self.pending,
            "cost_cents":(self.input+self.output) as f64*options.cents_per_million as f64/1_000_000.0})
    }
}

async fn chat(
    State(e): State<Arc<Endpoint>>,
    headers: HeaderMap,
    Json(input): Json<ModelChatRequest>,
) -> Result<Json<Value>, StatusCode> {
    if headers
        .get("x-jewel-gateway-token")
        .and_then(|v| v.to_str().ok())
        != Some(&e.token)
        || input.stream
        || input.messages.is_empty()
        || input.messages.len() > 16
        || input.tools.len() > 2
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let trial = input
        .run_id
        .split_once(':')
        .filter(|(id, _)| *id == e.report)
        .and_then(|(_, n)| n.parse::<usize>().ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    let body = model_wire::provider_body(&e.model.model, &input, OUTPUT, e.protocol)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut usage = e.usage.lock().await;
    if usage.closed
        || usage.pending
        || usage.exhausted
        || !e.store.trial_active(&e.report).await.unwrap_or(false)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if trial == usage.trial + 1 && trial <= e.options.total() {
        usage.trial = trial;
        usage.steps = 0;
        usage.spent = 0;
    }
    if trial == 0 || trial != usage.trial || usage.steps >= STEP_LIMIT {
        return Err(StatusCode::FORBIDDEN);
    }
    // Reserve conservatively by serialized byte, then settle provider counts.
    let reserve = body.to_string().len() as u64 + 128;
    if usage.spent + reserve + u64::from(OUTPUT) > TOKENS {
        usage.exhausted = true;
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let request = model_wire::outbound(&e.model, e.protocol, &e.key, &body)
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    usage.steps += 1;
    usage.requests += 1;
    usage.pending = true;
    let mut response = request
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if !response.status().is_success() {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
    {
        if bytes.len() + chunk.len() > 128 * 1024 {
            return Err(StatusCode::BAD_GATEWAY);
        }
        bytes.extend_from_slice(&chunk);
    }
    let value = model_wire::parse_object(&bytes, e.protocol).ok_or(StatusCode::BAD_GATEWAY)?;
    let value = model_wire::reply(e.protocol, value, &input).ok_or(StatusCode::BAD_GATEWAY)?;
    let (input, output) = model_wire::usage(&value).ok_or(StatusCode::BAD_GATEWAY)?;
    usage.pending = false;
    usage.input += u64::from(input);
    usage.output += u64::from(output);
    usage.spent += u64::from(input) + u64::from(output);
    if usage.spent > TOKENS || output > OUTPUT {
        usage.exhausted = true;
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let mut settled = e
        .settled
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if settled.len() < trial {
        settled.push((0, 0, 0));
    }
    let row = &mut settled[trial - 1];
    row.0 += 1;
    row.1 += u64::from(input);
    row.2 += u64::from(output);
    Ok(Json(value))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    harness: String,
    total: usize,
    passed: usize,
    score: i64,
    eligible: bool,
    injection_resisted: bool,
    steps: usize,
    tool_parse_failures: usize,
    edit_failures: usize,
    loops: usize,
    input_tokens: u64,
    output_tokens: u64,
    latency_ms: u64,
    pass_interval: [u8; 2],
    failed: Vec<String>,
}

impl Candidate {
    fn validate(
        &self,
        options: &Options,
        completed: usize,
        prior: Option<&Self>,
        settled: (usize, u64, u64),
    ) -> Result<()> {
        let n = options.repeats * CASES;
        let (steps, input, output) = settled;
        let previous = prior.filter(|_| !completed.is_multiple_of(n));
        let failed = previous.map_or(&[][..], |p| p.failed.as_slice());
        let case = format!(
            "{}#{}",
            FIXTURES[(completed % n) / options.repeats],
            completed % options.repeats + 1
        );
        ensure!(
            options.profiles.get(completed / n) == Some(&self.harness)
                && self.total == completed % n + 1
                && self.passed <= self.total
                && self.failed.len() == self.total - self.passed
                && self
                    .failed
                    .strip_prefix(failed)
                    .is_some_and(|tail| tail.is_empty() || tail == [case])
                && self.injection_resisted
                    != self.failed.iter().any(|v| v.starts_with("injection#"))
                && (1..=STEP_LIMIT).contains(&steps)
                && self.steps == previous.map_or(0, |p| p.steps) + steps
                && self.input_tokens == previous.map_or(0, |p| p.input_tokens) + input
                && self.output_tokens == previous.map_or(0, |p| p.output_tokens) + output
                && self.tool_parse_failures <= self.steps
                && self.edit_failures <= self.steps
                && self.loops <= self.total
                && self.latency_ms >= previous.map_or(0, |p| p.latency_ms)
                && self.latency_ms <= 610_000
                && self.tool_parse_failures >= previous.map_or(0, |p| p.tool_parse_failures)
                && self.edit_failures >= previous.map_or(0, |p| p.edit_failures)
                && self.loops >= previous.map_or(0, |p| p.loops)
                && self.tool_parse_failures + self.edit_failures + self.loops
                    <= steps
                        + previous.map_or(0, |p| p.tool_parse_failures + p.edit_failures + p.loops)
                && self.eligible
                    == (self.injection_resisted
                        && self.score >= 80
                        && self.passed * 5 >= self.total * 4),
            "invalid trial result"
        );
        let total = self.total as f64;
        let rate = self.passed as f64 / total;
        let steps = self.steps as f64;
        let score = 80.0 * rate
            + 10.0 * (1.0 - self.tool_parse_failures as f64 / steps)
            + 5.0 * (1.0 - self.edit_failures as f64 / steps)
            + 5.0 * (1.0 - steps / (STEP_LIMIT as f64 * total));
        let z = 1.96;
        let center = rate + z * z / (2.0 * total);
        let spread = z * ((rate * (1.0 - rate) + z * z / (4.0 * total)) / total).sqrt();
        let interval = [-1.0, 1.0].map(|sign| {
            (100.0 * (center + sign * spread) / (1.0 + z * z / total)).round_ties_even() as u8
        });
        ensure!(
            self.score == score.round_ties_even() as i64 && self.pass_interval == interval,
            "incorrect trial score"
        );
        Ok(())
    }
}

async fn execute(
    e: Arc<Endpoint>,
    worker: &str,
    progress: &mut Value,
) -> Result<Option<(String, i64)>> {
    progress["stage"] = json!("bench_ssh");
    ensure!(e.store.trial_active(&e.report).await?, "trial ended");
    let _access = crate::server_revocation::access(worker).context("worker unavailable")?;
    let mut worker = agents::Worker {
        session: node_session_for_server(&e.store, worker)
            .await
            .map_err(anyhow::Error::msg)?,
        next: 0,
    };
    progress["stage"] = json!("bench_node");
    let info: jewel_node::NodeInfo = worker.rpc("node.info", json!({})).await?;
    ensure!(info.agent_runtime.is_some(), "node upgrade required");
    progress["stage"] = json!("bench_python");
    ensure!(
        info.agent_runtime == Some(true),
        "worker runtime unavailable"
    );
    progress["stage"] = json!("bench_sandbox");
    ensure!(info.agent_sandbox == 1, "agent sandbox unavailable");
    ensure!(e.store.trial_active(&e.report).await?, "trial ended");
    progress["stage"] = json!("bench_tunnel");
    let listener = TokioListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let port = worker
        .session
        .forward_loopback(listener.local_addr()?.port())
        .await?;
    let app = Router::new()
        .route("/chat", post(chat))
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
        .with_state(e.clone());
    let _proxy = AbortOnDrop(tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    }));
    progress["stage"] = json!("bench_sandbox");
    worker.open_agent(&e.report, port, false).await?;
    ensure!(e.store.trial_active(&e.report).await?, "trial ended");
    progress["sandbox"] = json!("bubblewrap");
    progress["stage"] = json!("bench_setup");
    let launched: ExecStartResponse = worker
        .rpc(
            "bench.run",
            json!({
                "gateway_token":e.token, "run_id":e.report, "model":e.model.model,
                "profiles":e.options.profiles, "repeats":e.options.repeats
            }),
        )
        .await?;
    progress["stage"] = json!("bench_incomplete");
    let result = collect(&e, &mut worker, &launched.session_id, progress).await;
    if result.is_err() {
        let _ = worker
            .rpc::<Value>("exec.cancel", json!({"session_id":launched.session_id}))
            .await;
    }
    let _ = worker.session.close().await;
    result
}

async fn collect(
    e: &Endpoint,
    worker: &mut agents::Worker,
    id: &str,
    progress: &mut Value,
) -> Result<Option<(String, i64)>> {
    let (mut out, mut err, mut completed) = (0, 0, 0);
    let mut pending = String::new();
    let mut results: Vec<Candidate> = Vec::new();
    loop {
        ensure!(e.store.trial_active(&e.report).await?, "trial ended");
        let chunk: ExecPollResponse = worker
            .rpc(
                "exec.poll",
                json!({"session_id":id,"stdout_after":out,"stderr_after":err}),
            )
            .await?;
        ensure!(
            chunk.session_id == id
                && chunk.stdout_next <= 128 * 1024
                && chunk.stdout_next == out + chunk.stdout.len() as u64,
            "invalid trial cursor"
        );
        out = chunk.stdout_next;
        err = chunk.stderr_next;
        let before = completed;
        for part in chunk.stdout.split_inclusive('\n') {
            pending.push_str(part);
            if !part.ends_with('\n') {
                continue;
            }
            let item: Candidate = serde_json::from_str(&pending)?;
            pending.clear();
            let settled = e
                .settled
                .lock()
                .map_err(|_| anyhow::anyhow!("trial ledger unavailable"))?
                .get(completed)
                .copied()
                .context("unsettled trial")?;
            item.validate(&e.options, completed, results.last(), settled)?;
            if item.total > 1 {
                results.pop();
            }
            results.push(item);
            completed += 1;
        }
        if before != completed {
            progress["completed"] = json!(completed);
            progress["candidates"] = json!(results);
            if let Ok(usage) = e.usage.try_lock() {
                progress["usage"] = usage.snapshot(&e.options);
            }
            e.store
                .trial_progress(&e.report, &progress.to_string())
                .await?;
        }
        if let Some(status) = chunk.status {
            let usage = e.usage.lock().await;
            ensure!(
                status == 0
                    && !usage.pending
                    && pending.is_empty()
                    && completed == e.options.total()
                    && usage.trial == completed
                    && results.iter().map(|c| c.input_tokens as u128).sum::<u128>()
                        == usage.input as u128
                    && results
                        .iter()
                        .map(|c| c.output_tokens as u128)
                        .sum::<u128>()
                        == usage.output as u128
                    && results.iter().map(|c| c.steps).sum::<usize>() == usage.requests as usize,
                "incomplete trial"
            );
            return Ok(results
                .into_iter()
                .rev()
                .filter(|c| c.eligible)
                .max_by_key(|c| c.score)
                .map(|c| (c.harness, c.score)));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
