//! Klaim garansi: pelanggan melapor, mitra menjadwalkan dan memperbaiki, tim Mintol memutuskan
//! bila keduanya tidak sepakat atau ada yang diam.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use trust_ops::{UploadPurpose, insert_admin_audit_log_tx, require_owned_upload};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    customer::find_customer_order,
    details::{CLAIM_COLUMNS, WarrantyClaimRow},
    notices::{tell_customer_tx, tell_partner_tx},
    repo::find_order_by_id,
    schedule::{day_text, ensure_visit_bookable, local_time, moment_text},
    state_machine::VisitSlot,
};

/// Batas mitra menjadwalkan, dan batas pelanggan menjawab setelah diperbaiki.
pub const ANSWER_HOURS: i64 = 48;
const MAX_PHOTOS: usize = 3;
const MAX_RESULT_PHOTOS: usize = 4;
const LIST_LIMIT: i64 = 100;
const STILL_RUNNING: &str = "Klaim garansi pesanan ini masih diproses.";

fn conflict(message: &str) -> AppError {
    AppError::Conflict(message.to_owned())
}

fn missing() -> AppError {
    AppError::NotFound("Klaim tidak ditemukan.".to_owned())
}

/// Membuang foto kembar dan memastikan semuanya milik akun ini.
pub(crate) async fn owned_photos(
    pool: &PgPool,
    account_id: Uuid,
    ids: &[Uuid],
    purpose: UploadPurpose,
) -> AppResult<Vec<Uuid>> {
    let mut unique = Vec::new();
    for id in ids {
        if !unique.contains(id) {
            require_owned_upload(pool, account_id, *id, purpose, None).await?;
            unique.push(*id);
        }
    }
    Ok(unique)
}

fn order_data(order_id: Uuid) -> Value {
    json!({ "type": "order", "orderId": order_id, "warranty": "1" })
}

#[derive(Debug, Clone)]
pub struct NewClaim {
    pub description: String,
    pub photo_ids: Vec<Uuid>,
    pub preferred_slots: Vec<VisitSlot>,
}

pub async fn submit_claim(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
    input: &NewClaim,
) -> AppResult<WarrantyClaimRow> {
    let order = find_customer_order(pool, customer_id, order_id).await?;
    let Some(mitra_id) = order.mitra_id.filter(|_| order.status == "COMPLETED") else {
        return Err(conflict(
            "Garansi hanya untuk pesanan yang sudah selesai dan lunas.",
        ));
    };
    match order.warranty_until {
        None => return Err(conflict("Jasa ini tidak bergaransi.")),
        Some(until) if until < Utc::now() => {
            return Err(conflict("Masa garansi pesanan ini sudah habis."));
        }
        Some(_) => {}
    }
    let description = input.description.trim();
    if !(10..=500).contains(&description.chars().count()) {
        return Err(AppError::Validation(
            "Ceritakan masalahnya (10–500 karakter).".to_owned(),
        ));
    }
    let photos = owned_photos(pool, customer_id, &input.photo_ids, UploadPurpose::Warranty).await?;
    if photos.len() > MAX_PHOTOS {
        return Err(AppError::Validation(format!("Maksimal {MAX_PHOTOS} foto.")));
    }
    let mut slots: Vec<&str> = input.preferred_slots.iter().map(|s| s.as_str()).collect();
    slots.sort_unstable();
    slots.dedup();

    let mut tx = pool.begin().await?;
    // Dua kiriman bersamaan tidak boleh menjadi dua klaim.
    sqlx::query("SELECT id FROM orders_dispatch.orders WHERE id = $1 FOR UPDATE")
        .bind(order_id)
        .execute(&mut *tx)
        .await?;
    let claim: Option<WarrantyClaimRow> = sqlx::query_as(&format!(
        "INSERT INTO orders_dispatch.warranty_claims
             (order_id, mitra_id, status, description, photo_media_ids, preferred_slots)
         SELECT $1, $2, 'OPEN', $3, $4, $5
         WHERE NOT EXISTS (SELECT 1 FROM orders_dispatch.warranty_claims
                           WHERE order_id = $1 AND status IN ('OPEN', 'SCHEDULED', 'ESCALATED'))
         RETURNING {CLAIM_COLUMNS}"
    ))
    .bind(order_id)
    .bind(mitra_id)
    .bind(description)
    .bind(&photos)
    .bind(&slots)
    .fetch_optional(&mut *tx)
    .await?;
    let claim = claim.ok_or_else(|| conflict(STILL_RUNNING))?;
    tell_partner_tx(
        pool,
        &mut tx,
        mitra_id,
        "Klaim garansi baru",
        &format!("{} ({}): {description}", order.contact_name, order.code),
        json!({ "type": "warranty" }),
    )
    .await?;
    tx.commit().await?;
    Ok(claim)
}

async fn find_claim(pool: &PgPool, claim_id: Uuid) -> AppResult<Option<WarrantyClaimRow>> {
    let sql = format!("SELECT {CLAIM_COLUMNS} FROM orders_dispatch.warranty_claims WHERE id = $1");
    Ok(sqlx::query_as(&sql)
        .bind(claim_id)
        .fetch_optional(pool)
        .await?)
}

async fn customer_claim(
    pool: &PgPool,
    customer_id: Uuid,
    claim_id: Uuid,
) -> AppResult<WarrantyClaimRow> {
    let claim = find_claim(pool, claim_id).await?.ok_or_else(missing)?;
    let order = find_order_by_id(pool, claim.order_id).await?;
    if order.is_some_and(|o| o.customer_id == customer_id) {
        Ok(claim)
    } else {
        Err(missing())
    }
}

async fn partner_claim(
    pool: &PgPool,
    mitra_id: Uuid,
    claim_id: Uuid,
) -> AppResult<WarrantyClaimRow> {
    find_claim(pool, claim_id)
        .await?
        .filter(|claim| claim.mitra_id == mitra_id)
        .ok_or_else(missing)
}

async fn escalate(pool: &PgPool, claim_id: Uuid, reason: &str) -> AppResult<WarrantyClaimRow> {
    let sql = format!(
        "UPDATE orders_dispatch.warranty_claims
         SET status = 'ESCALATED', escalation_reason = $2, escalated_at = NOW()
         WHERE id = $1 RETURNING {CLAIM_COLUMNS}"
    );
    Ok(sqlx::query_as(&sql)
        .bind(claim_id)
        .bind(reason)
        .fetch_one(pool)
        .await?)
}

pub async fn confirm_claim(
    pool: &PgPool,
    customer_id: Uuid,
    claim_id: Uuid,
) -> AppResult<WarrantyClaimRow> {
    customer_claim(pool, customer_id, claim_id).await?;
    let sql = format!(
        "UPDATE orders_dispatch.warranty_claims
         SET customer_confirmed_at = COALESCE(customer_confirmed_at, NOW())
         WHERE id = $1 AND status = 'RESOLVED' RETURNING {CLAIM_COLUMNS}"
    );
    sqlx::query_as(&sql)
        .bind(claim_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| conflict("Klaim belum ditandai selesai partner."))
}

/// Belum puas setelah kunjungan, atau mitranya tidak datang.
pub async fn escalate_as_customer(
    pool: &PgPool,
    customer_id: Uuid,
    claim_id: Uuid,
    reason: &str,
) -> AppResult<WarrantyClaimRow> {
    let claim = customer_claim(pool, customer_id, claim_id).await?;
    if claim.status == "ESCALATED" {
        return Ok(claim);
    }
    escalate(pool, claim_id, &format!("Pelanggan: {reason}")).await
}

/// Di luar garansi menurut mitra: yang memutuskan tetap tim Mintol.
pub async fn escalate_as_partner(
    pool: &PgPool,
    mitra_id: Uuid,
    claim_id: Uuid,
    reason: &str,
) -> AppResult<WarrantyClaimRow> {
    let claim = partner_claim(pool, mitra_id, claim_id).await?;
    if !claim.is_open() {
        return Err(conflict("Klaim sudah selesai."));
    }
    escalate(pool, claim_id, &format!("Partner: {reason}")).await
}

pub async fn list_partner_claims(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<Vec<WarrantyClaimRow>> {
    let sql = format!(
        "SELECT {CLAIM_COLUMNS} FROM orders_dispatch.warranty_claims
         WHERE mitra_id = $1 AND status IN ('OPEN', 'SCHEDULED', 'ESCALATED')
         ORDER BY created_at"
    );
    Ok(sqlx::query_as(&sql).bind(mitra_id).fetch_all(pool).await?)
}

pub async fn schedule_claim(
    pool: &PgPool,
    mitra_id: Uuid,
    claim_id: Uuid,
    visit_date: NaiveDate,
    slot: VisitSlot,
) -> AppResult<WarrantyClaimRow> {
    let claim = partner_claim(pool, mitra_id, claim_id).await?;
    if !claim.is_open() {
        return Err(conflict("Klaim sudah selesai."));
    }
    let order = find_order_by_id(pool, claim.order_id)
        .await?
        .ok_or_else(missing)?;
    ensure_visit_bookable(visit_date, slot, &order.district_code, Utc::now())?;
    let card = partner::list_partner_cards(pool, &[mitra_id]).await?.pop();
    let name = card.map_or_else(String::new, |c| c.name);
    let first_name = name.split_whitespace().next().unwrap_or("Partner");

    let mut tx = pool.begin().await?;
    let sql = format!(
        "UPDATE orders_dispatch.warranty_claims
         SET status = 'SCHEDULED', visit_date = $2, visit_slot = $3, scheduled_at = NOW()
         WHERE id = $1 AND status IN ('OPEN', 'SCHEDULED', 'ESCALATED')
         RETURNING {CLAIM_COLUMNS}"
    );
    let updated: WarrantyClaimRow = sqlx::query_as(&sql)
        .bind(claim_id)
        .bind(visit_date)
        .bind(slot.as_str())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| conflict("Klaim sudah selesai."))?;
    let body = format!(
        "{first_name} datang {}, {}. Gratis.",
        day_text(visit_date),
        slot.window()
    );
    tell_customer_tx(
        &mut tx,
        order.customer_id,
        "Kunjungan garansi dijadwalkan",
        &body,
        order_data(order.id),
    )
    .await?;
    tx.commit().await?;
    Ok(updated)
}

pub async fn resolve_claim(
    pool: &PgPool,
    account_id: Uuid,
    mitra_id: Uuid,
    claim_id: Uuid,
    note: &str,
    photo_ids: &[Uuid],
) -> AppResult<WarrantyClaimRow> {
    let claim = partner_claim(pool, mitra_id, claim_id).await?;
    let not_scheduled = || conflict("Jadwalkan kunjungan dulu sebelum menandai selesai.");
    let visit_date = claim
        .visit_date
        .filter(|_| claim.status == "SCHEDULED")
        .ok_or_else(not_scheduled)?;
    let order = find_order_by_id(pool, claim.order_id)
        .await?
        .ok_or_else(missing)?;
    let now = Utc::now();
    if local_time(now, &order.district_code)?.0 < visit_date {
        return Err(AppError::Conflict(format!(
            "Tandai selesai pada hari kunjungan ({}).",
            day_text(visit_date)
        )));
    }
    let photos = owned_photos(pool, account_id, photo_ids, UploadPurpose::Warranty).await?;
    if photos.is_empty() || photos.len() > MAX_RESULT_PHOTOS {
        return Err(AppError::Validation(format!(
            "Lampirkan 1–{MAX_RESULT_PHOTOS} foto hasilnya."
        )));
    }
    let mut tx = pool.begin().await?;
    let sql = format!(
        "UPDATE orders_dispatch.warranty_claims
         SET status = 'RESOLVED', resolved_at = NOW(), mitra_note = $2,
             resolve_photo_media_ids = $3, customer_confirmed_at = NULL
         WHERE id = $1 AND status = 'SCHEDULED' RETURNING {CLAIM_COLUMNS}"
    );
    let updated: WarrantyClaimRow = sqlx::query_as(&sql)
        .bind(claim_id)
        .bind(note)
        .bind(&photos)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(not_scheduled)?;
    let deadline = moment_text(now + Duration::hours(ANSWER_HOURS), &order.district_code)?;
    tell_customer_tx(
        &mut tx,
        order.customer_id,
        "Masalahnya sudah beres?",
        &format!("Cek hasilnya lalu konfirmasi. Tanpa jawaban, dianggap beres {deadline}."),
        order_data(order.id),
    )
    .await?;
    tx.commit().await?;
    Ok(updated)
}

/// Klaim yang masih berjalan, untuk tim Mintol.
#[derive(Debug, Serialize, FromRow, ToSchema)]
pub struct ClaimReview {
    pub id: Uuid,
    pub order_id: Uuid,
    pub code: String,
    pub contact_name: String,
    pub area_label: String,
    pub mitra_id: Uuid,
    pub status: String,
    pub description: String,
    pub escalation_reason: Option<String>,
    pub mitra_note: Option<String>,
    pub photo_media_ids: Vec<Uuid>,
    pub resolve_photo_media_ids: Vec<Uuid>,
    pub visit_date: Option<NaiveDate>,
    pub visit_slot: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub async fn list_claim_reviews(pool: &PgPool) -> AppResult<Vec<ClaimReview>> {
    let rows = sqlx::query_as(
        "SELECT c.id, c.order_id, o.code, o.contact_name, o.area_label, c.mitra_id, c.status,
                c.description, c.escalation_reason, c.mitra_note, c.photo_media_ids,
                c.resolve_photo_media_ids, c.visit_date, c.visit_slot, c.created_at
         FROM orders_dispatch.warranty_claims c JOIN orders_dispatch.orders o ON o.id = c.order_id
         WHERE c.status IN ('OPEN', 'SCHEDULED', 'ESCALATED')
         ORDER BY c.status = 'ESCALATED' DESC, c.created_at LIMIT $1",
    )
    .bind(LIST_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Keputusan tim Mintol final, jadi tidak menunggu jawaban pelanggan lagi.
pub async fn settle_claim(
    pool: &PgPool,
    admin_id: Uuid,
    claim_id: Uuid,
    note: &str,
) -> AppResult<()> {
    let note = decision_note(note)?;
    let claim = find_claim(pool, claim_id).await?.ok_or_else(missing)?;
    let order = find_order_by_id(pool, claim.order_id)
        .await?
        .ok_or_else(missing)?;
    let mut tx = pool.begin().await?;
    let settled = sqlx::query(
        "UPDATE orders_dispatch.warranty_claims
         SET status = 'RESOLVED', resolved_at = NOW(), customer_confirmed_at = NOW(),
             mitra_note = $2
         WHERE id = $1 AND status <> 'RESOLVED'",
    )
    .bind(claim_id)
    .bind(note)
    .execute(&mut *tx)
    .await?;
    if settled.rows_affected() == 0 {
        return Err(conflict("Klaim sudah selesai."));
    }
    insert_admin_audit_log_tx(
        &mut tx,
        admin_id,
        "/admin/warranty/{id}/resolve",
        claim_id,
        &json!({ "note": note }),
    )
    .await?;
    tell_customer_tx(
        &mut tx,
        order.customer_id,
        "Klaim garansi diputuskan",
        note,
        order_data(order.id),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) fn decision_note(note: &str) -> AppResult<&str> {
    let note = note.trim();
    if (10..=300).contains(&note.chars().count()) {
        Ok(note)
    } else {
        Err(AppError::Validation(
            "Tulis alasan keputusannya (10–300 karakter).".to_owned(),
        ))
    }
}

/// Klaim yang didiamkan mitra naik ke tim Mintol; hasil yang didiamkan pelanggan dianggap beres.
pub async fn sweep_claims(pool: &PgPool) -> AppResult<u64> {
    let late = sqlx::query(
        "UPDATE orders_dispatch.warranty_claims
         SET status = 'ESCALATED', escalated_at = NOW(),
             escalation_reason = 'Partner belum menjadwalkan dalam 48 jam'
         WHERE status = 'OPEN' AND created_at <= NOW() - make_interval(hours => $1)",
    )
    .bind(ANSWER_HOURS as i32)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE orders_dispatch.warranty_claims SET customer_confirmed_at = NOW()
         WHERE status = 'RESOLVED' AND customer_confirmed_at IS NULL
           AND resolved_at <= NOW() - make_interval(hours => $1)",
    )
    .bind(ANSWER_HOURS as i32)
    .execute(pool)
    .await?;
    Ok(late.rows_affected())
}
