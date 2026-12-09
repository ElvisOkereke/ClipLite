//! `cliplite-diagnostics-api`: configuration from the environment (see `config`),
//! migrations on start, hourly reaper, graceful shutdown on Ctrl-C / SIGTERM.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use cliplite_diagnostics_api::config::Config;
use cliplite_diagnostics_api::storage::S3Storage;
use cliplite_diagnostics_api::{reaper, router, AppState};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    let cfg = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(cfg).await {
        tracing::error!("fatal: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cfg: Config) -> anyhow::Result<()> {
    let db = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&cfg.database_url)
        .await
        .context("connect to Postgres")?;
    sqlx::migrate!("./migrations").run(&db).await.context("run migrations")?;
    let storage =
        S3Storage::new(cfg.r2_endpoint.clone(), &cfg.r2_bucket, &cfg.r2_access_key_id, &cfg.r2_secret_access_key)?;
    let mut state = AppState::new(db, Arc::new(storage));
    state.trust_fly_client_ip = cfg.trust_fly_client_ip;
    reaper::spawn(state.clone(), Duration::from_secs(3600));

    let addr = SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, cfg.port));
    let listener = cliplite_diagnostics_api::dual_stack_listener(addr).with_context(|| format!("bind {addr}"))?;
    tracing::info!(%addr, "listening");
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown())
        .await
        .context("serve")
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
    tracing::info!("shutting down");
}
