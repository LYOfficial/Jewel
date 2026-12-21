// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use jewel_store::imports::{Discussion, Grant, GrantToken, Record};
use std::{fmt, ops::AsyncFnOnce};
use tokio::sync::Mutex;

#[cfg(test)]
mod tests;

const INVALID_TOKEN: &str = "令牌无效或已过期，请重新授权";

#[derive(Debug)]
pub(super) struct Diagnostic(pub &'static str);
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Diagnostic {}
pub(super) fn failure(e: anyhow::Error) -> Response {
    if matches!(e.downcast_ref::<StoreError>(), Some(StoreError::Forbidden)) {
        return super::failure(StoreError::Forbidden);
    }
    error(
        e.downcast_ref::<Diagnostic>()
            .map_or("无法读取来源，请检查仓库、令牌与网络", |d| d.0),
    )
}
pub(super) struct Forge {
    pub provider: ExternalProvider,
    token: Option<String>,
    account: Option<String>,
    grant: Option<(Store, GrantOwner)>,
    rotation: Mutex<Rotation>,
    http: reqwest::Client,
}

#[derive(Default)]
struct Rotation {
    revision: u64,
    short_lived: bool,
    unconfirmed: bool,
}

// Tie a 401 to the exchange that issued the credential, even if the provider
// returns the same bearer string with a new refresh token.
struct AccessToken {
    value: String,
    revision: u64,
}

fn expires_within(token: &GrantToken, seconds: i64) -> bool {
    token
        .expires
        .is_some_and(|t| t <= jiff::Timestamp::now().as_second() + seconds)
}

fn valid_access(token: GrantToken, revision: u64) -> Result<AccessToken> {
    ensure!(!expires_within(&token, 0), Diagnostic(INVALID_TOKEN));
    Ok(AccessToken {
        value: token.access,
        revision,
    })
}

// Only the grant read, refresh and commit are serialized on the shared Forge.
// Read *after* locking: waiters must see rotation or revocation.
async fn gitee_credential(
    rotation: &Mutex<Rotation>,
    read: impl AsyncFnOnce() -> Result<Grant>,
    force: bool,
    rejected: Option<&AccessToken>,
    rotate: impl AsyncFnOnce(Grant) -> Result<GrantToken>,
) -> Result<AccessToken> {
    let mut state = rotation.lock().await;
    let grant = read().await?;
    ensure!(!state.unconfirmed, Diagnostic(INVALID_TOKEN));
    let forced = force
        || rejected
            .is_some_and(|old| old.revision == state.revision && old.value == grant.token.access);
    // A fresh token may itself have a lifetime shorter than the 30s margin.
    // A late 401 should also reuse any still-valid replacement.
    let margin = if state.short_lived || rejected.is_some() {
        0
    } else {
        30
    };
    if !forced && (grant.token.refresh.is_none() || !expires_within(&grant.token, margin)) {
        return valid_access(grant.token, state.revision);
    }
    ensure!(grant.token.refresh.is_some(), Diagnostic(INVALID_TOKEN));
    // A failed or cancelled exchange may already have consumed the refresh
    // token. Fail closed for this Forge until a rotation is known to commit.
    state.unconfirmed = true;
    let token = rotate(grant).await?;
    state.unconfirmed = false;
    state.revision += 1;
    state.short_lived = expires_within(&token, 30);
    valid_access(token, state.revision)
}

#[derive(Serialize, utoipa::ToSchema)]
#[schema(as = ImportRepository)]
pub(super) struct Repository {
    pub source: String,
    pub id: String,
    pub branch: String,
    pub size_kib: u64,
    pub permission: &'static str,
    owner: String,
    name: String,
    private: bool,
    fork: bool,
    archived: bool,
    updated: String,
    pub imported: bool,
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}
fn identifier(v: &Value) -> Result<String> {
    let s = if let Some(n) = v.as_u64() {
        n.to_string()
    } else {
        v.as_str().context("missing ID")?.to_owned()
    };
    ensure!(
        !s.is_empty() && s.len() <= 64 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    );
    Ok(s)
}

// A normal permission denial must not start a retry. A reset timestamp alone
// is present even on GitHub responses with quota remaining.
fn retry_delay(status: StatusCode, headers: &HeaderMap, attempt: u32, now: u64) -> Option<u64> {
    let field = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let decimal = |v: &str| {
        (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.parse::<u64>().unwrap_or(u64::MAX))
    };
    let after = field("retry-after").and_then(|v| {
        decimal(v).or_else(|| {
            let date = httpdate::parse_http_date(v).ok()?;
            Some(
                date.duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_secs()
                    .saturating_sub(now),
            )
        })
    });
    let exhausted = field("x-ratelimit-remaining") == Some("0");
    if status != StatusCode::TOO_MANY_REQUESTS
        && !(status == StatusCode::FORBIDDEN && (after.is_some() || exhausted))
    {
        return None;
    }
    let reset = field("x-ratelimit-reset")
        .and_then(decimal)
        .map(|t| t.saturating_sub(now));
    let delay = if exhausted {
        after.max(reset)
    } else {
        after.or(reset)
    };
    Some(delay.unwrap_or(2 << attempt).max(1))
}

impl Forge {
    pub fn new(provider: ExternalProvider, token: &str) -> Result<Self> {
        ensure!((8..=4096).contains(&token.len()) && token.bytes().all(|c| c.is_ascii_graphic()));
        Ok(Self {
            provider,
            token: Some(token.to_owned()),
            account: None,
            grant: None,
            rotation: Mutex::default(),
            http: oauth::http_client()?,
        })
    }
    pub fn authorized(
        store: &Store,
        owner: GrantOwner,
        provider: ExternalProvider,
        account: &str,
    ) -> Result<Self> {
        Ok(Self {
            provider,
            token: None,
            account: Some(account.to_owned()),
            grant: Some((store.clone(), owner)),
            rotation: Mutex::default(),
            http: oauth::http_client()?,
        })
    }

    pub async fn credential(&self, force: bool) -> Result<String> {
        Ok(self.read_credential(force, None).await?.value)
    }

    async fn read_credential(
        &self,
        force: bool,
        rejected: Option<&AccessToken>,
    ) -> Result<AccessToken> {
        let Some((store, owner)) = &self.grant else {
            return Ok(AccessToken {
                value: self.token.clone().context("missing credential")?,
                revision: 0,
            });
        };
        let key = configured_master_key()?;
        let read = async || {
            let grant = store.import_grant(owner, &key).await?;
            ensure!(
                grant.info.provider == oauth::name(self.provider)
                    && Some(&grant.info.external_id) == self.account.as_ref()
            );
            Ok(grant)
        };
        if self.github() {
            let grant = read().await?;
            ensure!(!force, Diagnostic(INVALID_TOKEN));
            return valid_access(grant.token, 0);
        }
        gitee_credential(&self.rotation, read, force, rejected, async |mut grant| {
            let client = store
                .oauth_client("gitee")
                .await?
                .context("disabled provider")?;
            oauth::refresh_gitee(&self.http, &client, &mut grant)
                .await
                .map_err(|_| Diagnostic(INVALID_TOKEN))?;
            store.rotate_import_grant(owner, &grant, &key).await?;
            Ok(grant.token)
        })
        .await
    }
    fn github(&self) -> bool {
        self.provider == ExternalProvider::Github
    }
    async fn get(&self, path: &str, cache: Option<(&Store, &ImportItemRecord)>) -> Result<Value> {
        if let Some((store, item)) = cache {
            if let Some(page) = store.import_page(&item.id, path).await? {
                return Ok(serde_json::from_str(&page)?);
            }
            store
                .import_progress(item, &format!("读取历史 {path}"))
                .await?;
        }
        let root = if self.github() {
            "https://api.github.com"
        } else {
            "https://gitee.com/api/v5"
        };
        let mut refreshed = false;
        let mut rejected = None;
        for attempt in 0..=3 {
            let token = self
                .read_credential(false, rejected.take().as_ref())
                .await?;
            let mut response = self
                .http
                .get(format!("{root}{path}"))
                .bearer_auth(&token.value)
                .send()
                .await?;
            let status = response.status();
            let headers = response.headers();
            let field = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
            if field("x-github-sso").is_some_and(|s| s.contains("required")) {
                bail!(Diagnostic("请在 GitHub 为令牌完成该组织的 SAML SSO 授权"))
            }
            if let Some(delay) = retry_delay(
                status,
                headers,
                attempt,
                jiff::Timestamp::now().as_second() as u64,
            ) {
                if attempt == 3 || delay > 86400 || (cache.is_none() && delay > 5) {
                    bail!(Diagnostic("提供方正在限流，请稍后重试"))
                }
                drop(response);
                if let Some((store, item)) = cache {
                    store.defer_import_history(item, delay).await?;
                    wait_for_history(store, item).await?;
                    store
                        .import_progress(item, &format!("读取历史 {path}"))
                        .await?;
                } else {
                    sleep(Duration::from_secs(delay)).await;
                }
                continue;
            }
            if status == StatusCode::FORBIDDEN {
                bail!(Diagnostic(
                    "访问受限，请组织管理员批准第三方应用，或改用已获批准的只读 PAT"
                ))
            }
            if status == StatusCode::UNAUTHORIZED {
                if !self.github() && self.grant.is_some() && !refreshed && attempt < 3 {
                    rejected = Some(token);
                    refreshed = true;
                    continue;
                }
                bail!(Diagnostic(INVALID_TOKEN))
            }
            ensure!(status.is_success());
            let mut bytes = vec![];
            while let Some(chunk) = response.chunk().await? {
                ensure!(bytes.len() + chunk.len() <= 4 * 1024 * 1024);
                bytes.extend(chunk)
            }
            let raw = std::str::from_utf8(&bytes)?;
            ensure!(!raw.contains(&token.value));
            let value = serde_json::from_str(raw)?;
            if let Some((store, item)) = cache {
                require_space(bytes.len() as u64)?;
                store.save_import_page(&item.id, path, raw).await?
            }
            return Ok(value);
        }
        bail!("retry limit")
    }
    async fn pages(
        &self,
        path: &str,
        cache: Option<(&Store, &ImportItemRecord)>,
    ) -> Result<Vec<Value>> {
        let mut result = vec![];
        let separator = if path.contains('?') { '&' } else { '?' };
        for page in 1..=100 {
            let url = format!("{path}{separator}per_page=100&page={page}");
            let Value::Array(rows) = self.get(&url, cache).await? else {
                bail!("invalid page")
            };
            let done = rows.len() < 100;
            result.extend(rows);
            if done {
                return Ok(result);
            }
        }
        bail!(Diagnostic("来源条目超过单类 10000 条限制"))
    }
    pub async fn account(&self) -> Result<String> {
        let user = self.get("/user", None).await?;
        let id = identifier(&user["id"])?;
        ensure!(
            self.account.as_ref().is_none_or(|expected| expected == &id),
            Diagnostic(CHANGED)
        );
        Ok(id)
    }
    fn describe(&self, row: &Value, account: &str) -> Result<Repository> {
        let full = text(row, "full_name");
        let (owner, name) = full.split_once('/').context("repository")?;
        valid_name(owner)?;
        valid_name(name)?;
        let p = &row["permissions"];
        let permission = if identifier(&row["owner"]["id"])? == account {
            "owner"
        } else if p["admin"] == true {
            "admin"
        } else if p["push"] == true || p["maintain"] == true {
            "write"
        } else {
            "read"
        };
        let branch = text(row, "default_branch");
        jewel_git::validate_branch(branch)?;
        Ok(Repository {
            source: format!("https://{}/{full}", self.provider.host()),
            id: identifier(&row["id"])?,
            owner: owner.into(),
            name: name.into(),
            permission,
            branch: branch.into(),
            size_kib: row["size"].as_u64().unwrap_or(0),
            private: row["private"] != false,
            fork: row["fork"] == true,
            archived: row["archived"] == true,
            updated: text(row, "updated_at").into(),
            imported: false,
        })
    }
    pub async fn repository(&self, source: &str, account: &str) -> Result<Repository> {
        validate_import_source(self.provider, source)?;
        let path = source
            .strip_prefix(&format!("https://{}/", self.provider.host()))
            .context("source")?;
        let row = self.get(&format!("/repos/{path}"), None).await?;
        let repo = self.describe(&row, account)?;
        ensure!(repo.source == source);
        Ok(repo)
    }
    pub async fn discover(&self) -> Result<(Vec<Repository>, Vec<String>)> {
        let account = self.account().await?;
        let mut rows = self.pages("/user/repos", None).await?;
        let mut diagnostics = vec![];
        let org_path = if self.github() {
            "/user/memberships/orgs?state=active"
        } else {
            "/user/orgs"
        };
        match self.pages(org_path, None).await {
            Ok(orgs) if !orgs.is_empty() => {
                for org in orgs.iter().take(50) {
                    let name = text(
                        if self.github() {
                            &org["organization"]
                        } else {
                            org
                        },
                        "login",
                    );
                    if valid_name(name).is_err() {
                        continue;
                    }
                    let message = match self.pages(&format!("/orgs/{name}/repos"), None).await {
                        Ok(list) if !list.is_empty() => {
                            rows.extend(list);
                            "可访问"
                        }
                        Ok(_) => "未发现可见仓库，请确认组织授权及仓库范围",
                        Err(e) => e
                            .downcast_ref::<Diagnostic>()
                            .map_or("请检查组织权限或改用只读 PAT", |d| d.0),
                    };
                    diagnostics.push(format!("{name}：{message}"));
                }
            }
            _ => diagnostics.push(
                "未列出组织，请检查组织成员读取权限、第三方应用审批和 SAML SSO，或改用已授权的 PAT"
                    .to_owned(),
            ),
        }
        let mut items = vec![];
        let mut seen = HashSet::new();
        for row in rows {
            let Ok(repo) = self.describe(&row, &account) else {
                continue;
            };
            if seen.insert(repo.id.clone()) {
                items.push(repo);
            }
        }
        Ok((items, diagnostics))
    }
    fn record(
        &self,
        row: &Value,
        kind: &'static str,
        number: &str,
        fallback: &str,
    ) -> Result<Record> {
        let user = &row["user"];
        let login = user["login"].as_str().unwrap_or("ghost");
        let url = text(row, "html_url");
        let url = if url.starts_with(&format!("https://{}/", self.provider.host())) {
            url
        } else {
            fallback
        };
        let created = row["created_at"]
            .as_str()
            .or_else(|| row["submitted_at"].as_str())
            .unwrap_or_default();
        Ok(Record {
            id: identifier(&row["id"])?,
            number: number.into(),
            kind,
            url: url.into(),
            author_id: identifier(&user["id"]).ok(),
            login: login.into(),
            created: created.into(),
            body: text(row, "body").into(),
            detail: json!({"state":row["state"],"path":row["path"],"line":row["line"],"sha":row["head"]["sha"]}),
        })
    }
    pub async fn discussions(
        &self,
        store: &Store,
        item: &ImportItemRecord,
        plan: &Plan,
    ) -> Result<Vec<Discussion>> {
        let full = plan
            .source
            .strip_prefix(&format!("https://{}/", self.provider.host()))
            .context("source")?;
        let root = format!("/repos/{full}");
        let cache = Some((store, item));
        let mut discussions = vec![];
        let mut seen = HashSet::new();
        for resource in ["issues", "pulls"] {
            let pr = resource == "pulls";
            for row in self
                .pages(&format!("{root}/{resource}?state=all"), cache)
                .await?
            {
                if !pr && !row["pull_request"].is_null() {
                    continue;
                }
                let number = identifier(&row["number"])?;
                if !seen.insert((resource, identifier(&row["id"])?)) {
                    continue;
                }
                let link = format!("{}/{resource}/{number}", plan.source);
                let record = self.record(&row, if pr { "pr" } else { "issue" }, &number, &link)?;
                let state = if pr
                    && (!row["merged_at"].is_null()
                        || row["merged"] == true
                        || row["state"] == "merged")
                {
                    "merged"
                } else if row["state"] == "open" {
                    "open"
                } else {
                    "closed"
                };
                let branches = if pr {
                    let head = text(&row["head"], "ref");
                    let base = text(&row["base"], "ref");
                    for branch in [head, base] {
                        if !branch.is_empty() {
                            jewel_git::validate_branch(branch)?;
                        }
                    }
                    Some((head.into(), base.into()))
                } else {
                    None
                };
                let mut urls = vec![];
                if !pr || self.github() {
                    urls.push((
                        if pr { "comment" } else { "issue_comment" },
                        format!("issues/{number}/comments"),
                    ))
                }
                if pr {
                    urls.push(("inline", format!("pulls/{number}/comments")));
                    if self.github() {
                        urls.push(("review", format!("pulls/{number}/reviews")))
                    }
                }
                let mut notes = vec![];
                for (kind, path) in urls {
                    for note in self.pages(&format!("{root}/{path}"), cache).await? {
                        if seen.insert((kind, identifier(&note["id"])?)) {
                            notes.push(self.record(&note, kind, &number, &record.url)?)
                        }
                    }
                }
                discussions.push(Discussion {
                    record,
                    title: text(&row, "title").into(),
                    updated: text(&row, "updated_at").into(),
                    state: state.into(),
                    branches,
                    notes,
                });
            }
        }
        Ok(discussions)
    }
}
