// SPDX-License-Identifier: GPL-3.0-or-later
//! One JSON record per event. Request URLs, error chains and dependency logs
//! may contain credentials and must never be formatted into the service log.
use axum::{
    extract::{MatchedPath, Request},
    middleware::Next,
    response::Response,
};
use serde_json::{json, Value};
use std::{fmt, time::Instant};
use tracing::{
    field::{Field, Visit},
    Event, Subscriber,
};
use tracing_subscriber::{
    fmt::{format::Writer, FmtContext, FormatEvent, FormatFields},
    registry::LookupSpan,
};

pub(super) fn init() {
    tracing_subscriber::fmt()
        .with_env_filter("off,jewel_server=info,jewel_proxy=info")
        .event_format(ServiceLog)
        .init();
}

struct ServiceLog;
struct Fields(Value);

impl Visit for Fields {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if matches!(
            field.name(),
            "port" | "status" | "elapsed_ms" | "elapsed_us"
        ) {
            self.0[field.name()] = value.into();
        }
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        if field.name() == "tls" {
            self.0["tls"] = value.into();
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        // Only fixed event messages, route templates and service-generated IDs.
        if matches!(
            field.name(),
            "message"
                | "request_id"
                | "method"
                | "route"
                | "run"
                | "publication_attempt"
                | "report"
                | "usage_id"
                | "server_id"
                | "server"
                | "digest"
                | "fingerprint"
        ) {
            self.0[field.name()] = format!("{value:?}").into();
        }
    }
}

impl<S, N> FormatEvent<S, N> for ServiceLog
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let meta = event.metadata();
        let mut fields = Fields(
            json!({"timestamp": jiff::Timestamp::now(), "level": meta.level().as_str(), "target": meta.target()}),
        );
        event.record(&mut fields);
        writeln!(writer, "{}", fields.0)
    }
}

pub(super) async fn access(request: Request, next: Next) -> Response {
    let start = Instant::now();
    let id = uuid::Uuid::now_v7().to_string();
    let route = request.extensions().get::<MatchedPath>().cloned();
    let method = match request.method().as_str() {
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" => {
            request.method().clone()
        }
        _ => axum::http::Method::from_bytes(b"OTHER").unwrap(),
    };
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("x-request-id", id.parse().unwrap());
    let route = route.as_ref().map_or("fallback", MatchedPath::as_str);
    let status = response.status().as_u16();
    if status >= 400
        || !matches!(
            route,
            "/healthz" | "/readyz" | "/metrics" | "/_next/{*path}"
        )
    {
        let elapsed_us = start.elapsed().as_micros() as u64;
        tracing::info!(request_id=%id, %method, %route, status, elapsed_us, "HTTP response");
    }
    response
}
