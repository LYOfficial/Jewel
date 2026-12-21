// SPDX-License-Identifier: GPL-3.0-or-later
//! Signed, bounded, public HTTPS callbacks. No network access on the mutation path.
use super::*;
use hmac::{Hmac, KeyInit, Mac};
use jewel_store::webhooks::{Claim, DeliveryPage, Event, Webhook, WebhookReceipt};
use server_access::{admin, Session};
use std::net::{IpAddr, SocketAddr};

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WebhookRequest {
    #[schema(max_length = 1024)]
    url: String,
    #[schema(min_items = 1, max_items = 5)]
    events: Vec<Event>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WebhookAction {
    #[schema(pattern = "^(test|remove|resume)$")]
    action: String,
}

fn destination(raw: &str) -> Option<reqwest::Url> {
    if raw.len() > 1024 || raw.bytes().any(|b| !b.is_ascii_graphic() || b == b'\\') {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || jewel_proxy::validate_hostname(host).ok()? != host
        || !(url.as_str() == raw || url.as_str() == format!("{raw}/"))
    {
        return None;
    }
    Some(url)
}

fn failure(error: StoreError) -> Response {
    match error {
        StoreError::Conflict => api_error::response(StatusCode::CONFLICT, "webhook_conflict"),
        StoreError::InvalidMasterKey => {
            api_error::response(StatusCode::SERVICE_UNAVAILABLE, "webhook_key_unavailable")
        }
        StoreError::Database(_) | StoreError::Encryption => {
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        _ => store_error(error),
    }
}

/// List destinations and recent attempts as a human superadmin. Paths and secrets are never returned.
#[utoipa::path(get,path="/api/v1/repositories/{id}/webhooks",tag="Webhooks",responses((status=200,body=openapi::Items<Webhook>)))]
pub(super) async fn list_webhooks(
    State(store): State<Store>,
    Path(repo): Path<String>,
    auth: Session,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let items = store
        .webhooks(admin(&auth, &headers)?, &repo)
        .await
        .map_err(failure)?;
    Ok(private_json(openapi::Items { items }))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(super) struct DeliveryQuery {
    /// Omit to include every state. Only `failed` is accepted.
    #[param(pattern = "^failed$")]
    state: Option<String>,
    /// Exclusive delivery ID from the preceding page for this hook and filter.
    #[param(pattern = "^[0-9a-f]{32}$")]
    before: Option<String>,
}

/// Read up to 20 retained deliveries, newest first. This never sends a callback.
#[utoipa::path(get, path = "/api/v1/repositories/{id}/webhooks/{hook}/deliveries", tag = "Webhooks",
    params(DeliveryQuery), responses((status = 200, body = DeliveryPage), (status = 400),
    (status = 404, description = "Subscription or cursor no longer available in this selection")))]
pub(super) async fn webhook_history(
    State(store): State<Store>,
    Path((repo, hook)): Path<(String, String)>,
    auth: Session,
    headers: HeaderMap,
    Query(query): Query<DeliveryQuery>,
) -> Result<Response, Response> {
    let session = admin(&auth, &headers)?;
    if !matches!(query.state.as_deref(), None | Some("failed"))
        || query.before.as_ref().is_some_and(|id| {
            id.len() != 32 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    store
        .webhook_history(
            session,
            &repo,
            &hook,
            query.state.is_some(),
            query.before.as_deref(),
        )
        .await
        .map(private_json)
        .map_err(failure)
}

/// Create a subscription. Save the returned signing key now; it cannot be retrieved later.
#[utoipa::path(post,path="/api/v1/repositories/{id}/webhooks",tag="Webhooks",request_body=WebhookRequest,
    responses((status=201,body=WebhookReceipt),(status=400),(status=409),(status=503)))]
pub(super) async fn add_webhook(
    State(store): State<Store>,
    Path(repo): Path<String>,
    auth: Session,
    headers: HeaderMap,
    Json(body): Json<WebhookRequest>,
) -> Result<impl IntoResponse, Response> {
    let session = admin(&auth, &headers)?;
    let url = destination(&body.url)
        .ok_or_else(|| failure(StoreError::InvalidValue("webhook_url".into())))?;
    let key = configured_master_key().map_err(failure)?;
    let item = store
        .add_webhook(
            session,
            &repo,
            url.host_str().unwrap(),
            url.as_str(),
            body.events,
            &key,
        )
        .await
        .map_err(failure)?;
    Ok((StatusCode::CREATED, Json(item)))
}

/// Queue a signed ping, remove the hook, or resume future events after an offline restore.
#[utoipa::path(post,path="/api/v1/repositories/{id}/webhooks/{hook}",tag="Webhooks",request_body=WebhookAction,
    responses((status=204),(status=404),(status=409)))]
pub(super) async fn webhook_action(
    State(store): State<Store>,
    Path((repo, hook)): Path<(String, String)>,
    auth: Session,
    headers: HeaderMap,
    Json(body): Json<WebhookAction>,
) -> Result<StatusCode, Response> {
    store
        .webhook_action(admin(&auth, &headers)?, &repo, &hook, &body.action)
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

// Conservative allowlist: reject shared, local, documentation, benchmark,
// relay, translation and special-use ranges, including mapped IPv4.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [168, 63, 129, 16]
        ),
        IpAddr::V6(ip) => {
            matches!(ip.segments(), [0x2000..=0x3fff, ..])
                && !matches!(
                    ip.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}

fn pin(mut addresses: impl Iterator<Item = SocketAddr>) -> Result<SocketAddr, &'static str> {
    let addr = addresses.next().ok_or("dns")?;
    if !public(addr.ip()) || addresses.any(|a| !public(a.ip())) {
        return Err("destination");
    }
    Ok(addr)
}

fn request(
    client: reqwest::ClientBuilder,
    addr: SocketAddr,
    url: reqwest::Url,
    secret: &str,
    claim: &Claim,
) -> Result<reqwest::RequestBuilder, &'static str> {
    let host = url.host_str().ok_or("destination")?;
    let client = client
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(8))
        .resolve(host, addr)
        .build()
        .map_err(|_| "transport")?;
    let data: serde_json::Value = serde_json::from_str(&claim.payload).map_err(|_| "payload")?;
    // Older outboxes may already have queued an unknown state.
    if claim.event == "run"
        && data["state"]
            .as_str()
            .and_then(jewel_core::RunState::from_name)
            .is_none()
    {
        return Err("payload");
    }
    let body = json!({
        "id":claim.id, "repository_id":claim.repository_id, "event":claim.event,
        "created_at":claim.created_at, "data":data
    })
    .to_string();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| "key")?;
    mac.update(body.as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    Ok(client
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .header("X-Jewel-Delivery", &claim.id)
        .header("X-Jewel-Event", &claim.event)
        .header("X-Jewel-Signature-256", format!("sha256={signature}"))
        .body(body))
}

async fn send(store: &Store, claim: &Claim) -> Result<u16, &'static str> {
    let key = configured_master_key().map_err(|_| "key")?;
    let (raw, secret) = claim.destination(&key).map_err(|_| "key")?;
    let url = destination(&raw)
        .filter(|u| u.host_str() == Some(&claim.host))
        .ok_or("destination")?;
    // Resolve once per attempt, reject mixed answers and pin the validated
    // socket while keeping the original hostname for Host, SNI and TLS.
    let addresses = tokio::net::lookup_host((claim.host.as_str(), 443))
        .await
        .map_err(|_| "dns")?;
    let addr = pin(addresses)?;
    let request = request(reqwest::Client::builder(), addr, url, &secret, claim)?;
    if !store
        .webhook_active(claim)
        .await
        .map_err(|_| "unavailable")?
    {
        return Err("inactive");
    }
    request
        .send()
        .await
        .map(|r| r.status().as_u16())
        .map_err(|e| {
            if e.is_timeout() {
                "timeout"
            } else {
                "transport"
            }
        })
}

pub(super) async fn scheduler(store: Store) {
    let mut pending = tokio::task::JoinSet::new();
    loop {
        while pending.try_join_next().is_some() {}
        if pending.len() >= 4 {
            pending.join_next().await;
            continue;
        }
        let claim = match store.due_webhook().await {
            Ok(Some(claim)) => claim,
            other => {
                if other.is_err() {
                    tracing::warn!("webhook outbox unavailable");
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let store = store.clone();
        pending.spawn(async move {
            let outcome = timeout(Duration::from_secs(12), send(&store, &claim))
                .await
                .unwrap_or(Err("timeout"));
            if store.finish_webhook(&claim, outcome).await.is_err() {
                tracing::warn!("cannot record webhook result");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio_rustls::{rustls, TlsAcceptor};

    #[test]
    fn filter_entire_dns_answer_before_pinning() {
        let remote: SocketAddr = "1.1.1.1:443".parse().unwrap();
        assert_eq!(pin([remote].into_iter()), Ok(remote));
        assert!(public("2606:4700:4700::1111".parse().unwrap()));
        assert_eq!(pin(std::iter::empty()), Err("dns"));
        for ip in [
            "127.0.0.1",
            "0.0.0.0",
            "192.168.1.1",
            "10.0.0.1",
            "100.100.100.200",
            "169.254.169.254",
            "172.31.255.255",
            "192.0.2.1",
            "198.19.1.1",
            "224.1.1.1",
            "::1",
            "::ffff:1.1.1.1",
            "64:ff9b::1",
            "fe80::1",
            "fc00::1",
            "2001:db8::1",
            "2002:abcd::1",
        ] {
            let local = SocketAddr::new(ip.parse().unwrap(), 443);
            for answer in [[local, remote], [remote, local]] {
                assert_eq!(pin(answer.into_iter()), Err("destination"), "{ip}");
            }
        }
    }

    #[tokio::test]
    async fn signed_ping_over_pinned_tls_rejects_redirects() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::connect(dir.path().join("test.db")).await?;
        let password = store.ensure_bootstrap_admin().await?.unwrap();
        let (user, token) = store.password_login("admin", &password).await?;
        store
            .change_credentials(
                &user.user.id,
                "admin",
                "test-fixture-password",
                Some(&token),
            )
            .await?;
        store
            .create_repository("repo", "admin", "demo", "main", "private")
            .await?;
        let master = MasterKey::generate();
        let host = "receiver.invalid";
        let url = destination("https://receiver.invalid/notify").unwrap();
        let receipt = jewel_store::with_request_actor(user.user.id, async {
            let receipt = store
                .add_webhook(
                    &token,
                    "repo",
                    host,
                    url.as_str(),
                    vec![Event::Run],
                    &master,
                )
                .await?;
            store
                .webhook_action(&token, "repo", &receipt.id, "test")
                .await?;
            Ok::<_, StoreError>(receipt)
        })
        .await?;
        let mut claim = store.due_webhook().await?.unwrap();
        assert_eq!(
            claim.destination(&master)?,
            (url.to_string(), receipt.secret.clone())
        );
        let cert = rcgen::generate_simple_self_signed(vec![host.to_owned()])?;
        let root = reqwest::Certificate::from_der(cert.cert.der())?;
        // Use the same explicit provider as the proxy (ADR 0009).
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let config = rustls::ServerConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der())
                    .into(),
            )?;
        let tls = TlsAcceptor::from(std::sync::Arc::new(config));
        let listener = TokioListener::bind("127.0.0.1:0").await?;
        // Only this test passes a loopback address directly to the transport.
        let req = request(
            reqwest::Client::builder().add_root_certificate(root),
            listener.local_addr()?,
            url,
            &receipt.secret,
            &claim,
        )
        .unwrap();
        let receiver = async {
            let mut stream = BufReader::new(tls.accept(listener.accept().await?.0).await?);
            assert_eq!(stream.get_ref().get_ref().1.server_name(), Some(host));
            let mut line = String::new();
            stream.read_line(&mut line).await?;
            assert_eq!(line, "POST /notify HTTP/1.1\r\n");
            let mut headers = HashMap::new();
            loop {
                line.clear();
                stream.read_line(&mut line).await?;
                if line == "\r\n" {
                    break;
                }
                let (k, v) = line.trim().split_once(": ").unwrap();
                headers.insert(k.to_ascii_lowercase(), v.to_owned());
            }
            assert_eq!(headers["host"], host);
            assert_eq!(headers["x-jewel-delivery"], claim.id);
            assert_eq!(headers["x-jewel-event"], "ping");
            let mut body = vec![0; headers["content-length"].parse()?];
            stream.read_exact(&mut body).await?;
            let signature = hex::decode(
                headers["x-jewel-signature-256"]
                    .strip_prefix("sha256=")
                    .unwrap(),
            )?;
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(receipt.secret.as_bytes()).unwrap();
            mac.update(&body);
            mac.verify_slice(&signature).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body)?,
                json!({"id":claim.id,"created_at":claim.created_at,"repository_id":"repo","event":"ping","data":{}})
            );
            stream.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /never\r\nContent-Length: 0\r\n\r\n").await?;
            stream.flush().await?;
            Ok::<_, anyhow::Error>(())
        };
        let (result, response) = timeout(Duration::from_secs(5), async {
            tokio::join!(receiver, req.send())
        })
        .await?;
        result?;
        assert_eq!(response?.status(), 307);
        claim.event = "run".into();
        claim.payload = json!({"id":"r","state":r"\u0043reated"}).to_string();
        assert!(matches!(
            request(
                reqwest::Client::builder(),
                listener.local_addr()?,
                destination("https://receiver.invalid/notify").unwrap(),
                &receipt.secret,
                &claim,
            ),
            Err("payload")
        ));
        store.pool().close().await;
        Ok(())
    }
}
