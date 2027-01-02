//! Data pribadi pada pesanan: dikosongkan setelah masa simpan atau saat akunnya dihapus.
//! Nominal, kode, dan tanggalnya tetap untuk pembukuan.

use shared::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::reminders::forget_customer_tx;

const PERSONAL_DAYS: i32 = 365;
/// Laporan kerusakan yang sudah dijawab tidak menahan hapus akun selamanya.
const SETTLED_DAMAGE_DAYS: i32 = 30;
const REMOVED: &str = "[dihapus]";

const CLEAR_PERSONAL: &str = "UPDATE orders_dispatch.orders SET
         contact_name = $1, address_line = $1, address_note = NULL, access_note = NULL,
         notes = NULL, location = NULL, mitra_location = NULL, mitra_located_at = NULL,
         arrived_lat = NULL, arrived_lng = NULL, intake_json = '[]', customer_check_json = '{}',
         recipient_relation = NULL, impostor_note = NULL,
         dest_address_line = CASE WHEN dest_address_line IS NULL THEN NULL ELSE $1 END,
         dest_address_note = NULL, dest_location = NULL,
         items_json = (SELECT COALESCE(jsonb_agg(item - 'intake'), '[]')
                       FROM jsonb_array_elements(items_json) item)
     WHERE status IN ('COMPLETED', 'CANCELLED', 'EXPIRED') AND address_line <> $1";

pub async fn clear_old_orders(pool: &PgPool) -> AppResult<u64> {
    let result = sqlx::query(&format!(
        "{CLEAR_PERSONAL}
         AND COALESCE(paid_at, cancelled_at, updated_at) < NOW() - make_interval(days => $2)"
    ))
    .bind(REMOVED)
    .bind(PERSONAL_DAYS)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub async fn clear_customer_orders(pool: &PgPool, customer_id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(&format!("{CLEAR_PERSONAL} AND customer_id = $2"))
        .bind(REMOVED)
        .bind(customer_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE orders_dispatch.order_ratings SET comment = NULL
         WHERE order_id IN (SELECT id FROM orders_dispatch.orders WHERE customer_id = $1)",
    )
    .bind(customer_id)
    .execute(&mut *tx)
    .await?;
    forget_customer_tx(&mut tx, customer_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Mitra boleh menghapus akun bila tidak ada pekerjaan, garansi, atau laporan yang menunggunya.
pub async fn ensure_partner_may_leave(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    let has_job: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM orders_dispatch.orders
                        WHERE mitra_id = $1 AND status NOT IN ('COMPLETED', 'CANCELLED', 'EXPIRED'))",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    if has_job {
        return Err(AppError::Conflict(
            "Masih ada pekerjaan aktif. Selesaikan atau lepas dulu, lalu hapus akun.".to_owned(),
        ));
    }
    let has_claim: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM orders_dispatch.warranty_claims
                        WHERE mitra_id = $1 AND status NOT IN ('RESOLVED', 'REJECTED'))
             OR EXISTS (SELECT 1 FROM orders_dispatch.damage_reports
                        WHERE mitra_id = $1
                          AND (status IN ('OPEN', 'ESCALATED')
                               OR (status IN ('ACCEPTED', 'DISPUTED')
                                   AND responded_at > NOW() - make_interval(days => $2))))",
    )
    .bind(mitra_id)
    .bind(SETTLED_DAMAGE_DAYS)
    .fetch_one(pool)
    .await?;
    if has_claim {
        return Err(AppError::Conflict(
            "Masih ada laporan kerusakan atau garansi yang belum selesai. Selesaikan dulu, lalu hapus akun."
                .to_owned(),
        ));
    }
    Ok(())
}
