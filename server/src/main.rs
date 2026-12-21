use reelvault_server::{AppState, VERSION, build_app, config::Settings, db::LibraryLock};
use std::net::SocketAddr;
use tracing_subscriber::{EnvFilter, fmt};

#[tokio::main]
async fn main() {
    fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let settings = match Settings::load() {
        Ok(s) => s,
        Err(err) => {
            tracing::error!("{err}");
            std::process::exit(1);
        }
    };

    let _lock = match LibraryLock::acquire(&settings.data_dir) {
        Ok(lock) => lock,
        Err(err) => {
            tracing::error!("{err}");
            std::process::exit(1);
        }
    };

    let bind_addr = format!("{}:{}", settings.host, settings.port);
    let data_dir = settings.data_dir.clone();
    let local_no_auth = settings.local_no_auth;

    let state = match AppState::initialize(settings) {
        Ok(s) => s,
        Err(err) => {
            tracing::error!("{err}");
            std::process::exit(1);
        }
    };

    let app = build_app(state);
    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(err) => {
            tracing::error!("cannot bind {bind_addr}: {err}");
            std::process::exit(1);
        }
    };

    tracing::info!(
        "ReelVault (Rust) {VERSION} listening on http://{bind_addr}, data dir {}, local_no_auth={local_no_auth}",
        data_dir.display()
    );

    if let Err(err) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    {
        tracing::error!("server error: {err}");
        std::process::exit(1);
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutting down ReelVault");
}
