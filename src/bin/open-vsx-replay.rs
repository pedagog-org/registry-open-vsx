//! A fake Open VSX serving the recorded responses in `OPEN_VSX_FIXTURES`
//! (default `fixtures`) on `OPEN_VSX_REPLAY_LISTEN` (default `0.0.0.0:8080`).
//! With `--record`, asks open-vsx.org for what isn't recorded and records it.

use std::path::PathBuf;

use registry_open_vsx::replay::Replay;

fn main() {
    if let Err(why) = run() {
        eprintln!("open-vsx-replay: {why}");
        std::process::exit(1)
    }
}

fn run() -> Result<(), String> {
    let record = match std::env::args().nth(1).as_deref() {
        None => false,
        Some("--record") => true,
        Some(other) => {
            return Err(format!(
                "unknown argument {other:?}; the only one is --record"
            ));
        }
    };
    let fixtures = std::env::var_os("OPEN_VSX_FIXTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| "fixtures".into());
    let address = std::env::var("OPEN_VSX_REPLAY_LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let router = Replay::load(&fixtures, record)?.router();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("couldn't start: {e}"))?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(&address)
            .await
            .map_err(|e| format!("couldn't listen on {address}: {e}"))?;
        let local = listener
            .local_addr()
            .map_err(|e| format!("couldn't listen on {address}: {e}"))?;
        eprintln!(
            "open-vsx-replay: replaying {} on {local}",
            fixtures.display()
        );
        axum::serve(listener, router)
            .with_graceful_shutdown(stopped())
            .await
            .map_err(|e| format!("stopped: {e}"))
    })
}

/// Kubernetes stops a pod with SIGTERM, which PID 1 otherwise ignores.
async fn stopped() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
