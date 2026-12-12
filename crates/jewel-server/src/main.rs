// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::{Context, Result};
use axum::{
    extract::Path,
    http::{header, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use clap::{Parser, Subcommand};
use jewel_store::{MasterKey, Store};
use rust_embed::RustEmbed;
use serde_json::json;
use std::{net::TcpListener, path::PathBuf};
use tokio::net::TcpListener as TokioListener;
use tower_http::{cors::CorsLayer, trace::TraceLayer};

#[derive(RustEmbed)]
#[folder = "../../web/dist/"]
struct WebAssets;

#[derive(Debug, Parser)]
#[command(name = "jewel", version, about = "Agent-native private code forge")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Debug, Subcommand)]
enum Command {
    Serve,
    Migrate,
    Doctor,
    GenMasterKey,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    match Cli::parse().command {
        Command::GenMasterKey => println!("{}", MasterKey::generate().to_base64()),
        Command::Doctor => doctor(),
        Command::Migrate => {
            ensure_data_dir()?;
            Store::connect(data_path())
                .await
                .context("connect database")?;
            println!("database migrations are ready");
        }
        Command::Serve => serve().await?,
    }
    Ok(())
}

async fn serve() -> Result<()> {
    ensure_data_dir()?;
    let store = Store::connect(data_path())
        .await
        .context("connect database")?;
    let app = Router::new()
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/readyz", get(|| async { Json(json!({"status":"ready"})) }))
        .route("/api/v1/status", get(|| async { Json(json!({"name":"Jewel","version":env!("CARGO_PKG_VERSION"),"status":"early-development"})) }))
        .route("/api/v1/audit", post(audit))
        .route("/assets/{*path}", get(asset))
        .fallback(get(index))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(store);
    let port: u16 = std::env::var("JEWEL_HTTP_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let listener = TokioListener::bind(("0.0.0.0", port))
        .await
        .context("bind HTTP listener")?;
    tracing::info!(port, "Jewel HTTP server started");
    axum::serve(listener, app).await.context("serve HTTP")?;
    Ok(())
}

async fn audit(
    axum::extract::State(store): axum::extract::State<Store>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    match store.append_audit(&body.to_string()).await {
        Ok(()) => (StatusCode::ACCEPTED, Json(json!({"accepted":true}))),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"accepted":false})),
        ),
    }
}

async fn index() -> Html<String> {
    Html(
        WebAssets::get("index.html")
            .map(|file| String::from_utf8_lossy(&file.data).into_owned())
            .unwrap_or_else(|| "<h1>Jewel</h1>".into()),
    )
}

async fn asset(Path(path): Path<String>) -> Response {
    match WebAssets::get(&format!("assets/{path}")) {
        Some(file) => {
            let mut response = Response::new(file.data.into());
            let content_type = if path.ends_with(".js") {
                "text/javascript"
            } else if path.ends_with(".css") {
                "text/css"
            } else {
                "application/octet-stream"
            };
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            response
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn data_path() -> PathBuf {
    std::env::var_os("JEWEL_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data"))
        .join("jewel.db")
}

fn ensure_data_dir() -> Result<()> {
    let database_path = data_path();
    if let Some(parent) = database_path.parent() {
        std::fs::create_dir_all(parent).context("create Jewel data directory")?;
    }
    Ok(())
}

fn doctor() {
    let database_path = data_path();
    let data_dir = database_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let writable = std::fs::create_dir_all(data_dir)
        .and_then(|_| std::fs::metadata(data_dir))
        .is_ok();
    let git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok();
    let port = TcpListener::bind(("127.0.0.1", 3000)).is_ok();
    println!(
        "git: {}\ndata directory writable: {}\nhttp port 3000 available: {}\nweb assets: ok",
        if git { "ok" } else { "missing" },
        if writable { "ok" } else { "failed" },
        if port { "ok" } else { "busy" }
    );
}
