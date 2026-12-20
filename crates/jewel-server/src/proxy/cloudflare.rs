// SPDX-License-Identifier: GPL-3.0-or-later
//! Cloudflare v4 DNS-01. The caller persists the operation before the one
//! create attempt. Recovery only needs the same host, operation and value.
use crate::registries::Object;
use anyhow::{anyhow, ensure, Result};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use serde::Deserialize;
use std::{collections::HashSet, time::Duration};

const API: &str = "https://api.cloudflare.com/client/v4";
const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 4;
const MAX_BYTES: usize = 256 * 1024;

pub(super) struct Client {
    http: reqwest::Client,
    records: String,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

struct Challenge<'a> {
    name: String,
    comment: String,
    value: &'a str,
}

impl<'a> Challenge<'a> {
    fn new(host: &str, operation: &str, value: &'a str) -> Result<Self> {
        ensure!(
            host.len() <= 253 - "_acme-challenge.".len()
                && jewel_proxy::validate_hostname(host).as_deref() == Ok(host)
                && jewel_core::registry::valid_operation(operation)
                && value.len() == 43
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid DNS-01 challenge"
        );
        Ok(Self {
            name: format!("_acme-challenge.{host}"),
            comment: format!("jewel:{operation}"),
            value,
        })
    }
}

impl Client {
    pub(super) fn new(zone_id: &str, token: &str) -> Result<Self> {
        Self::build(zone_id, token, API)
    }

    #[cfg(test)]
    pub(super) fn fixture(zone_id: &str, token: &str, base: &str) -> Result<Self> {
        let port = base
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.strip_suffix("/client/v4"))
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| anyhow!("invalid Cloudflare fixture"))?;
        ensure!(
            port != 0 && base == format!("http://127.0.0.1:{port}/client/v4"),
            "invalid Cloudflare fixture"
        );
        Self::build(zone_id, token, base)
    }

    fn build(zone_id: &str, token: &str, base: &str) -> Result<Self> {
        ensure!(valid_id(zone_id), "invalid Cloudflare zone ID");
        ensure!(
            (1..=4096).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid Cloudflare token"
        );
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow!("invalid Cloudflare token"))?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .https_only(base == API)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(6))
            .build()
            .map_err(|_| anyhow!("cannot initialize Cloudflare client"))?;
        Ok(Self {
            http,
            records: format!("{base}/zones/{zone_id}/dns_records"),
        })
    }

    pub(super) async fn create(&self, host: &str, operation: &str, value: &str) -> Result<()> {
        let challenge = Challenge::new(host, operation, value)?;
        // Never replay a write or rely on its receipt (including the returned
        // record ID). Drop the body without buffering it and check actual state.
        let _ = self
            .http
            .post(&self.records)
            .json(&serde_json::json!({
                "type": "TXT", "name": challenge.name, "content": value,
                "ttl": 60, "comment": challenge.comment,
            }))
            .send()
            .await;
        ensure!(
            self.lookup(&challenge).await?.owned.is_some(),
            "Cloudflare TXT creation unconfirmed"
        );
        Ok(())
    }

    pub(super) async fn cleanup(&self, host: &str, operation: &str, value: &str) -> Result<()> {
        let challenge = Challenge::new(host, operation, value)?;
        let Some(id) = self.lookup(&challenge).await?.owned else {
            return Ok(());
        };
        let _ = self
            .http
            .delete(format!("{}/{id}", self.records))
            .send()
            .await;
        let after = self.lookup(&challenge).await?;
        ensure!(
            after.owned.is_none() && !after.ids.contains(&id),
            "Cloudflare TXT deletion unconfirmed"
        );
        Ok(())
    }

    async fn page(&self, name: &str, page: usize) -> Result<Page> {
        let mut response = self
            .http
            .get(&self.records)
            .query(&[("type", "TXT"), ("name", name)])
            .query(&[("page", page), ("per_page", PAGE_SIZE)])
            .send()
            .await
            .map_err(|_| anyhow!("Cloudflare TXT lookup failed"))?;
        ensure!(
            response.status() == reqwest::StatusCode::OK,
            "Cloudflare TXT lookup rejected"
        );
        ensure!(
            response
                .content_length()
                .is_none_or(|n| n <= MAX_BYTES as u64),
            "Cloudflare response too large"
        );
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow!("incomplete Cloudflare response"))?
        {
            ensure!(
                chunk.len() <= MAX_BYTES - body.len(),
                "Cloudflare response too large"
            );
            body.extend_from_slice(&chunk);
        }
        // Keep duplicate fields visible to serde and reject positional arrays.
        let Object(page) = serde_json::from_slice::<Object<Page>>(&body)
            .map_err(|_| anyhow!("invalid Cloudflare response"))?;
        ensure!(
            page.success && page.errors.is_empty(),
            "Cloudflare TXT lookup failed"
        );
        Ok(page)
    }

    async fn lookup(&self, challenge: &Challenge<'_>) -> Result<Listing> {
        let mut listing = Listing::default();
        let mut expected = None;
        for number in 1..=MAX_PAGES {
            let page = self.page(&challenge.name, number).await?;
            let Object(info) = page.result_info;
            let size = page.result.len();
            let pages = info.total_pages.max(1); // Empty lists may report zero pages.
            let totals = (pages, info.total_count, info.per_page);
            ensure!(
                expected.is_none_or(|previous| previous == totals)
                    && info.page.unwrap_or(1) == number
                    && pages <= MAX_PAGES
                    && (info.total_pages != 0 || size == 0)
                    && (pages == 1 || size > 0)
                    && size <= PAGE_SIZE
                    && info.count.is_none_or(|n| n == size)
                    && info.per_page.is_none_or(|n| (1..=PAGE_SIZE).contains(&n)
                        && size <= n
                        && (number == pages || size == n)),
                "inconsistent or excessive Cloudflare pagination"
            );
            expected = Some(totals);
            for Object(record) in page.result {
                listing.add(record, challenge)?;
            }
            if number == pages {
                ensure!(
                    info.total_count.is_none_or(|n| n == listing.ids.len()),
                    "incomplete Cloudflare listing"
                );
                return Ok(listing);
            }
        }
        anyhow::bail!("incomplete Cloudflare listing")
    }
}

#[derive(Deserialize)]
struct Page {
    success: bool,
    #[serde(default)]
    errors: Vec<serde::de::IgnoredAny>,
    result: Vec<Object<Record>>,
    result_info: Object<PageInfo>,
}

#[derive(Deserialize)]
struct PageInfo {
    page: Option<usize>,
    total_pages: usize,
    per_page: Option<usize>,
    count: Option<usize>,
    total_count: Option<usize>,
}

#[derive(Deserialize)]
struct Record {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    content: String,
    comment: Option<String>,
}

#[derive(Default)]
struct Listing {
    ids: HashSet<String>,
    owned: Option<String>,
}

impl Listing {
    fn add(&mut self, record: Record, challenge: &Challenge<'_>) -> Result<()> {
        ensure!(
            record.name == challenge.name
                && record.kind == "TXT"
                && valid_id(&record.id)
                && self.ids.insert(record.id.clone()),
            "invalid or duplicate Cloudflare TXT record"
        );
        if record.comment.as_deref() == Some(challenge.comment.as_str()) {
            // Cloudflare also returns TXT content with one pair of DNS quotes.
            let quoted = record
                .content
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'));
            ensure!(
                self.owned.is_none()
                    && (record.content == challenge.value || quoted == Some(challenge.value)),
                "conflicting Cloudflare TXT ownership"
            );
            self.owned = Some(record.id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
