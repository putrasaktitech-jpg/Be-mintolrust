//! Laporan kerusakan akibat pekerjaan: mitra menanggapi dulu, lalu tim Mintol memutuskan bila
//! pelanggan belum puas atau mitranya diam.

use chrono::{DateTime, Duration, Utc};
use partner::service_quality::{lift_damage_pause, pause_for_damage};
use serde::Serialize;
use serde_json::{Value, json};
use shared::{AppError, AppResult, Rupiah};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use trust_ops::{UploadPurpose, insert_admin_audit_log_tx, open_support_ticket_tx};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    customer::find_customer_order,
    notices::{tell_customer_tx, tell_partner_tx},
    partner_quality::refresh_quality,
    repo::{OrderRow, find_order_by_id},
    warranty::{decision_note, owned_photos},
};

const REPORT_DAYS: i64 = 3;
const RESPONSE_HOURS: i64 = 48;
const MAX_PHOTOS: usize = 4;
/// Ganti rugi yang ditanggung Mintol untuk satu laporan.
pub const DAMAGE_COVER_MAX_RP: i64 = 1_000_000;

#[derive(Debug, Clone, FromRow)]
pub struct DamageRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub reporter_id: Uuid,
    pub mitra_id: Uuid,
    /// `OPEN`, `ACCEPTED`, `DISPUTED`, `ESCALATED`, atau `RESOLVED`.
    pub status: String,
    pub description: String,
    pub photo_media_ids: Vec<Uuid>,
    pub partner_response: Option<String>,
    pub escalated_by: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl DamageRow {
    #[must_use]
    pub fn respond_deadline(&self) -> DateTime<Utc> {
        self.created_at + Duration::hours(RESPONSE_HOURS)
    }
}

pub(crate) const DAMAGE_COLUMNS: &str = "id, order_id, reporter_id, mitra_id, status, description,
    photo_media_ids, partner_response, escalated_by, created_at";

fn conflict(message: &str) -> AppError {
    AppError::Conflict(message.to_owned())
}

fn missing() -> AppError {
    AppError::NotFound("Laporan tidak ditemukan.".to_owned())
}

fn customer_data(order_id: Uuid) -> Value {
    json!({ "type": "order", "orderId": order_id })
}

fn partner_data(order_id: Uuid) -> Value {
    json!({ "type": "job", "orderId": order_id })
}

fn ensure_reportable(order: &OrderRow, now: DateTime<Utc>) -> AppResult<Uuid> {
    let has_started = matches!(
        order.status.as_str(),
        "IN_PROGRESS" | "AWAITING_PAYMENT" | "COMPLETED"
    );
    let Some(mitra_id) = order.mitra_id.filter(|_| has_started) else {
        return Err(conflict(
            "Laporan kerusakan bisa dibuat setelah partner mulai kerja.",
        ));
    };
    if order
        .paid_at
        .is_some_and(|paid| now - paid > Duration::days(REPORT_DAYS))
    {
        return Err(AppError::Conflict(format!(
            "Laporan kerusakan paling lambat {REPORT_DAYS} hari setelah pesanan selesai. Hubungi tim Mintol lewat Bantuan."
        )));
    }
    Ok(mitra_id)
}

pub async fn report_damage(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
    description: &str,
    photo_ids: &[Uuid],
) -> AppResult<DamageRow> {
    let order = find_customer_order(pool, customer_id, order_id).await?;
    let mitra_id = ensure_reportable(&order, Utc::now())?;
    let photos = owned_photos(pool, customer_id, photo_ids, UploadPurpose::Damage).await?;
    if photos.is_empty() || photos.len() > MAX_PHOTOS {
        return Err(AppError::Validation(format!(
            "Lampirkan 1–{MAX_PHOTOS} foto kerusakan."
        )));
    }
    let mut tx = pool.begin().await?;
    // Dua kiriman bersamaan tidak boleh menjadi dua laporan.
    sqlx::query("SELECT id FROM orders_dispatch.orders WHERE id = $1 FOR UPDATE")
        .bind(order_id)
        .execute(&mut *tx)
        .await?;
    let report: Option<DamageRow> = sqlx::query_as(&format!(
        "INSERT INTO orders_dispatch.damage_reports
             (order_id, reporter_id, mitra_id, description, photo_media_ids)
         SELECT $1, $2, $3, $4, $5
         WHERE NOT EXISTS (SELECT 1 FROM orders_dispatch.damage_reports
                           WHERE order_id = $1 AND status <> 'RESOLVED')
         RETURNING {DAMAGE_COLUMNS}"
    ))
    .bind(order_id)
    .bind(customer_id)
    .bind(mitra_id)
    .bind(description)
    .bind(&photos)
    .fetch_optional(&mut *tx)
    .await?;
    let report =
        report.ok_or_else(|| conflict("Laporan kerusakan untuk pesanan ini masih berjalan."))?;
    let body = format!(
        "Pelanggan {} melaporkan: {description}. Tanggapi dalam {RESPONSE_HOURS} jam.",
        order.code
    );
    let data = partner_data(order_id);
    tell_partner_tx(pool, &mut tx, mitra_id, "Laporan kerusakan", &body, data).await?;
    tx.commit().await?;
    // Laporannya sudah tersimpan; gangguan pada jeda jasa tidak boleh membatalkannya.
    if let Err(err) = pause_for_damage(pool, mitra_id, &order.service_code, description).await {
        tracing::error!(%mitra_id, error = %err, "jeda jasa karena kerusakan gagal");
    }
    Ok(report)
}

async fn find_report(pool: &PgPool, report_id: Uuid) -> AppResult<DamageRow> {
    let sql = format!("SELECT {DAMAGE_COLUMNS} FROM orders_dispatch.damage_reports WHERE id = $1");
    sqlx::query_as(&sql)
        .bind(report_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(missing)
}

async fn customer_report(pool: &PgPool, customer_id: Uuid, report_id: Uuid) -> AppResult<()> {
    let report = find_report(pool, report_id).await?;
    if report.reporter_id == customer_id {
        Ok(())
    } else {
        Err(missing())
    }
}

/// Menerima dengan rencana perbaikan, atau menolak dengan alasan.
pub async fn respond_to_damage(
    pool: &PgPool,
    mitra_id: Uuid,
    report_id: Uuid,
    is_accepted: bool,
    text: &str,
) -> AppResult<DamageRow> {
    let report = find_report(pool, report_id).await?;
    if report.mitra_id != mitra_id {
        return Err(missing());
    }
    let mut tx = pool.begin().await?;
    let updated: DamageRow = sqlx::query_as(&format!(
        "UPDATE orders_dispatch.damage_reports
         SET status = $2, partner_response = $3, responded_at = NOW()
         WHERE id = $1 AND status = 'OPEN' RETURNING {DAMAGE_COLUMNS}"
    ))
    .bind(report_id)
    .bind(if is_accepted { "ACCEPTED" } else { "DISPUTED" })
    .bind(text)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| conflict("Laporan ini sudah ditanggapi."))?;
    let title = if is_accepted {
        "Partner menerima laporan kerusakan"
    } else {
        "Partner menolak laporan kerusakan"
    };
    let data = customer_data(updated.order_id);
    tell_customer_tx(&mut tx, updated.reporter_id, title, text, data).await?;
    tx.commit().await?;
    Ok(updated)
}

pub async fn close_damage(
    pool: &PgPool,
    customer_id: Uuid,
    report_id: Uuid,
) -> AppResult<DamageRow> {
    customer_report(pool, customer_id, report_id).await?;
    let mut tx = pool.begin().await?;
    let closed: DamageRow = sqlx::query_as(&format!(
        "UPDATE orders_dispatch.damage_reports SET status = 'RESOLVED', resolved_at = NOW()
         WHERE id = $1 AND status IN ('ACCEPTED', 'DISPUTED') RETURNING {DAMAGE_COLUMNS}"
    ))
    .bind(report_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| conflict("Laporan ini belum bisa ditutup."))?;
    tell_partner_tx(
        pool,
        &mut tx,
        closed.mitra_id,
        "Laporan kerusakan selesai",
        "Pelanggan menyatakan masalahnya sudah beres.",
        partner_data(closed.order_id),
    )
    .await?;
    tx.commit().await?;
    Ok(closed)
}

pub async fn escalate_damage(
    pool: &PgPool,
    customer_id: Uuid,
    report_id: Uuid,
    note: Option<&str>,
) -> AppResult<DamageRow> {
    customer_report(pool, customer_id, report_id).await?;
    escalate(pool, report_id, "customer", &["ACCEPTED", "DISPUTED"], note)
        .await?
        .ok_or_else(|| conflict("Tunggu tanggapan partner dulu (paling lama 48 jam)."))
}

/// `None` bila statusnya sudah berubah.
async fn escalate(
    pool: &PgPool,
    report_id: Uuid,
    by: &str,
    from: &[&str],
    note: Option<&str>,
) -> AppResult<Option<DamageRow>> {
    let before = find_report(pool, report_id).await?;
    let order = find_order_by_id(pool, before.order_id)
        .await?
        .ok_or_else(missing)?;
    let mut tx = pool.begin().await?;
    let updated: Option<DamageRow> = sqlx::query_as(&format!(
        "UPDATE orders_dispatch.damage_reports
         SET status = 'ESCALATED', escalated_by = $2, escalated_at = NOW()
         WHERE id = $1 AND status = ANY($3) RETURNING {DAMAGE_COLUMNS}"
    ))
    .bind(report_id)
    .bind(by)
    .bind(from)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(report) = updated else {
        return Ok(None);
    };
    let mut message = format!("Laporan kerusakan {}: {}", order.code, report.description);
    match &report.partner_response {
        Some(text) => message.push_str(&format!("\nTanggapan partner: {text}")),
        None => message.push_str("\nPartner tidak menanggapi dalam 48 jam."),
    }
    if let Some(note) = note {
        message.push_str(&format!("\nCatatan pelanggan: {note}"));
    }
    open_support_ticket_tx(
        &mut tx,
        report.reporter_id,
        "customer",
        Some(order.id),
        "TEKNISI",
        &message,
    )
    .await?;
    tell_customer_tx(
        &mut tx,
        report.reporter_id,
        "Laporan diteruskan ke tim Mintol",
        "Tim Mintol akan menghubungi kamu lewat Bantuan.",
        customer_data(order.id),
    )
    .await?;
    tell_partner_tx(
        pool,
        &mut tx,
        report.mitra_id,
        "Laporan kerusakan diteruskan ke tim Mintol",
        "Tim Mintol akan memeriksa foto bukti dan tanggapan kamu.",
        partner_data(order.id),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(report))
}

/// Laporan yang didiamkan mitra 48 jam naik ke tim Mintol dan menurunkan skor mutunya.
pub async fn sweep_damage(pool: &PgPool) -> AppResult<usize> {
    let late: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM orders_dispatch.damage_reports
         WHERE status = 'OPEN' AND created_at <= NOW() - make_interval(hours => $1)",
    )
    .bind(RESPONSE_HOURS as i32)
    .fetch_all(pool)
    .await?;
    let mut count = 0;
    for id in late {
        if let Some(report) = escalate(pool, id, "timeout", &["OPEN"], None).await? {
            refresh_quality(pool, report.mitra_id).await?;
            count += 1;
        }
    }
    Ok(count)
}

/// Upah pesanan yang laporannya sedang diperiksa tim Mintol.
pub async fn held_wages(pool: &PgPool, mitra_id: Uuid) -> AppResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(SUM(o.mitra_share_rp), 0)::bigint FROM orders_dispatch.orders o
         WHERE o.mitra_id = $1 AND o.status = 'COMPLETED'
           AND EXISTS (SELECT 1 FROM orders_dispatch.damage_reports d
                       WHERE d.order_id = o.id AND d.status = 'ESCALATED')",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?)
}

#[derive(Debug, Serialize, FromRow, ToSchema)]
pub struct DamageReview {
    pub id: Uuid,
    pub order_id: Uuid,
    pub code: String,
    pub service_code: String,
    pub reporter_id: Uuid,
    pub mitra_id: Uuid,
    pub description: String,
    pub photo_media_ids: Vec<Uuid>,
    /// Foto sebelum dan sesudah kerja, sebagai pembanding.
    pub job_photo_media_ids: Vec<Uuid>,
    pub partner_response: Option<String>,
    pub escalated_by: Option<String>,
    pub escalated_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub async fn list_damage_reviews(pool: &PgPool) -> AppResult<Vec<DamageReview>> {
    let rows = sqlx::query_as(
        "SELECT d.id, d.order_id, o.code, o.service_code, d.reporter_id, d.mitra_id,
                d.description, d.photo_media_ids,
                ARRAY(SELECT p.media_id FROM orders_dispatch.order_photos p
                      WHERE p.order_id = o.id AND p.media_id IS NOT NULL
                      ORDER BY p.created_at) AS job_photo_media_ids,
                d.partner_response, d.escalated_by, d.escalated_at, d.created_at
         FROM orders_dispatch.damage_reports d JOIN orders_dispatch.orders o ON o.id = d.order_id
         WHERE d.status = 'ESCALATED' ORDER BY d.escalated_at LIMIT 200",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

const ONLY_ESCALATED: &str = "Hanya laporan yang sedang diperiksa tim Mintol yang bisa diputuskan.";

/// Tidak terbukti: ditutup tanpa ganti rugi dan tidak dihitung dalam mutu mitra.
pub async fn reject_damage(
    pool: &PgPool,
    admin_id: Uuid,
    report_id: Uuid,
    note: &str,
) -> AppResult<()> {
    let note = decision_note(note)?;
    let report = find_report(pool, report_id).await?;
    let order = find_order_by_id(pool, report.order_id)
        .await?
        .ok_or_else(missing)?;
    let mut tx = pool.begin().await?;
    let closed = sqlx::query(
        "UPDATE orders_dispatch.damage_reports
         SET status = 'RESOLVED', resolved_at = NOW(), rejected_at = NOW(), decision_note = $2
         WHERE id = $1 AND status = 'ESCALATED'",
    )
    .bind(report_id)
    .bind(note)
    .execute(&mut *tx)
    .await?;
    if closed.rows_affected() == 0 {
        return Err(conflict(ONLY_ESCALATED));
    }
    insert_admin_audit_log_tx(
        &mut tx,
        admin_id,
        "/admin/damage-reports/{id}/reject",
        report_id,
        &json!({ "note": note }),
    )
    .await?;
    let title = "Laporan kerusakan tidak terbukti";
    let body = format!("{note} Keberatan bisa disampaikan lewat Bantuan.");
    let data = customer_data(order.id);
    tell_customer_tx(&mut tx, report.reporter_id, title, &body, data).await?;
    let body = format!("{}: {note}", order.code);
    let data = partner_data(order.id);
    tell_partner_tx(pool, &mut tx, report.mitra_id, title, &body, data).await?;
    tx.commit().await?;

    let is_still_reported: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM orders_dispatch.damage_reports d
                        JOIN orders_dispatch.orders o ON o.id = d.order_id
                        WHERE d.mitra_id = $1 AND o.service_code = $2 AND d.rejected_at IS NULL
                          AND d.created_at > NOW() - INTERVAL '72 hours')",
    )
    .bind(report.mitra_id)
    .bind(&order.service_code)
    .fetch_one(pool)
    .await?;
    if !is_still_reported {
        lift_damage_pause(pool, report.mitra_id, &order.service_code).await?;
    }
    refresh_quality(pool, report.mitra_id).await?;
    Ok(())
}

/// Menutup laporan dengan ganti rugi. Pemanggil mencatat uangnya dalam transaksi yang sama.
pub async fn compensate_damage_tx(
    pool: &PgPool,
    tx: &mut Transaction<'_, Postgres>,
    report_id: Uuid,
    amount_rp: i64,
    note: &str,
) -> AppResult<OrderRow> {
    if !(1..=DAMAGE_COVER_MAX_RP).contains(&amount_rp) {
        return Err(AppError::Validation(format!(
            "Ganti rugi antara Rp 1 dan {}.",
            Rupiah(DAMAGE_COVER_MAX_RP)
        )));
    }
    let note = decision_note(note)?;
    let report = find_report(pool, report_id).await?;
    let order = find_order_by_id(pool, report.order_id)
        .await?
        .ok_or_else(missing)?;
    let closed = sqlx::query(
        "UPDATE orders_dispatch.damage_reports
         SET status = 'RESOLVED', resolved_at = NOW(), compensation_rp = $2, decision_note = $3
         WHERE id = $1 AND status = 'ESCALATED'",
    )
    .bind(report_id)
    .bind(amount_rp)
    .bind(note)
    .execute(&mut **tx)
    .await?;
    if closed.rows_affected() == 0 {
        return Err(conflict(ONLY_ESCALATED));
    }
    let body = format!(
        "{} disetujui. Tim Mintol menghubungimu lewat Bantuan untuk mengirim uangnya. {note}",
        Rupiah(amount_rp)
    );
    let data = customer_data(order.id);
    tell_customer_tx(tx, report.reporter_id, "Ganti rugi kerusakan", &body, data).await?;
    let body = format!(
        "{}: Mintol mengganti kerugian pelanggan. {note}",
        order.code
    );
    let title = "Laporan kerusakan diputuskan";
    let data = partner_data(order.id);
    tell_partner_tx(pool, tx, report.mitra_id, title, &body, data).await?;
    Ok(order)
}
