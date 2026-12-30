use tokio::signal::unix::{SignalKind, signal};

/// Menunggu Ctrl+C atau `SIGTERM` (dikirim Docker/systemd saat deploy) agar proses berhenti rapi.
pub async fn shutdown_signal() {
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        }
        Err(err) => {
            tracing::error!(error = %err, "gagal mendengarkan SIGTERM");
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    tracing::info!("sinyal shutdown diterima");
}
