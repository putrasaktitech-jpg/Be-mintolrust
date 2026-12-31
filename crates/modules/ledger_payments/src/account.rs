use shared::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::wallet_repo;

/// Fungsi publik lintas-modul: menolak bila masih ada uang pelanggan ini yang belum selesai.
/// Dipanggil sebelum akun dihapus, karena sesudahnya tidak ada lagi yang bisa menagihnya.
pub async fn ensure_no_money_left(
    pool: &PgPool,
    account_id: Uuid,
    customer_order_ids: &[Uuid],
) -> AppResult<()> {
    let has_open_refund: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM ledger_payments.refunds WHERE status = 'OPEN' AND order_id = ANY($1)
         )",
    )
    .bind(customer_order_ids)
    .fetch_one(pool)
    .await?;
    if has_open_refund {
        return refuse(
            "Masih ada pengembalian uang yang diproses. Tunggu sampai masuk, lalu hapus akun.",
        );
    }

    if wallet_repo::has_live_hold(pool, account_id).await? {
        return refuse(
            "Masih ada uang pesanan yang ditahan. Tunggu pesanannya selesai, lalu hapus akun.",
        );
    }
    if wallet_repo::find_link(pool, account_id)
        .await?
        .is_some_and(|link| link.link_id.is_some())
    {
        return refuse("DOKU Wallet masih terhubung. Putuskan dulu, lalu hapus akun.");
    }
    Ok(())
}

fn refuse(message: &str) -> AppResult<()> {
    Err(AppError::Conflict(message.to_owned()))
}
