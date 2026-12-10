use serde_json::Value;
use shared::AppResult;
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
        "SELECT id, owner_account_id, purpose, r2_bucket, r2_key, content_type, size_bytes, status
         FROM trust_ops.media_objects
         WHERE id = $1",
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

/// Menulis event ke tabel `trust_ops.outbox_events` di dalam transaksi DB pemanggil
/// agar perubahan state bisnis dan antrean worker bersifat atomik (Transactional Outbox).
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
