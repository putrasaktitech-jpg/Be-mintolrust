use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct MediaObjectRow {
    pub id: Uuid,
    pub owner_account_id: Uuid,
    pub purpose: String,
    pub r2_bucket: String,
    pub r2_key: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub status: String,
    pub live_capture: bool,
    pub capture_order_id: Option<Uuid>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RemoteConfigRow {
    pub key: String,
    pub value_json: Value,
}

pub async fn insert_media_object(
    pool: &PgPool,
    owner_account_id: Uuid,
    purpose: &str,
    r2_bucket: &str,
    r2_key: &str,
    content_type: &str,
    size_bytes: i64,
) -> AppResult<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO trust_ops.media_objects
            (owner_account_id, purpose, r2_bucket, r2_key, content_type, size_bytes, status)
         VALUES ($1, $2, $3, $4, $5, $6, 'PENDING_UPLOAD')
         RETURNING id",
    )
    .bind(owner_account_id)
    .bind(purpose)
    .bind(r2_bucket)
    .bind(r2_key)
    .bind(content_type)
    .bind(size_bytes)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn find_media_object(pool: &PgPool, media_id: Uuid) -> AppResult<Option<MediaObjectRow>> {
    let row = sqlx::query_as::<_, MediaObjectRow>(
        "SELECT id, owner_account_id, purpose, r2_bucket, r2_key, content_type, size_bytes, status,
                live_capture, capture_order_id
         FROM trust_ops.media_objects
         WHERE id = $1 AND status <> 'DELETING'",
    )
    .bind(media_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn mark_media_ready(pool: &PgPool, media_id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE trust_ops.media_objects SET status = 'READY' WHERE id = $1")
        .bind(media_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list_remote_configs(pool: &PgPool) -> AppResult<Vec<RemoteConfigRow>> {
    let rows = sqlx::query_as::<_, RemoteConfigRow>(
        "SELECT key, value_json FROM trust_ops.remote_configs ORDER BY key ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone, FromRow)]
pub struct OutboxEventRow {
    pub id: Uuid,
    pub topic: String,
    pub priority: String,
    pub payload_json: Value,
    pub attempts: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct DiagnosisSessionRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub engine: String,
    pub entries_json: Value,
    pub recommended_service: Option<String>,
    pub ai_turns: i32,
    pub prefill_json: Value,
}

/// Menulis event ke tabel `trust_ops.outbox_events` di dalam transaksi DB pemanggil
/// agar perubahan state bisnis dan antrean worker bersifat atomik (Transactional Outbox).
pub const ACCOUNT_NOTICE: &str = "ACCOUNT_NOTICE";

/// Kabar untuk satu akun yang kata-katanya sudah jadi.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountNotice {
    pub account_id: Uuid,
    /// `customer` atau `mitra`.
    pub audience: String,
    pub title: String,
    pub body: String,
    /// Jenis notifikasi di kotak masuk, mis. `ACCOUNT`.
    pub kind: String,
    /// Dibaca aplikasi untuk membuka layar yang tepat.
    pub data: Value,
}

/// Dikirim worker setelah transaksinya tersimpan.
pub async fn insert_account_notice_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    notice: &AccountNotice,
) -> AppResult<()> {
    let payload = serde_json::to_value(notice)
        .map_err(|err| AppError::Internal(format!("Kabar akun tidak bisa disimpan: {err}")))?;
    insert_outbox_event_tx(tx, ACCOUNT_NOTICE, "HIGH", &payload).await?;
    Ok(())
}

pub async fn insert_outbox_event_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    topic: &str,
    priority: &str,
    payload_json: &Value,
) -> AppResult<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO trust_ops.outbox_events (topic, priority, payload_json, status)
         VALUES ($1, $2, $3, 'PENDING')
         RETURNING id",
    )
    .bind(topic)
    .bind(priority)
    .bind(payload_json)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

/// Mencatat tindakan admin yang menyentuh uang, atomik dengan perubahan datanya.
pub async fn insert_admin_audit_log_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor_id: Uuid,
    action: &str,
    target_id: Uuid,
    payload_json: &Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO trust_ops.admin_audit_logs (actor_id, method, path, target_id, payload_json)
         VALUES ($1, 'POST', $2, $3, $4)",
    )
    .bind(actor_id)
    .bind(action)
    .bind(target_id.to_string())
    .bind(payload_json)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Mengembalikan event yang tersangkut `PROCESSING` karena worker mati di tengah jalan.
pub async fn requeue_stuck_outbox_events(pool: &PgPool) -> AppResult<u64> {
    let res = sqlx::query(
        "UPDATE trust_ops.outbox_events
         SET status = CASE WHEN attempts >= 5 THEN 'DEAD' ELSE 'PENDING' END, updated_at = NOW()
         WHERE status = 'PROCESSING' AND updated_at < NOW() - INTERVAL '10 minutes'",
    )
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// Mengambil 1 job paling prioritas (`CRITICAL > HIGH > NORMAL > LOW`) dengan `SKIP LOCKED`.
pub async fn claim_next_outbox_event(pool: &PgPool) -> AppResult<Option<OutboxEventRow>> {
    let mut tx = pool.begin().await?;

    let row = sqlx::query_as::<_, OutboxEventRow>(
        "SELECT id, topic, priority, payload_json, attempts
         FROM trust_ops.outbox_events
         WHERE status = 'PENDING' AND next_run_at <= NOW()
         ORDER BY CASE priority
             WHEN 'CRITICAL' THEN 1
             WHEN 'HIGH' THEN 2
             WHEN 'NORMAL' THEN 3
             ELSE 4
         END ASC, created_at ASC
         LIMIT 1
         FOR UPDATE SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(ref ev) = row {
        sqlx::query(
            "UPDATE trust_ops.outbox_events
             SET status = 'PROCESSING', attempts = attempts + 1, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(ev.id)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(row)
}

pub async fn mark_outbox_done(pool: &PgPool, event_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE trust_ops.outbox_events
         SET status = 'DONE', updated_at = NOW()
         WHERE id = $1",
    )
    .bind(event_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn schedule_outbox_retry(
    pool: &PgPool,
    event_id: Uuid,
    current_attempts: i32,
    err_msg: &str,
) -> AppResult<()> {
    if current_attempts >= 5 {
        sqlx::query(
            "UPDATE trust_ops.outbox_events
             SET status = 'DEAD', last_error = $2, updated_at = NOW()
             WHERE id = $1",
        )
        .bind(event_id)
        .bind(err_msg)
        .execute(pool)
        .await?;
    } else {
        let backoff_secs = i64::from(current_attempts.max(1)) * 15;
        sqlx::query(
            "UPDATE trust_ops.outbox_events
             SET status = 'PENDING',
                 last_error = $2,
                 next_run_at = NOW() + ($3 * INTERVAL '1 second'),
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(event_id)
        .bind(err_msg)
        .bind(backoff_secs)
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub async fn find_diagnosis_session(
    pool: &PgPool,
    session_id: Uuid,
    account_id: Uuid,
) -> AppResult<Option<DiagnosisSessionRow>> {
    let row = sqlx::query_as::<_, DiagnosisSessionRow>(
        "SELECT id, account_id, engine, entries_json, recommended_service, ai_turns, prefill_json
         FROM trust_ops.diagnosis_sessions
         WHERE id = $1 AND account_id = $2",
    )
    .bind(session_id)
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn create_diagnosis_session(
    pool: &PgPool,
    account_id: Uuid,
    engine: &str,
    entries_json: &Value,
    recommended_service: Option<&str>,
    ai_turns: i32,
    prefill_json: &Value,
) -> AppResult<DiagnosisSessionRow> {
    let row = sqlx::query_as::<_, DiagnosisSessionRow>(
        "INSERT INTO trust_ops.diagnosis_sessions (
            account_id, engine, entries_json, recommended_service, ai_turns, prefill_json
         )
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, account_id, engine, entries_json, recommended_service, ai_turns, prefill_json",
    )
    .bind(account_id)
    .bind(engine)
    .bind(entries_json)
    .bind(recommended_service)
    .bind(ai_turns)
    .bind(prefill_json)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn update_diagnosis_session(
    pool: &PgPool,
    session_id: Uuid,
    engine: &str,
    entries_json: &Value,
    recommended_service: Option<&str>,
    ai_turns: i32,
    prefill_json: &Value,
) -> AppResult<DiagnosisSessionRow> {
    let row = sqlx::query_as::<_, DiagnosisSessionRow>(
        "UPDATE trust_ops.diagnosis_sessions
         SET engine = $2,
             entries_json = $3,
             recommended_service = $4,
             ai_turns = $5,
             prefill_json = $6,
             updated_at = NOW()
         WHERE id = $1
         RETURNING id, account_id, engine, entries_json, recommended_service, ai_turns, prefill_json",
    )
    .bind(session_id)
    .bind(engine)
    .bind(entries_json)
    .bind(recommended_service)
    .bind(ai_turns)
    .bind(prefill_json)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn open_support_ticket_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: Uuid,
    audience: &str,
    order_id: Option<Uuid>,
    category: &str,
    subject: &str,
) -> AppResult<Uuid> {
    let id = sqlx::query_scalar(
        "INSERT INTO trust_ops.support_tickets (account_id, order_id, category, subject, audience)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(account_id)
    .bind(order_id)
    .bind(category)
    .bind(subject)
    .bind(audience)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}
