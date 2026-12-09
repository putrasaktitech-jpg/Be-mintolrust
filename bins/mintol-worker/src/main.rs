use shared::{AppConfig, AppError, init_tracing};

#[tokio::main]
async fn main() -> Result<(), AppError> {
    let config = AppConfig::from_env()?;
    init_tracing(config.app_env);

    tracing::info!(
        env = config.app_env.as_str(),
        "mintol-worker berjalan (menunggu antrean outbox & priority jobs)"
    );

    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::error!(error = %err, "gagal mendengarkan sinyal Ctrl+C");
    }

    tracing::info!("sinyal shutdown diterima, menghentikan mintol-worker dengan aman");
    Ok(())
}
