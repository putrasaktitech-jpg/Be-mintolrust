use std::{sync::Arc, time::Duration};

use adapters::{
    AiVisionProvider, FcmPushProvider, GeminiFlashLiteClient, LocalMockObjectStorage,
    LogPushProvider, ObjectStorage, PushProvider, R2ObjectStorage, ResilientAiProvider,
};
use identity::purge_expired_otps_and_sessions;
use orders_dispatch::{expire_stale_searching_orders, set_order_photo_ai_verdict};
use shared::{AppConfig, AppError, init_tracing};
use sqlx::{migrate::Migrator, postgres::PgPoolOptions};
use trust_ops::{WorkerDeps, process_next_outbox_event};

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

fn build_ai_provider() -> Arc<dyn AiVisionProvider> {
    let gemini = std::env::var("GEMINI_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .and_then(|key| GeminiFlashLiteClient::new(key).ok());
    Arc::new(ResilientAiProvider::new(gemini))
}

fn build_push_provider() -> Arc<dyn PushProvider> {
    match (
        std::env::var("FCM_ENDPOINT").ok().filter(|v| !v.is_empty()),
        std::env::var("FCM_AUTH_TOKEN")
            .ok()
            .filter(|v| !v.is_empty()),
    ) {
        (Some(endpoint), Some(token)) => match FcmPushProvider::new(endpoint, token) {
            Ok(client) => Arc::new(client),
            Err(_) => Arc::new(LogPushProvider),
        },
        _ => Arc::new(LogPushProvider),
    }
}

fn build_object_storage(config: &AppConfig) -> Arc<dyn ObjectStorage> {
    match (
        &config.r2_endpoint,
        &config.r2_access_key_id,
        &config.r2_secret_access_key,
    ) {
        (Some(ep), Some(ak), Some(sk)) => Arc::new(R2ObjectStorage::new(ep, ak, sk)),
        _ => Arc::new(LocalMockObjectStorage),
    }
}

#[tokio::main]
async fn main() -> Result<(), AppError> {
    let config = AppConfig::from_env()?;
    init_tracing(config.app_env);

    let db_url = config.database_url.as_deref().ok_or_else(|| {
        AppError::Internal(
            "DATABASE_URL wajib dikonfigurasi untuk menjalankan mintol-worker.".to_owned(),
        )
    })?;

    let pool = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(5))
        .connect(db_url)
        .await
        .map_err(|e| {
            AppError::Internal(format!("mintol-worker gagal terhubung ke Postgres: {e}"))
        })?;

    MIGRATOR.run(&pool).await.map_err(|e| {
        AppError::Internal(format!("mintol-worker gagal memverifikasi migrasi: {e}"))
    })?;

    let deps = WorkerDeps {
        pool: pool.clone(),
        ai: build_ai_provider(),
        push: build_push_provider(),
        storage: build_object_storage(&config),
        media_bucket: config.r2_bucket_media.clone(),
    };

    tracing::info!(
        env = config.app_env.as_str(),
        ai = deps.ai.provider_name(),
        push = deps.push.provider_name(),
        "mintol-worker aktif memproses antrean prioritas & sweeper"
    );

    let outbox_task = tokio::spawn(async move {
        loop {
            match process_next_outbox_event(&deps).await {
                Ok(Some(outcome)) => {
                    if let Some(v) = outcome.ai_verdict
                        && let Err(err) =
                            set_order_photo_ai_verdict(&deps.pool, v.order_id, &v.kind, &v.verdict)
                                .await
                    {
                        tracing::warn!(error = %err, order_id = %v.order_id, "gagal menyimpan ai_verdict foto order");
                    }
                    continue;
                }
                Ok(None) => tokio::time::sleep(Duration::from_millis(500)).await,
                Err(err) => {
                    tracing::error!(error = %err, "kesalahan memproses outbox_events");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    });

    let sweeper_pool = pool.clone();
    let sweeper_task = tokio::spawn(async move {
        loop {
            match expire_stale_searching_orders(&sweeper_pool).await {
                Ok(cnt) if cnt > 0 => {
                    tracing::info!(
                        expired = cnt,
                        "order SEARCHING kedaluwarsa ditandai EXPIRED"
                    );
                }
                Err(err) => tracing::warn!(error = %err, "sweeper kedaluwarsa order gagal"),
                _ => {}
            }

            if let Err(err) = purge_expired_otps_and_sessions(&sweeper_pool).await {
                tracing::warn!(error = %err, "cron retensi UU PDP gagal");
            }

            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });

    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::error!(error = %err, "gagal mendengarkan sinyal Ctrl+C");
    }

    tracing::info!("sinyal shutdown diterima, menghentikan mintol-worker dengan aman");
    outbox_task.abort();
    sweeper_task.abort();
    Ok(())
}
