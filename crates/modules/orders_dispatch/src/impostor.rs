//! Pelanggan melaporkan bahwa yang datang bukan mitra di foto.

use chrono::{Duration, Utc};
use partner::offer_penalties::pause_for_impostor_report_tx;
use shared::{AppError, AppResult};
use sqlx::PgPool;
use trust_ops::open_support_ticket_tx;
use uuid::Uuid;

use crate::{
    customer::find_customer_order,
    repo::{self, CancelOrderUpdate},
};

/// Setelah selama ini bekerja, pelanggan sudah sempat mencocokkan wajahnya.
const AFTER_START_MINUTES: i64 = 10;
const ABUSE_WINDOW_DAYS: i32 = 90;
const ABUSE_REPORTS: i64 = 2;

/// Pesanan berhenti tanpa biaya; tawaran dan pencairan mitra ditahan sampai tim Mintol memeriksa.
pub async fn report_impostor(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
    note: Option<&str>,
) -> AppResult<()> {
    find_customer_order(pool, customer_id, order_id).await?;
    let mut tx = pool.begin().await?;
    let order = repo::lock_order_tx(&mut tx, order_id).await?;
    let Some(mitra_id) = order
        .mitra_id
        .filter(|_| matches!(order.status.as_str(), "ARRIVED" | "IN_PROGRESS"))
    else {
        return Err(AppError::Conflict(
            "Laporan identitas hanya bisa dikirim sejak mitra tiba sampai 10 menit setelah mulai kerja."
                .to_owned(),
        ));
    };
    let is_late = order.status == "IN_PROGRESS"
        && order
            .started_at
            .is_some_and(|at| Utc::now() - at > Duration::minutes(AFTER_START_MINUTES));
    if is_late {
        return Err(AppError::Conflict(
            "Batas waktu laporan \"orang lain\" sudah lewat (maksimal 10 menit setelah mulai kerja). Gunakan Bantuan keamanan bila butuh pertolongan."
                .to_owned(),
        ));
    }
    repo::cancel_order_tx(
        &mut tx,
        &CancelOrderUpdate {
            order_id,
            from_status: order.status,
            cancelled_by: repo::CANCELLED_BY_IMPOSTOR_REPORT.to_owned(),
            reason: Some(
                "Pelanggan melaporkan orang yang datang berbeda dari foto mitra".to_owned(),
            ),
            fee_rp: 0,
            waived: true,
            safety_compensation_rp: 0,
            safety_compensation_status: "NONE".to_owned(),
        },
    )
    .await?;
    sqlx::query(
        "UPDATE orders_dispatch.orders SET impostor_reported_at = NOW(), impostor_note = $2
         WHERE id = $1",
    )
    .bind(order_id)
    .bind(note)
    .execute(&mut *tx)
    .await?;
    pause_for_impostor_report_tx(&mut tx, mitra_id, order_id).await?;
    let mut message = format!("Yang datang bukan partner di foto ({}).", order.code);
    if let Some(note) = note {
        message.push_str(&format!("\nCatatan: {note}"));
    }
    open_support_ticket_tx(
        &mut tx,
        customer_id,
        "customer",
        Some(order_id),
        "KEAMANAN",
        &message,
    )
    .await?;
    let reports: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.orders
         WHERE customer_id = $1 AND impostor_reported_at > NOW() - make_interval(days => $2)",
    )
    .bind(customer_id)
    .bind(ABUSE_WINDOW_DAYS)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::error!(%order_id, %mitra_id, "laporan yang datang orang lain, perlu ditinjau segera");
    if reports >= ABUSE_REPORTS {
        tracing::warn!(%customer_id, reports, "pelanggan berulang kali melaporkan identitas mitra");
    }
    Ok(())
}
