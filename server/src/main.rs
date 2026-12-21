use reelvault_server::{
    AppState, VERSION, backup, build_app, config::Settings, db::LibraryLock,
    maintenance::spawn_maintenance,
};
use std::{net::SocketAddr, path::PathBuf};
use tracing_subscriber::{EnvFilter, fmt};

fn maybe_run_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("backup") {
        return None;
    }
    let sub = args.get(2).map(String::as_str).unwrap_or("");
    let get_flag = |flag: &str| -> Option<String> {
        args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
    };
    let has_flag = |flag: &str| args.iter().any(|a| a == flag);

    match sub {
        "export" => {
            let mut settings = Settings::load().unwrap_or_default();
            if let Some(d) = get_flag("--data-dir") {
                settings.data_dir = PathBuf::from(d);
            }
            let out = get_flag("--output").map(PathBuf::from);
            match backup::create_backup(&settings, out, "cli") {
                Ok(p) => {
                    println!("{}", p.display());
                    Some(0)
                }
                Err(e) => {
                    eprintln!("backup export failed: {e}");
                    Some(1)
                }
            }
        }
        "restore" => {
            let Some(archive) = get_flag("--archive") else {
                eprintln!(
                    "usage: reelvault backup restore --archive <zip> --data-dir <dir> [--replace]"
                );
                return Some(2);
            };
            let data_dir = get_flag("--data-dir")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Settings::load()
                        .map(|s| s.data_dir)
                        .unwrap_or_else(|_| PathBuf::from("./data"))
                });
            match backup::restore_backup(&PathBuf::from(archive), &data_dir, has_flag("--replace"))
            {
                Ok(cfg) => {
                    println!("restored successfully; config written to {}", cfg.display());
                    Some(0)
                }
                Err(e) => {
                    eprintln!("backup restore failed: {e}");
                    Some(1)
                }
            }
        }
        _ => {
            eprintln!("usage: reelvault backup <export|restore> ...");
            Some(2)
        }
    }
}

#[tokio::main]
async fn main() {
    if let Some(code) = maybe_run_cli() {
        std::process::exit(code);
    }

    fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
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

    let ffmpeg_bin = state.settings.read().expect("settings lock").ffmpeg.clone();
    let caps = reelvault_server::media::ffmpeg::detect_capabilities(&ffmpeg_bin).await;
    state.jobs.encoding.update_compiled(&caps.encoders);
    *state.jobs.capabilities.write().expect("caps lock") = caps;
    let verify_enc = state.jobs.encoding.clone();
    let verify_task = tokio::spawn(async move {
        verify_enc.verify_available(ffmpeg_bin).await;
    });

    let jobs_handle = state.jobs.spawn_dispatcher();
    let watcher = state.importer.spawn_watcher();
    let maint = spawn_maintenance(state.db.clone(), state.settings.clone());

    let app = build_app(state.clone());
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

    state.jobs.stop();
    jobs_handle.abort();
    verify_task.abort();
    watcher.abort();
    maint.abort();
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
