//! Mitra yang disimpan pelanggan.

use shared::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::repo::{self, MitraRow};

const MAX_FAVORITES: i64 = 20;

/// Mitra aktif yang boleh dilihat pelanggan.
pub async fn find_public_mitra(pool: &PgPool, mitra_id: Uuid) -> AppResult<MitraRow> {
    repo::find_mitra_by_id(pool, mitra_id)
        .await?
        .filter(|m| m.status == "ACTIVE")
        .ok_or_else(|| AppError::NotFound("Partner tidak ditemukan.".to_owned()))
}

/// Terbaru di atas; mitra nonaktif tidak ditampilkan.
pub async fn list_favorites(pool: &PgPool, account_id: Uuid) -> AppResult<Vec<Uuid>> {
    let ids = sqlx::query_scalar(
        "SELECT f.mitra_id FROM partner.customer_favorites f
         JOIN partner.mitras m ON m.id = f.mitra_id
         WHERE f.account_id = $1 AND m.status = 'ACTIVE' ORDER BY f.created_at DESC",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

pub async fn add_favorite(pool: &PgPool, account_id: Uuid, mitra_id: Uuid) -> AppResult<()> {
    let mitra = find_public_mitra(pool, mitra_id).await?;
    if mitra.account_id == Some(account_id) {
        return Err(AppError::Validation(
            "Tidak bisa memfavoritkan diri sendiri.".to_owned(),
        ));
    }
    let others: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM partner.customer_favorites WHERE account_id = $1 AND mitra_id <> $2",
    )
    .bind(account_id)
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    if others >= MAX_FAVORITES {
        return Err(AppError::Conflict(format!(
            "Maksimal {MAX_FAVORITES} partner favorit."
        )));
    }
    sqlx::query(
        "INSERT INTO partner.customer_favorites (account_id, mitra_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(account_id)
    .bind(mitra_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_favorite(pool: &PgPool, account_id: Uuid, mitra_id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM partner.customer_favorites WHERE account_id = $1 AND mitra_id = $2")
        .bind(account_id)
        .bind(mitra_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Dipanggil saat pelanggan menghapus akunnya.
pub async fn forget_customer(pool: &PgPool, account_id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM partner.customer_favorites WHERE account_id = $1")
        .bind(account_id)
        .execute(pool)
        .await?;
    Ok(())
}
