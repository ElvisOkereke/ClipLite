//! `cliplite-diagnostics-api`: configuration from the environment (see `config`),
//! migrations on start, hourly reaper (or `POST /internal/reap`), graceful shutdown on Ctrl-C / SIGTERM.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use cliplite_diagnostics_api::config::Config;
use cliplite_diagnostics_api::config::{source_warning, ReaperMode};
use cliplite_diagnostics_api::dashboard::{Dashboard, HttpGitHub};
use cliplite_diagnostics_api::db::pool_options;
use cliplite_diagnostics_api::github::{GitHubIssues, GITHUB_API};
use cliplite_diagnostics_api::llm_proxy::{self, LlmProxy};
use cliplite_diagnostics_api::oidc::{HttpJwks, OidcPolicy, OidcVerifier};
use cliplite_diagnostics_api::storage::S3Storage;
use cliplite_diagnostics_api::{
    reaper, router, AppState, RateLimiter, PER_INSTALL_PER_HOUR, PER_IP_PER_HOUR, REAP_PER_IP_PER_HOUR,
};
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
    let db = pool_options().connect(&cfg.database_url).await.context("connect to Postgres")?;
    sqlx::migrate!("./migrations").run(&db).await.context("run migrations")?;
    // Model calls in flight when the last instance stopped are charged their reservation.
    let recovered = llm_proxy::recover_reservations(&db).await.context("recover agent reservations")?;
    if recovered > 0 {
        tracing::warn!(runs = recovered, "charged agent model reservations left by a previous instance");
    }
    let storage =
        S3Storage::new(cfg.s3_endpoint.clone(), &cfg.s3_bucket, &cfg.s3_access_key_id, &cfg.s3_secret_access_key)?;
    let mut state = AppState::new(db, Arc::new(storage));
    state.client_ip_source = cfg.client_ip_source;
    state.client_ip_hops = cfg.client_ip_trusted_hops as usize;
    if let Some(w) = source_warning(std::env::var("K_SERVICE").ok().as_deref(), cfg.client_ip_source) {
        tracing::warn!("{w}");
    }
    state.limiter = Arc::new(RateLimiter::with_limits(
        PER_INSTALL_PER_HOUR,
        PER_IP_PER_HOUR,
        cfg.per_ip_creates_per_hour,
        cfg.global_creates_per_hour,
        REAP_PER_IP_PER_HOUR,
    ));
    state.reaper_mode = cfg.reaper_mode;
    state.reaper_token = cfg.reaper_token.as_deref().map(Arc::from);
    if cfg.agent_evidence_token_ignored {
        tracing::warn!("AGENT_EVIDENCE_TOKEN is retired and ignored: evidence is read with a run token");
    }
    if cfg.github_issues_token_ignored {
        tracing::warn!("GITHUB_ISSUES_TOKEN is ignored; replaced by the GitHub App settings");
    }
    state.agent_ledger_token = cfg.agent_ledger_token.as_deref().map(Arc::from);
    state.oidc = Some(Arc::new(OidcVerifier::new(
        Arc::new(HttpJwks::new()?),
        OidcPolicy::new(&cfg.oidc_audience, &cfg.github_repository_id, &cfg.github_repo),
    )));
    match &cfg.fuelix_api_key {
        Some(key) => {
            let proxy = LlmProxy::new(key.clone(), cfg.fuelix_base_url.clone(), cfg.agent_prices.clone())?;
            state.llm = Some(Arc::new(proxy));
        }
        None => tracing::info!("FUELIX_API_KEY is unset: /api/agent/llm/* answers 404"),
    }
    state.agent_min_consent_version = cfg.agent_min_consent_version;
    state.github_repo = cfg.github_repo.clone();
    state.triage_min_installs = cfg.triage_min_installs;
    state.triage_min_reports = cfg.triage_min_reports;
    state.dashboard_base = cfg.dashboard_base.clone();
    if let (Some(app_id), Some(installation_id), Some(key)) =
        (cfg.github_app_id, cfg.github_app_installation_id, &cfg.github_app_private_key)
    {
        let gh = GitHubIssues::new(GITHUB_API, app_id, installation_id, key, cfg.github_repo.as_str())?;
        state.issues = Some(Arc::new(gh));
    }
    state.agent_monthly_cap_usd = cfg.agent_monthly_cap_usd;
    state.dashboard = Arc::new(dashboard(&cfg)?);
    match cfg.reaper_mode {
        ReaperMode::Internal => {
            reaper::spawn(state.clone(), Duration::from_secs(3600));
        }
        ReaperMode::External => tracing::info!("reaper runs on POST /internal/reap"),
    }

    let addr = SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, cfg.port));
    let listener = cliplite_diagnostics_api::dual_stack_listener(addr).with_context(|| format!("bind {addr}"))?;
    tracing::info!(%addr, "listening");
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown())
        .await
        .context("serve")
}

/// Dashboard settings; the built app is served from `DASHBOARD_DIR` (default
/// `dashboard/dist`) when it contains an `index.html`.
fn dashboard(cfg: &Config) -> anyhow::Result<Dashboard> {
    let dir = std::path::PathBuf::from(&cfg.dashboard_dir);
    let static_dir = if dir.join("index.html").is_file() {
        Some(dir)
    } else {
        tracing::warn!(dir = %dir.display(), "dashboard not built: pages answer 503 (the API still works)");
        None
    };
    if cfg.dashboard_github_user_ids.is_empty() {
        tracing::warn!("DASHBOARD_GITHUB_USER_IDS is empty: nobody can sign in to the dashboard");
    }
    Ok(Dashboard {
        session_key: Arc::new(cfg.session_key.as_bytes().to_vec()),
        allowlist: cfg.dashboard_github_user_ids.clone(),
        github: Arc::new(HttpGitHub::new(&cfg.github_client_id, &cfg.github_client_secret)?),
        github_client_id: cfg.github_client_id.clone(),
        public_base_url: cfg.public_base_url.clone(),
        static_dir,
    })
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
