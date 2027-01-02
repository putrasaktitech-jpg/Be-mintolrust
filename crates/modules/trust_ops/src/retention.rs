//! Penghapusan berkas dan catatan `trust_ops` yang masa simpannya habis.

use adapters::ObjectStorage;
use shared::AppResult;
use sqlx::PgPool;
use uuid::Uuid;

use crate::uploads::delete_upload;

const ASSISTANT_DAYS: i32 = 90;
const PURGE_BATCH: i64 = 50;

/// Berkas langsung tidak bisa dibuka lagi; isinya dihapus `mintol-worker` sampai berhasil.
pub async fn remove_uploads(pool: &PgPool, media_ids: &[Uuid]) -> AppResult<()> {
    sqlx::query("UPDATE trust_ops.media_objects SET status = 'DELETING' WHERE id = ANY($1)")
        .bind(media_ids)
        .execute(pool)
        .await?;
    Ok(())
}

/// Semua data akun ini di `trust_ops`, kecuali berkas yang masih harus disimpan sebagai bukti.
pub async fn remove_account_data(
    pool: &PgPool,
    account_id: Uuid,
    kept_media: &[Uuid],
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    for statement in [
        "DELETE FROM trust_ops.support_messages WHERE ticket_id IN
             (SELECT id FROM trust_ops.support_tickets WHERE account_id = $1)",
        "DELETE FROM trust_ops.support_tickets WHERE account_id = $1",
        "DELETE FROM trust_ops.diagnosis_sessions WHERE account_id = $1",
        "DELETE FROM trust_ops.capture_tokens WHERE account_id = $1",
    ] {
        sqlx::query(statement)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE trust_ops.media_objects SET status = 'DELETING'
         WHERE owner_account_id = $1 AND id <> ALL($2)",
    )
    .bind(account_id)
    .bind(kept_media)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Satu berkas yang gagal dihapus tidak menahan yang lain; dicoba lagi di putaran berikutnya.
pub async fn purge_removed_uploads(pool: &PgPool, storage: &dyn ObjectStorage) -> AppResult<u64> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM trust_ops.media_objects WHERE status = 'DELETING'
         ORDER BY random() LIMIT $1",
    )
    .bind(PURGE_BATCH)
    .fetch_all(pool)
    .await?;
    let mut purged = 0;
    for id in ids {
        match delete_upload(pool, storage, id).await {
            Ok(()) => purged += 1,
            Err(err) => {
                tracing::error!(media_id = %id, error = %err, "berkas gagal dihapus dari penyimpanan");
            }
        }
    }
    Ok(purged)
}

pub async fn purge_old_diagnoses(pool: &PgPool) -> AppResult<u64> {
    let result = sqlx::query(
        "DELETE FROM trust_ops.diagnosis_sessions
         WHERE updated_at < NOW() - make_interval(days => $1)",
    )
    .bind(ASSISTANT_DAYS)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}
