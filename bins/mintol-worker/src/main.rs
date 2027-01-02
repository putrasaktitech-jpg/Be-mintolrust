use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use adapters::{
    AiVisionProvider, GeminiFlashLiteClient, LocalMockObjectStorage, ObjectStorage,
    R2ObjectStorage, ResilientAiProvider, build_payment_provider, push_provider_from_env,
};
use chrono::Utc;
use identity::purge_expired_otps_and_sessions;
use ledger_payments::{LedgerService, WalletService, wallet::return_wallet_orders_to_checkout};
use orders_dispatch::{
    damage::sweep_damage, plans::sweep_plans, reminders::sweep_reminders,
    retention::clear_old_orders, set_order_photo_ai_verdict, sweep_searching_orders,
    warranty::sweep_claims, watch::sweep_running_orders,
};
use partner::{
    retention::{clear_idle_locations, take_expired_documents},
    skills::{list_expired_videos, mark_video_purged},
};
use realtime_comms::{RealtimeHub, RealtimeService, retention::purge_old_chats};
use shared::{AppConfig, AppError, AppResult, init_tracing, shutdown_signal};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use trust_ops::{
    WorkerDeps, delete_upload, process_next_outbox_event, requeue_stuck_outbox_events,
    retention::{purge_old_diagnoses, purge_removed_uploads, remove_uploads},
};

const HOURLY: Duration = Duration::from_secs(60 * 60);
const RECONCILE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Mitra menunggu uang tertahan sebelum berangkat, jadi lebih sering dari tugas uang lain.
const WALLET_EVERY: Duration = Duration::from_secs(10);

static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

fn build_ai_provider() -> Arc<dyn AiVisionProvider> {
    let gemini = std::env::var("GEMINI_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .and_then(|key| GeminiFlashLiteClient::new(key).ok());
    Arc::new(ResilientAiProvider::new(gemini))
}

/// Kabar juga disiarkan ke layar yang sedang terbuka lewat Redis.
async fn build_notifier(config: &AppConfig, pool: &PgPool) -> Result<RealtimeService, AppError> {
    let url = config.redis_url.as_deref().ok_or_else(|| {
        AppError::Internal(
            "REDIS_URL wajib dikonfigurasi untuk menjalankan mintol-worker.".to_owned(),
        )
    })?;
    let broken =
        |err: redis::RedisError| AppError::Internal(format!("mintol-worker gagal ke Redis: {err}"));
    let client = redis::Client::open(url).map_err(broken)?;
    let connection = redis::aio::ConnectionManager::new(client.clone())
        .await
        .map_err(broken)?;
    Ok(RealtimeService {
        pool: pool.clone(),
        hub: RealtimeHub::new(client, connection),
        push: push_provider_from_env()?,
    })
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

/// Tugas uang: mengejar notifikasi DOKU yang hilang, memastikan hasil transfer mitra,
/// membukukan kompensasi, dan rekonsiliasi harian.
async fn run_finance_tasks(ledger: &LedgerService) {
    match ledger.poll_open_invoices().await {
        Ok(applied) if applied > 0 => {
            tracing::warn!(
                applied,
                "pembayaran dibukukan lewat polling, notifikasi DOKU tidak sampai"
            );
        }
        Ok(_) => {}
        Err(err) => tracing::error!(error = %err, "polling tagihan DOKU gagal"),
    }
    if let Err(err) = ledger.poll_sent_payouts().await {
        tracing::error!(error = %err, "cek status pencairan mitra gagal");
    }
    if let Err(err) = ledger.post_approved_compensations().await {
        tracing::error!(error = %err, "pembukuan kompensasi keselamatan gagal");
    }
}

async fn run_reconciliation(ledger: &LedgerService) {
    match ledger.run_daily_reconciliation().await {
        Ok(report) if report.healthy => tracing::info!("rekonsiliasi harian sehat"),
        Ok(report) => {
            tracing::error!(report = ?report, "rekonsiliasi harian menemukan masalah, perlu dicek");
        }
        Err(err) => tracing::error!(error = %err, "rekonsiliasi harian gagal dijalankan"),
    }
}

/// Pengingat servis dan langganan rutin; cukup sejam sekali.
async fn run_hourly_tasks(pool: &PgPool) {
    match sweep_plans(pool, Utc::now()).await {
        Ok(created) if created > 0 => tracing::info!(created, "pesanan langganan rutin dibuat"),
        Ok(_) => {}
        Err(err) => tracing::error!(error = %err, "langganan rutin gagal diperiksa"),
    }
    match sweep_reminders(pool, Utc::now()).await {
        Ok(sent) if sent > 0 => tracing::info!(sent, "pengingat servis dikirim"),
        Ok(_) => {}
        Err(err) => tracing::error!(error = %err, "pengingat servis gagal"),
    }
}

/// Masa simpan yang dijanjikan di Kebijakan Privasi.
async fn purge_old_personal_data(pool: &PgPool, storage: &dyn ObjectStorage) -> AppResult<()> {
    let chats = purge_old_chats(pool).await?;
    let diagnoses = purge_old_diagnoses(pool).await?
        + catalog_pricing::diagnosis::purge_old_chats(pool).await?;
    let orders = clear_old_orders(pool).await?;
    clear_idle_locations(pool).await?;
    remove_uploads(pool, &take_expired_documents(pool).await?).await?;
    let files = purge_removed_uploads(pool, storage).await?;
    if chats + diagnoses + orders + files > 0 {
        tracing::info!(
            chats,
            diagnoses,
            orders,
            files,
            "data yang masa simpannya habis dihapus"
        );
    }
    Ok(())
}

/// Video keahlian tanpa pernyataan sah dihapus setelah masa simpannya.
async fn purge_expired_videos(pool: &PgPool, storage: &dyn ObjectStorage) -> AppResult<()> {
    for (video_id, media_id) in list_expired_videos(pool, 50).await? {
        delete_upload(pool, storage, media_id).await?;
        mark_video_purged(pool, video_id).await?;
    }
    Ok(())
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

    let notifier = build_notifier(&config, &pool).await?;
    let push = notifier.push.provider_name();
    let deps = WorkerDeps {
        pool: pool.clone(),
        ai: build_ai_provider(),
        notifier: Arc::new(notifier),
        storage: build_object_storage(&config),
        media_bucket: config.r2_bucket_media.clone(),
    };

    tracing::info!(
        env = config.app_env.as_str(),
        ai = deps.ai.provider_name(),
        push,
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

    let ledger = LedgerService {
        pool: pool.clone(),
        payment: build_payment_provider(&config)?,
    };
    let wallet = WalletService::from_config(&ledger, config.doku.as_ref())?;
    if wallet.is_none() {
        let returned = return_wallet_orders_to_checkout(&pool).await?;
        if returned > 0 {
            tracing::warn!(
                returned,
                "DOKU Wallet mati, pesanan dikembalikan ke QRIS/VA"
            );
        }
    }
    let wallet_task = tokio::spawn(async move {
        let Some(wallet) = wallet else { return };
        loop {
            if let Err(err) = wallet.run_sweep().await {
                tracing::error!(error = %err, "putaran DOKU Wallet gagal");
            }
            tokio::time::sleep(WALLET_EVERY).await;
        }
    });

    let finance_task = tokio::spawn(async move {
        let mut last_reconciled: Option<Instant> = None;
        loop {
            run_finance_tasks(&ledger).await;
            if last_reconciled.is_none_or(|at| at.elapsed() >= RECONCILE_EVERY) {
                run_reconciliation(&ledger).await;
                last_reconciled = Some(Instant::now());
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });

    let sweeper_pool = pool.clone();
    let sweeper_storage = build_object_storage(&config);
    let sweeper_task = tokio::spawn(async move {
        let mut last_hourly: Option<Instant> = None;
        loop {
            if last_hourly.is_none_or(|at| at.elapsed() >= HOURLY) {
                run_hourly_tasks(&sweeper_pool).await;
                last_hourly = Some(Instant::now());
            }
            match sweep_searching_orders(&sweeper_pool).await {
                Ok(report) if report.expired + report.needs_slot + report.offered > 0 => {
                    tracing::info!(?report, "putaran pencarian mitra selesai");
                }
                Err(err) => tracing::warn!(error = %err, "putaran pencarian mitra gagal"),
                _ => {}
            }
            if let Err(err) = sweep_running_orders(&sweeper_pool).await {
                tracing::warn!(error = %err, "pemeriksaan pesanan berjalan gagal");
            }
            if let Err(err) = sweep_claims(&sweeper_pool).await {
                tracing::warn!(error = %err, "pemeriksaan klaim garansi gagal");
            }
            if let Err(err) = sweep_damage(&sweeper_pool).await {
                tracing::warn!(error = %err, "pemeriksaan laporan kerusakan gagal");
            }
            if let Err(err) = requeue_stuck_outbox_events(&sweeper_pool).await {
                tracing::warn!(error = %err, "pemulihan outbox macet gagal");
            }

            if let Err(err) = purge_expired_otps_and_sessions(&sweeper_pool).await {
                tracing::warn!(error = %err, "cron retensi UU PDP gagal");
            }
            if let Err(err) = purge_old_personal_data(&sweeper_pool, sweeper_storage.as_ref()).await
            {
                tracing::warn!(error = %err, "penghapusan data lama gagal");
            }
            if let Err(err) = purge_expired_videos(&sweeper_pool, sweeper_storage.as_ref()).await {
                tracing::warn!(error = %err, "penghapusan video kedaluwarsa gagal");
            }

            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });

    shutdown_signal().await;
    tracing::info!("menghentikan mintol-worker dengan aman");
    finance_task.abort();
    wallet_task.abort();
    outbox_task.abort();
    sweeper_task.abort();
    Ok(())
}
