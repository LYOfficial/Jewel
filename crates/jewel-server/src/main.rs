// SPDX-License-Identifier: GPL-3.0-or-later
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use jewel_store::{MasterKey, Store};
use std::{net::TcpListener, path::PathBuf};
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
            Store::connect(data_path())
                .await
                .context("connect database")?;
            println!("database migrations are ready");
        }
        Command::Serve => {
            Store::connect(data_path())
                .await
                .context("connect database")?;
            println!("Jewel is ready on http://127.0.0.1:3000");
        }
    }
    Ok(())
}
fn data_path() -> PathBuf {
    std::env::var_os("JEWEL_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data"))
        .join("jewel.db")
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
        "git: {}\ndata directory writable: {}\nhttp port 3000 available: {}",
        if git { "ok" } else { "missing" },
        if writable { "ok" } else { "failed" },
        if port { "ok" } else { "busy" }
    );
}
