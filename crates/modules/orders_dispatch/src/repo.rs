use std::collections::HashMap;

use catalog_pricing::rewards::{PaidOrder, reward_paid_order_tx};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use shared::{AppError, AppResult, LatLng};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    groups::lock_group_tx,
    pool::WAIT_PAYMENT_HOURS,
    state_machine::{MAX_EXTRAS_PER_ORDER, compute_totals_after_extra},
};

#[derive(Debug, Clone, Default, FromRow)]
pub struct OrderRow {
    pub id: Uuid,
    pub code: String,
    pub customer_id: Uuid,
    pub mitra_id: Option<Uuid>,
    pub preferred_mitra_id: Option<Uuid>,
    pub service_code: String,
    pub variant_code: String,
    pub units: i32,
    pub price_per_unit_rp: i64,
    pub items_json: Value,
    pub status: String,
    pub subtotal_rp: i64,
    pub app_fee_rp: i64,
    pub partner_commission_rp: i64,
    /// Satu-satunya potongan pesanan ini; asalnya di `discount_kind`.
    pub promo_discount_rp: i64,
    pub discount_kind: Option<String>,
    pub discount_label: Option<String>,
    pub top_rated_first: bool,
    pub group_id: Option<Uuid>,
    pub stop_sequence: Option<i32>,
    pub delegate_code_to_host: bool,
    pub extras_total_rp: i64,
    pub locked_total_rp: i64,
    pub mitra_share_rp: i64,
    pub cancellation_fee_rp: i64,
    pub cancellation_fee_paid_rp: i64,
    pub cancellation_fee_waived: bool,
    pub safety_compensation_rp: i64,
    pub safety_compensation_status: String,
    pub tip_rp: i64,
    pub tip_paid_at: Option<DateTime<Utc>>,
    pub start_code_4digit: String,
    pub district_code: String,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub rescheduled_at: Option<DateTime<Utc>>,
    pub search_expires_at: DateTime<Utc>,
    pub partner_gender: Option<String>,
    pub warranty_until: Option<DateTime<Utc>>,
    pub assigned_at: Option<DateTime<Utc>>,
    pub departed_at: Option<DateTime<Utc>>,
    pub arrived_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub work_done_at: Option<DateTime<Utc>>,
    pub paid_at: Option<DateTime<Utc>>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub cancelled_by: Option<String>,
    pub cancel_reason: Option<String>,
    /// Bayar dari DOKU Wallet: `NONE`, `WAITING`, `HELD`, `SHORT`, `FAILED`, atau `DONE`.
    pub wallet_status: String,
    /// Belum perlu dicoba lagi ke DOKU sebelum waktu ini.
    pub wallet_next_at: Option<DateTime<Utc>>,
    pub contact_name: String,
    pub address_line: String,
    pub address_note: Option<String>,
    pub access_note: Option<String>,
    pub area_label: String,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub dest_address_line: Option<String>,
    pub dest_address_note: Option<String>,
    pub dest_area_label: Option<String>,
    pub dest_lat: Option<f64>,
    pub dest_lng: Option<f64>,
    pub notes: Option<String>,
    pub intake_json: Value,
    pub payment_method: Option<String>,
    /// Tidak ada mitra di jam yang dipilih; pelanggan diminta memilih jam lain.
    pub needs_slot_at: Option<DateTime<Utc>>,
    pub customer_confirmed_done_at: Option<DateTime<Utc>>,
    pub customer_check_json: Option<Value>,
    pub payment_nudged_at: Option<DateTime<Utc>>,
    pub mitra_lat: Option<f64>,
    pub mitra_lng: Option<f64>,
    pub mitra_located_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrderOfferRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub mitra_id: Uuid,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub is_preferred: bool,
    pub created_at: DateTime<Utc>,
}

const OFFER_COLUMNS: &str = "id, order_id, mitra_id, status, expires_at, is_preferred, created_at";

pub struct NewOffer {
    pub mitra_id: Uuid,
    pub expires_at: DateTime<Utc>,
    pub is_preferred: bool,
    pub no_penalty: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrderExtraRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub description: String,
    pub amount_rp: i64,
    pub photo_r2_key: Option<String>,
    pub photo_media_id: Option<Uuid>,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrderPhotoRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub kind: String,
    pub slot: String,
    pub r2_key: String,
    pub media_id: Option<Uuid>,
    pub ai_verdict: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Default)]
pub struct NewOrderInsert {
    pub id: Uuid,
    pub code: String,
    pub customer_id: Uuid,
    pub preferred_mitra_id: Option<Uuid>,
    pub service_code: String,
    pub variant_code: String,
    pub units: i32,
    pub price_per_unit_rp: i64,
    pub items_json: Value,
    pub subtotal_rp: i64,
    pub app_fee_rp: i64,
    pub partner_commission_rp: i64,
    /// Satu-satunya potongan pesanan ini; asalnya di `discount_kind`.
    pub promo_discount_rp: i64,
    pub discount_kind: Option<String>,
    pub discount_label: Option<String>,
    pub top_rated_first: bool,
    pub group_id: Option<Uuid>,
    pub stop_sequence: Option<i32>,
    pub delegate_code_to_host: bool,
    pub locked_total_rp: i64,
    pub mitra_share_rp: i64,
    pub start_code_4digit: String,
    pub district_code: String,
    pub location: Option<LatLng>,
    pub contact_name: String,
    pub address_line: String,
    pub address_note: Option<String>,
    pub access_note: Option<String>,
    pub area_label: String,
    pub notes: Option<String>,
    pub payment_method: Option<String>,
    pub dest_address_line: Option<String>,
    pub dest_address_note: Option<String>,
    pub dest_district_code: Option<String>,
    pub dest_area_label: Option<String>,
    pub dest_location: Option<LatLng>,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub search_expires_at: DateTime<Utc>,
    pub partner_gender: Option<String>,
    pub recipient_relation: Option<String>,
    pub intake_json: Value,
}

pub(crate) const ORDER_COLUMNS: &str = "
           id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
           units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
           partner_commission_rp, promo_discount_rp, discount_kind, discount_label,
           top_rated_first, group_id, stop_sequence, delegate_code_to_host, extras_total_rp, locked_total_rp,
           mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
           safety_compensation_rp, safety_compensation_status, tip_rp, tip_paid_at, start_code_4digit, district_code,
           visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
           warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
           paid_at, cancelled_at, cancelled_by, cancel_reason, wallet_status, wallet_next_at,
           contact_name, address_line, address_note, access_note, area_label,
           ST_Y(location::geometry) AS lat, ST_X(location::geometry) AS lng,
           dest_address_line, dest_address_note, dest_area_label,
           ST_Y(dest_location::geometry) AS dest_lat, ST_X(dest_location::geometry) AS dest_lng,
           notes, intake_json, payment_method, needs_slot_at, customer_confirmed_done_at,
           customer_check_json, payment_nudged_at,
           ST_Y(mitra_location::geometry) AS mitra_lat,
           ST_X(mitra_location::geometry) AS mitra_lng, mitra_located_at,
           created_at, updated_at";

/// Mengantrekan pembuatan/pembatalan order dari pelanggan yang sama agar batasan
/// (tunggakan, jumlah order aktif, jatah bebas denda) tidak bisa diakali request bersamaan.
pub async fn lock_customer_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('order-customer:' || $1, 0))")
        .bind(customer_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn lock_order_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
) -> AppResult<OrderRow> {
    let sql =
        format!("SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders WHERE id = $1 FOR UPDATE");
    sqlx::query_as::<_, OrderRow>(&sql)
        .bind(order_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| AppError::NotFound("Pesanan tidak ditemukan.".to_owned()))
}

#[derive(Debug, Clone, FromRow)]
pub struct ActiveOrderRow {
    pub code: String,
    pub status: String,
    pub service_code: String,
    pub address_line: String,
    pub district_code: String,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
}

pub async fn list_active_orders_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
) -> AppResult<Vec<ActiveOrderRow>> {
    let rows = sqlx::query_as(
        "SELECT code, status, service_code, address_line, district_code, visit_date, visit_slot
         FROM orders_dispatch.orders
         WHERE customer_id = $1 AND status NOT IN ('COMPLETED', 'CANCELLED', 'EXPIRED')",
    )
    .bind(customer_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows)
}

pub async fn has_running_order(pool: &PgPool, customer_id: Uuid) -> AppResult<bool> {
    let running = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM orders_dispatch.orders
             WHERE customer_id = $1
               AND status NOT IN ('COMPLETED', 'CANCELLED', 'EXPIRED')
         )",
    )
    .bind(customer_id)
    .fetch_one(pool)
    .await?;
    Ok(running)
}

pub async fn list_customer_order_ids(pool: &PgPool, customer_id: Uuid) -> AppResult<Vec<Uuid>> {
    let ids = sqlx::query_scalar("SELECT id FROM orders_dispatch.orders WHERE customer_id = $1")
        .bind(customer_id)
        .fetch_all(pool)
        .await?;
    Ok(ids)
}

/// Kompensasi keselamatan mitra dalam 30 hari terakhir (untuk menentukan perlu ditinjau admin).
pub async fn count_recent_safety_cancels_tx(
    tx: &mut Transaction<'_, Postgres>,
    mitra_id: Uuid,
) -> AppResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND cancelled_by = 'MITRA_SAFETY'
           AND safety_compensation_rp > 0
           AND cancelled_at > NOW() - INTERVAL '30 days'",
    )
    .bind(mitra_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(count)
}

pub async fn lock_mitra_tx(tx: &mut Transaction<'_, Postgres>, mitra_id: Uuid) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('order-mitra:' || $1, 0))")
        .bind(mitra_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn has_unpaid_cancellation_fee_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
) -> AppResult<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM orders_dispatch.orders
            WHERE customer_id = $1
              AND cancellation_fee_waived = FALSE
              AND cancellation_fee_rp > cancellation_fee_paid_rp
        )",
    )
    .bind(customer_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(exists)
}

/// Pembebasan biaya batal pertama hanya sekali per pelanggan. Batal demi keselamatan mitra juga
/// menandai `cancellation_fee_waived`, tetapi bukan pembebasan yang dipakai pelanggan.
pub async fn cancel_waiver_available_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
) -> AppResult<bool> {
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM orders_dispatch.orders
            WHERE customer_id = $1 AND cancellation_fee_waived
              AND cancelled_by IN ('CUSTOMER', 'MITRA_NO_SHOW')
         )",
    )
    .bind(customer_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(!used)
}

pub async fn insert_order_with_outbox_tx(
    tx: &mut Transaction<'_, Postgres>,
    data: &NewOrderInsert,
) -> AppResult<OrderRow> {
    let sql = format!(
        "INSERT INTO orders_dispatch.orders (
            id, code, customer_id, preferred_mitra_id, service_code, variant_code, units,
            price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
            partner_commission_rp, promo_discount_rp, locked_total_rp, mitra_share_rp,
            start_code_4digit, district_code, location, dest_address_line, dest_district_code,
            dest_location, visit_date, visit_slot, search_expires_at, partner_gender,
            recipient_relation, intake_json, contact_name, address_line, address_note,
            access_note, area_label, notes, payment_method, dest_address_note, dest_area_label,
            discount_kind, discount_label, top_rated_first, group_id, stop_sequence,
            delegate_code_to_host
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7,
            $8, $9, 'SEARCHING', $10, $11,
            $12, $13, $14, $15,
            $16, $17, ST_SetSRID(ST_MakePoint($18, $19), 4326)::geography, $20, $21,
            ST_SetSRID(ST_MakePoint($22, $23), 4326)::geography, $24, $25, $26, $27,
            $28, $29, $30, $31, $32,
            $33, $34, $35, $36, $37, $38,
            $39, $40, $41, $42, $43, $44
        )
        RETURNING {ORDER_COLUMNS}"
    );

    let row = sqlx::query_as::<_, OrderRow>(&sql)
        .bind(data.id)
        .bind(&data.code)
        .bind(data.customer_id)
        .bind(data.preferred_mitra_id)
        .bind(&data.service_code)
        .bind(&data.variant_code)
        .bind(data.units)
        .bind(data.price_per_unit_rp)
        .bind(&data.items_json)
        .bind(data.subtotal_rp)
        .bind(data.app_fee_rp)
        .bind(data.partner_commission_rp)
        .bind(data.promo_discount_rp)
        .bind(data.locked_total_rp)
        .bind(data.mitra_share_rp)
        .bind(&data.start_code_4digit)
        .bind(&data.district_code)
        .bind(data.location.map(|p| p.lng))
        .bind(data.location.map(|p| p.lat))
        .bind(&data.dest_address_line)
        .bind(&data.dest_district_code)
        .bind(data.dest_location.map(|p| p.lng))
        .bind(data.dest_location.map(|p| p.lat))
        .bind(data.visit_date)
        .bind(&data.visit_slot)
        .bind(data.search_expires_at)
        .bind(&data.partner_gender)
        .bind(&data.recipient_relation)
        .bind(&data.intake_json)
        .bind(&data.contact_name)
        .bind(&data.address_line)
        .bind(&data.address_note)
        .bind(&data.access_note)
        .bind(&data.area_label)
        .bind(&data.notes)
        .bind(&data.payment_method)
        .bind(&data.dest_address_note)
        .bind(&data.dest_area_label)
        .bind(&data.discount_kind)
        .bind(&data.discount_label)
        .bind(data.top_rated_first)
        .bind(data.group_id)
        .bind(data.stop_sequence)
        .bind(data.delegate_code_to_host)
        .fetch_one(&mut **tx)
        .await?;

    trust_ops::insert_outbox_event_tx(
        tx,
        "ORDER_CREATED",
        "HIGH",
        &serde_json::json!({
            "order_id": row.id,
            "customer_id": row.customer_id,
            "service_code": row.service_code,
            "district_code": row.district_code,
        }),
    )
    .await?;

    Ok(row)
}

/// Menawarkan pesanan selama masih mencari mitra, tidak pernah dua kali ke mitra yang sama dan
/// tidak lebih dari `limit` tawaran terbuka sekaligus.
/// `searched` adalah pesanan saat mitranya dicari. Bila jam kunjungannya sudah diganti sejak itu,
/// hasil pencariannya tidak berlaku lagi.
pub async fn insert_offers(
    pool: &PgPool,
    searched: &OrderRow,
    offers: &[NewOffer],
    limit: usize,
) -> AppResult<usize> {
    if offers.is_empty() {
        return Ok(0);
    }
    let order_id = searched.id;
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, order_id).await?;
    let is_moved =
        order.visit_date != searched.visit_date || order.visit_slot != searched.visit_slot;
    if order.status != "SEARCHING" || order.needs_slot_at.is_some() || is_moved {
        return Ok(0);
    }
    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.order_offers
         WHERE order_id = $1 AND status = 'PENDING' AND expires_at > NOW()",
    )
    .bind(order_id)
    .fetch_one(&mut *tx)
    .await?;
    let room = limit.saturating_sub(usize::try_from(open).unwrap_or(usize::MAX));
    let mut offered = Vec::new();
    for offer in offers {
        if offered.len() >= room {
            break;
        }
        let inserted = sqlx::query(
            "INSERT INTO orders_dispatch.order_offers
                 (order_id, mitra_id, status, expires_at, is_preferred, no_penalty)
             SELECT $1, $2, 'PENDING', $3, $4, $5
             WHERE NOT EXISTS (
                 SELECT 1 FROM orders_dispatch.order_offers WHERE order_id = $1 AND mitra_id = $2
             )",
        )
        .bind(order_id)
        .bind(offer.mitra_id)
        .bind(offer.expires_at)
        .bind(offer.is_preferred)
        .bind(offer.no_penalty)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 1 {
            offered.push(offer.mitra_id);
        }
    }
    if !offered.is_empty() {
        trust_ops::insert_outbox_event_tx(
            &mut tx,
            "OFFERS_CREATED",
            "CRITICAL",
            &serde_json::json!({ "order_id": order_id, "mitra_ids": offered }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(offered.len())
}

pub async fn list_order_offers(pool: &PgPool, order_id: Uuid) -> AppResult<Vec<OrderOfferRow>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {OFFER_COLUMNS} FROM orders_dispatch.order_offers WHERE order_id = $1"
    ))
    .bind(order_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone, FromRow)]
pub struct OrderStateRow {
    pub id: Uuid,
    pub code: String,
    pub status: String,
}

pub async fn list_order_states(pool: &PgPool, ids: &[Uuid]) -> AppResult<Vec<OrderStateRow>> {
    let rows =
        sqlx::query_as("SELECT id, code, status FROM orders_dispatch.orders WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(pool)
            .await?;
    Ok(rows)
}

#[derive(Debug, Clone, Copy)]
pub enum OrderSide {
    Customer(Uuid),
    Mitra(Uuid),
}

impl OrderSide {
    #[must_use]
    pub fn owns(self, order: &OrderRow) -> bool {
        match self {
            Self::Customer(id) => order.customer_id == id,
            Self::Mitra(id) => order.mitra_id == Some(id),
        }
    }
}

/// Pesanan yang sudah punya mitra, terbaru berubah di atas, untuk daftar percakapan.
pub async fn list_partnered_orders(
    pool: &PgPool,
    side: OrderSide,
    limit: i64,
) -> AppResult<Vec<OrderRow>> {
    let (owner, id) = match side {
        OrderSide::Customer(id) => ("customer_id", id),
        OrderSide::Mitra(id) => ("mitra_id", id),
    };
    let rows = sqlx::query_as(&format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders
         WHERE {owner} = $1 AND mitra_id IS NOT NULL
         ORDER BY updated_at DESC LIMIT $2"
    ))
    .bind(id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Menutup tawaran yang lewat waktu dan mengembalikan mitra yang diam saat siaga. Diam saat sedang
/// bekerja bukan kesalahan mitra.
pub async fn expire_unanswered_offers(pool: &PgPool) -> AppResult<Vec<Uuid>> {
    let missed: Vec<(Uuid, bool)> = sqlx::query_as(
        "UPDATE orders_dispatch.order_offers f
         SET status = 'EXPIRED', responded_at = NOW(),
             no_penalty = f.no_penalty OR EXISTS (
                 SELECT 1 FROM orders_dispatch.orders w
                 WHERE w.mitra_id = f.mitra_id
                   AND w.status IN ('ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS')
             )
         WHERE f.status = 'PENDING' AND f.expires_at <= NOW()
         RETURNING f.mitra_id, f.no_penalty OR f.is_preferred",
    )
    .fetch_all(pool)
    .await?;
    let silent = missed.into_iter().filter(|(_, is_excused)| !is_excused);
    Ok(silent.map(|(mitra_id, _)| mitra_id).collect())
}

/// Tidak ada mitra di jam ini: pelanggan memilih jam baru dalam 24 jam, tanpa biaya.
pub async fn ask_new_slot(pool: &PgPool, order_id: Uuid) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let customer_id: Option<Uuid> = sqlx::query_scalar(
        "UPDATE orders_dispatch.orders
         SET needs_slot_at = NOW(), search_expires_at = NOW() + INTERVAL '24 hours',
             updated_at = NOW()
         WHERE id = $1 AND status = 'SEARCHING' AND needs_slot_at IS NULL
         RETURNING customer_id",
    )
    .bind(order_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(customer_id) = customer_id else {
        return Ok(false);
    };
    sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'EXPIRED', no_penalty = TRUE, responded_at = NOW()
         WHERE order_id = $1 AND status = 'PENDING'",
    )
    .bind(order_id)
    .execute(&mut *tx)
    .await?;
    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "ORDER_NEEDS_SLOT",
        "CRITICAL",
        &serde_json::json!({ "order_id": order_id, "customer_id": customer_id }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Pencarian yang habis waktunya tanpa mitra dan pelanggannya belum diminta memilih jam baru.
pub async fn list_unanswered_searches(pool: &PgPool) -> AppResult<Vec<Uuid>> {
    let ids = sqlx::query_scalar(
        "SELECT id FROM orders_dispatch.orders
         WHERE status = 'SEARCHING' AND needs_slot_at IS NULL AND search_expires_at <= NOW()",
    )
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

pub async fn list_searching_order_ids(pool: &PgPool) -> AppResult<Vec<Uuid>> {
    let ids = sqlx::query_scalar(
        "SELECT id FROM orders_dispatch.orders
         WHERE status = 'SEARCHING' AND needs_slot_at IS NULL AND search_expires_at > NOW()
         ORDER BY created_at
         LIMIT 200",
    )
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Pekerjaan yang sedang dipegang mitra, untuk menghitung kapan ia kosong.
#[derive(Debug, Clone, FromRow)]
pub struct PartnerJobRow {
    pub order_id: Uuid,
    pub group_id: Option<Uuid>,
    pub mitra_id: Uuid,
    pub status: String,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub work_done_at: Option<DateTime<Utc>>,
    pub is_stuck: bool,
}

pub async fn list_partner_jobs(pool: &PgPool, mitra_ids: &[Uuid]) -> AppResult<Vec<PartnerJobRow>> {
    let rows = sqlx::query_as(
        "SELECT id AS order_id, group_id, mitra_id, status, visit_date, visit_slot, work_done_at,
                COALESCE(stuck_status = status, FALSE) AS is_stuck
         FROM orders_dispatch.orders
         WHERE mitra_id = ANY($1)
           AND status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS', 'AWAITING_PAYMENT')",
    )
    .bind(mitra_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn list_mitras_with_completed_job(
    pool: &PgPool,
    mitra_ids: &[Uuid],
) -> AppResult<Vec<Uuid>> {
    let ids = sqlx::query_scalar(
        "SELECT DISTINCT mitra_id FROM orders_dispatch.orders
         WHERE mitra_id = ANY($1) AND status = 'COMPLETED'",
    )
    .bind(mitra_ids)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Mitra yang pernah melaporkan pelanggan ini tidak ditawari pesanannya lagi.
pub async fn list_mitras_avoiding_customer(
    pool: &PgPool,
    customer_id: Uuid,
) -> AppResult<Vec<Uuid>> {
    let ids = sqlx::query_scalar(
        "SELECT mitra_id FROM orders_dispatch.customer_flags
         WHERE customer_id = $1 AND mitra_id IS NOT NULL",
    )
    .bind(customer_id)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Mitra yang tawarannya untuk jam yang sama masih menunggu jawaban.
pub async fn list_reserved_mitras(
    pool: &PgPool,
    visit_date: NaiveDate,
    visit_slot: &str,
    except_group: Option<Uuid>,
) -> AppResult<Vec<Uuid>> {
    let ids = sqlx::query_scalar(
        "SELECT f.mitra_id
         FROM orders_dispatch.order_offers f
         JOIN orders_dispatch.orders o ON o.id = f.order_id
         WHERE f.status = 'PENDING' AND f.expires_at > NOW()
           AND o.status = 'SEARCHING' AND o.visit_date = $1 AND o.visit_slot = $2
           AND ($3::uuid IS NULL OR o.group_id IS DISTINCT FROM $3)",
    )
    .bind(visit_date)
    .bind(visit_slot)
    .bind(except_group)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Pesanan lain di kabupaten/kota yang sama yang juga sedang dicarikan mitra.
#[derive(Debug, Clone, FromRow)]
pub struct WaitingVisitRow {
    pub order_id: Uuid,
    pub service_code: String,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
}

pub async fn list_waiting_visits(
    pool: &PgPool,
    regency_code: &str,
) -> AppResult<Vec<WaitingVisitRow>> {
    let rows = sqlx::query_as(
        "SELECT id AS order_id, service_code, visit_date, visit_slot
         FROM orders_dispatch.orders
         WHERE status = 'SEARCHING' AND needs_slot_at IS NULL AND search_expires_at > NOW()
           AND left(district_code, 5) = $1",
    )
    .bind(regency_code)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn find_order_by_id(pool: &PgPool, order_id: Uuid) -> AppResult<Option<OrderRow>> {
    let sql = format!("SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders WHERE id = $1");
    let row = sqlx::query_as::<_, OrderRow>(&sql)
        .bind(order_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub async fn list_customer_orders(pool: &PgPool, customer_id: Uuid) -> AppResult<Vec<OrderRow>> {
    let sql = format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders WHERE customer_id = $1 ORDER BY created_at DESC LIMIT 50"
    );
    let rows = sqlx::query_as::<_, OrderRow>(&sql)
        .bind(customer_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn find_orders(pool: &PgPool, ids: &[Uuid]) -> AppResult<Vec<OrderRow>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders WHERE id = ANY($1)"
    ))
    .bind(ids)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn list_pending_offers_for_mitra(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<Vec<OrderOfferRow>> {
    let rows = sqlx::query_as::<_, OrderOfferRow>(&format!(
        "SELECT {OFFER_COLUMNS}
         FROM orders_dispatch.order_offers
         WHERE mitra_id = $1 AND status = 'PENDING' AND expires_at > NOW()
         ORDER BY created_at DESC"
    ))
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Satu pesanan hanya bisa diambil satu mitra, walau banyak yang menerima di saat yang sama.
pub async fn accept_offer_atomic(
    pool: &PgPool,
    offer_id: Uuid,
    mitra_id: Uuid,
    joint_stops: &[Uuid],
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;
    // Kunci mitra lalu pesanan: dua tawaran yang diterima bersamaan oleh satu mitra ikut diperiksa
    // bentroknya, dan dua mitra yang berebut satu pesanan tidak saling menunggu.
    lock_mitra_tx(&mut tx, mitra_id).await?;
    let (order_id, group_id): (Uuid, Option<Uuid>) = sqlx::query_as(
        "SELECT o.id, o.group_id FROM orders_dispatch.order_offers f
         JOIN orders_dispatch.orders o ON o.id = f.order_id
         WHERE f.id = $1 AND f.mitra_id = $2",
    )
    .bind(offer_id)
    .bind(mitra_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Tawaran tidak ditemukan.".to_owned()))?;
    if let Some(group_id) = group_id {
        lock_group_tx(&mut tx, group_id).await?;
    }
    let order = lock_order_tx(&mut tx, order_id).await?;
    ensure_mitra_is_free_tx(&mut tx, mitra_id, &order).await?;

    let updated = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders
         SET status = 'ASSIGNED', mitra_id = $2, assigned_at = NOW(), needs_slot_at = NULL,
             updated_at = NOW()
         WHERE id = $1 AND status = 'SEARCHING'
         RETURNING {ORDER_COLUMNS}"
    ))
    .bind(order_id)
    .bind(mitra_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::Conflict("Order sudah diambil partner lain.".to_owned()))?;
    let accepted = sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'ACCEPTED', responded_at = NOW()
         WHERE id = $1 AND status = 'PENDING' AND expires_at > NOW()",
    )
    .bind(offer_id)
    .execute(&mut *tx)
    .await?;
    if accepted.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Tawaran sudah tidak berlaku.".to_owned(),
        ));
    }
    finish_assignment_tx(&mut tx, &updated, mitra_id).await?;
    for stop_id in joint_stops {
        let stop = sqlx::query_as::<_, OrderRow>(&format!(
            "UPDATE orders_dispatch.orders
             SET status = 'ASSIGNED', mitra_id = $2, assigned_at = NOW(), updated_at = NOW()
             WHERE id = $1 AND group_id = $3 AND status = 'SEARCHING' AND needs_slot_at IS NULL
             RETURNING {ORDER_COLUMNS}"
        ))
        .bind(stop_id)
        .bind(mitra_id)
        .bind(group_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(stop) = stop else {
            continue;
        };
        sqlx::query(
            "UPDATE orders_dispatch.order_offers SET status = 'ACCEPTED', responded_at = NOW()
             WHERE order_id = $1 AND mitra_id = $2 AND status = 'PENDING'",
        )
        .bind(stop.id)
        .bind(mitra_id)
        .execute(&mut *tx)
        .await?;
        finish_assignment_tx(&mut tx, &stop, mitra_id).await?;
    }
    tx.commit().await?;
    Ok(updated)
}

/// Tawaran ke mitra lain ditutup dan kedua pihak dikabari.
async fn finish_assignment_tx(
    tx: &mut Transaction<'_, Postgres>,
    order: &OrderRow,
    mitra_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'SUPERSEDED', responded_at = NOW()
         WHERE order_id = $1 AND status = 'PENDING'",
    )
    .bind(order.id)
    .execute(&mut **tx)
    .await?;
    trust_ops::insert_outbox_event_tx(
        tx,
        "ORDER_ASSIGNED",
        "CRITICAL",
        &serde_json::json!({
            "order_id": order.id,
            "customer_id": order.customer_id,
            "mitra_id": mitra_id,
        }),
    )
    .await?;
    Ok(())
}

/// Mitra baru memegang satu pesanan sampai yang pertama selesai; jadwal yang sama tidak boleh dua.
/// Rumah lain di grup pesan bareng yang sama tidak dihitung.
async fn ensure_mitra_is_free_tx(
    tx: &mut Transaction<'_, Postgres>,
    mitra_id: Uuid,
    order: &OrderRow,
) -> AppResult<()> {
    let on_first_job: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM orders_dispatch.orders
                            WHERE mitra_id = $1 AND status = 'COMPLETED')
            AND EXISTS (SELECT 1 FROM orders_dispatch.orders
                        WHERE mitra_id = $1 AND ($3::uuid IS NULL OR group_id IS DISTINCT FROM $3)
                          AND (status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS')
                               OR (status = 'AWAITING_PAYMENT'
                                   AND work_done_at > NOW() - make_interval(hours => $2))))",
    )
    .bind(mitra_id)
    .bind(WAIT_PAYMENT_HOURS as i32)
    .bind(order.group_id)
    .fetch_one(&mut **tx)
    .await?;
    if on_first_job {
        return Err(AppError::Conflict(
            "Selesaikan dulu pesanan pertamamu. Setelah itu kamu bisa menerima beberapa pesanan sekaligus."
                .to_owned(),
        ));
    }
    let is_asap = order.visit_slot == "ASAP";
    let clash: Option<String> = sqlx::query_scalar(
        "SELECT code FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND ($5::uuid IS NULL OR group_id IS DISTINCT FROM $5)
           AND CASE WHEN $2 THEN status IN ('ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS')
                    ELSE status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS')
                         AND visit_date = $3 AND visit_slot = $4 END
         LIMIT 1",
    )
    .bind(mitra_id)
    .bind(is_asap)
    .bind(order.visit_date)
    .bind(&order.visit_slot)
    .bind(order.group_id)
    .fetch_optional(&mut **tx)
    .await?;
    match clash {
        Some(code) if is_asap => Err(AppError::Conflict(format!(
            "Selesaikan dulu pesanan {code} yang sedang berjalan sebelum menerima order secepatnya."
        ))),
        Some(code) => Err(AppError::Conflict(format!(
            "Jadwal bentrok dengan pesanan {code} pada jam kunjungan yang sama."
        ))),
        None => Ok(()),
    }
}

/// Pesanan yang ditawarkan, dan apakah tawarannya memang masih menunggu jawaban.
pub async fn decline_offer(
    pool: &PgPool,
    offer_id: Uuid,
    mitra_id: Uuid,
    reason: Option<&str>,
) -> AppResult<(Uuid, bool)> {
    let order_id: Uuid = sqlx::query_scalar(
        "SELECT order_id FROM orders_dispatch.order_offers WHERE id = $1 AND mitra_id = $2",
    )
    .bind(offer_id)
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Tawaran tidak ditemukan.".to_owned()))?;
    let declined = sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'DECLINED', decline_reason = $2, responded_at = NOW()
         WHERE id = $1 AND status = 'PENDING'",
    )
    .bind(offer_id)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok((order_id, declined.rows_affected() > 0))
}

/// Bukti lokasi mitra saat tiba atau mulai kerja.
#[derive(Debug, Clone, Copy, Default)]
pub struct ArrivalProof {
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub distance_m: Option<i32>,
    pub is_suspicious: bool,
}

pub async fn advance_order_status(
    pool: &PgPool,
    order_id: Uuid,
    mitra_id: Uuid,
    from_status: &str,
    to_status: &str,
    proof: ArrivalProof,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, order_id).await?;
    // Mitra tidak berangkat untuk uang yang belum pasti ada.
    if to_status == "ON_THE_WAY" && matches!(order.wallet_status.as_str(), "WAITING" | "SHORT") {
        return Err(AppError::Conflict(
            "Saldo DOKU Wallet pelanggan belum cukup, jadi kamu belum bisa berangkat. Pelanggan sudah kami kabari, dan ini tidak mengurangi nilaimu."
                .to_owned(),
        ));
    }
    if to_status == "AWAITING_PAYMENT" {
        let pending_extras: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM orders_dispatch.order_extras
             WHERE order_id = $1 AND status = 'PENDING'",
        )
        .bind(order_id)
        .fetch_one(&mut *tx)
        .await?;
        if pending_extras > 0 {
            return Err(AppError::Conflict(
                "Masih ada biaya tambahan yang menunggu jawaban pelanggan.".to_owned(),
            ));
        }
    }
    let row = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders
         SET status = $4,
             departed_at = CASE WHEN $4 = 'ON_THE_WAY' THEN NOW() ELSE departed_at END,
             arrived_at = CASE WHEN $4 IN ('ARRIVED', 'IN_PROGRESS')
                 THEN COALESCE(arrived_at, NOW()) ELSE arrived_at END,
             arrived_lat = COALESCE($5, arrived_lat),
             arrived_lng = COALESCE($6, arrived_lng),
             arrived_distance_m = COALESCE($7, arrived_distance_m),
             gps_anomaly_count = gps_anomaly_count + CASE WHEN $8 THEN 1 ELSE 0 END,
             start_code_failed_attempts = CASE WHEN $4 = 'IN_PROGRESS' THEN 0
                 ELSE start_code_failed_attempts END,
             start_code_locked_until = CASE WHEN $4 = 'IN_PROGRESS' THEN NULL
                 ELSE start_code_locked_until END,
             mitra_location = CASE WHEN $4 = 'ON_THE_WAY' THEN mitra_location END,
             mitra_located_at = CASE WHEN $4 = 'ON_THE_WAY' THEN mitra_located_at END,
             started_at = CASE WHEN $4 = 'IN_PROGRESS' THEN NOW() ELSE started_at END,
             work_done_at = CASE WHEN $4 = 'AWAITING_PAYMENT' THEN NOW() ELSE work_done_at END,
             updated_at = NOW()
         WHERE id = $1 AND mitra_id = $2 AND status = $3
         RETURNING {ORDER_COLUMNS}"
    ))
    .bind(order_id)
    .bind(mitra_id)
    .bind(from_status)
    .bind(to_status)
    .bind(proof.lat)
    .bind(proof.lng)
    .bind(proof.distance_m)
    .bind(proof.is_suspicious)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::Conflict("Status pekerjaan sudah berubah. Muat ulang.".to_owned()))?;

    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "ORDER_STATUS_CHANGED",
        "CRITICAL",
        &serde_json::json!({
            "order_id": row.id,
            "customer_id": row.customer_id,
            "mitra_id": mitra_id,
            "status": to_status,
        }),
    )
    .await?;

    tx.commit().await?;
    Ok(row)
}

pub async fn release_order(
    pool: &PgPool,
    order_id: Uuid,
    mitra_id: Uuid,
    from_status: &str,
    reason: &str,
    search_expires_at: DateTime<Utc>,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;

    let row = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders
         SET status = 'SEARCHING',
             mitra_id = NULL,
             assigned_at = NULL,
             departed_at = NULL,
             mitra_location = NULL,
             mitra_located_at = NULL,
             visit_eve_reminded_at = NULL,
             depart_reminded_at = NULL,
             stuck_status = NULL,
             search_expires_at = $3,
             updated_at = NOW()
         WHERE id = $1 AND mitra_id = $2 AND status = $4
           AND status IN ('ASSIGNED', 'ON_THE_WAY')
         RETURNING {ORDER_COLUMNS}"
    ))
    .bind(order_id)
    .bind(mitra_id)
    .bind(search_expires_at)
    .bind(from_status)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        AppError::Conflict(
            "Pekerjaan yang sudah di lokasi tidak bisa dilepas. Hubungi tim Mintol.".to_owned(),
        )
    })?;

    sqlx::query(
        "INSERT INTO orders_dispatch.job_releases (order_id, mitra_id, reason)
         VALUES ($1, $2, $3)",
    )
    .bind(order_id)
    .bind(mitra_id)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    delete_unaccepted_offers_tx(&mut tx, order_id, &["SUPERSEDED", "EXPIRED"]).await?;

    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "ORDER_RELEASED",
        "HIGH",
        &serde_json::json!({
            "order_id": order_id,
            "customer_id": row.customer_id,
            "mitra_id": mitra_id,
        }),
    )
    .await?;

    tx.commit().await?;
    Ok(row)
}

/// Mitra yang kalah cepat atau tidak sempat menjawab boleh ditawari lagi; yang melepas tidak.
async fn delete_unaccepted_offers_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    statuses: &[&str],
) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM orders_dispatch.order_offers WHERE order_id = $1 AND status = ANY($2)",
    )
    .bind(order_id)
    .bind(statuses)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub const CANCELLED_BY_IMPOSTOR_REPORT: &str = "CUSTOMER_IMPOSTOR_REPORT";

pub struct CancelOrderUpdate {
    pub order_id: Uuid,
    /// Status saat biaya dihitung; pembatalan gagal bila status sudah berubah.
    pub from_status: String,
    pub cancelled_by: String,
    pub reason: Option<String>,
    pub fee_rp: i64,
    pub waived: bool,
    pub safety_compensation_rp: i64,
    pub safety_compensation_status: String,
}

pub async fn cancel_order_tx(
    tx: &mut Transaction<'_, Postgres>,
    input: &CancelOrderUpdate,
) -> AppResult<OrderRow> {
    let sql = format!(
        "UPDATE orders_dispatch.orders
         SET status = 'CANCELLED',
             cancellation_fee_rp = $2,
             cancellation_fee_waived = $3,
             safety_compensation_rp = $4,
             safety_compensation_status = $7,
             cancelled_at = NOW(),
             cancelled_by = $5,
             cancel_reason = $8,
             mitra_location = NULL,
             mitra_located_at = NULL,
             updated_at = NOW()
         WHERE id = $1 AND status = $6
           AND (status IN ('SEARCHING', 'ASSIGNED', 'ON_THE_WAY', 'ARRIVED')
                OR (status = 'IN_PROGRESS'
                    AND $5 IN ('MITRA_SAFETY', 'CUSTOMER_IMPOSTOR_REPORT')))
         RETURNING {ORDER_COLUMNS}"
    );
    let row = sqlx::query_as::<_, OrderRow>(&sql)
        .bind(input.order_id)
        .bind(input.fee_rp)
        .bind(input.waived)
        .bind(input.safety_compensation_rp)
        .bind(&input.cancelled_by)
        .bind(&input.from_status)
        .bind(&input.safety_compensation_status)
        .bind(&input.reason)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| {
            AppError::Conflict(
                "Order sudah tidak berada pada status yang bisa dibatalkan.".to_owned(),
            )
        })?;

    sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'SUPERSEDED', responded_at = NOW()
         WHERE order_id = $1 AND status = 'PENDING'",
    )
    .bind(input.order_id)
    .execute(&mut **tx)
    .await?;
    catalog_pricing::release_discounts_tx(tx, &[input.order_id]).await?;

    trust_ops::insert_outbox_event_tx(
        tx,
        "ORDER_CANCELLED",
        "CRITICAL",
        &serde_json::json!({
            "order_id": row.id,
            "customer_id": row.customer_id,
            "mitra_id": row.mitra_id,
            "cancelled_by": input.cancelled_by,
            "cancellation_fee_rp": input.fee_rp,
            "held_compensation_rp": if input.safety_compensation_status == "HOLD" {
                input.safety_compensation_rp
            } else {
                0
            },
        }),
    )
    .await?;
    Ok(row)
}

pub struct RescheduleUpdate {
    pub order_id: Uuid,
    pub customer_id: Uuid,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub search_expires_at: DateTime<Utc>,
    /// Mitra lama tidak bisa di jadwal baru; dilepas tanpa penalti.
    pub detach_partner: bool,
}

pub async fn reschedule_order(pool: &PgPool, input: &RescheduleUpdate) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, input.order_id).await?;
    if order.customer_id != input.customer_id {
        return Err(AppError::Forbidden);
    }
    if !matches!(order.status.as_str(), "SEARCHING" | "ASSIGNED") {
        return Err(AppError::Conflict(
            "Jadwal tidak bisa diubah setelah partner berangkat.".to_owned(),
        ));
    }
    // Memilih jam baru karena tidak ada mitra bukan jatah ubah jadwal pelanggan.
    let is_own_change = order.needs_slot_at.is_none();
    if is_own_change && order.rescheduled_at.is_some() {
        return Err(AppError::Conflict(
            "Jadwal hanya bisa diubah satu kali.".to_owned(),
        ));
    }
    if is_own_change && order.group_id.is_some() {
        return Err(AppError::Conflict(
            "Jadwal pesan bareng tidak bisa diubah sendiri. Batalkan lalu pesan lagi bila perlu."
                .to_owned(),
        ));
    }
    let search_again = order.status == "SEARCHING" || input.detach_partner;
    let row = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders
         SET visit_date = $2,
             visit_slot = $3,
             needs_slot_at = NULL,
             visit_eve_reminded_at = NULL,
             depart_reminded_at = NULL,
             stuck_status = NULL,
             group_id = NULL,
             stop_sequence = NULL,
             delegate_code_to_host = FALSE,
             rescheduled_at = CASE WHEN $4 THEN NOW() ELSE rescheduled_at END,
             search_expires_at = CASE WHEN $5 THEN $6 ELSE search_expires_at END,
             status = CASE WHEN $5 THEN 'SEARCHING' ELSE status END,
             mitra_id = CASE WHEN $5 THEN NULL ELSE mitra_id END,
             assigned_at = CASE WHEN $5 THEN NULL ELSE assigned_at END,
             updated_at = NOW()
         WHERE id = $1
         RETURNING {ORDER_COLUMNS}"
    ))
    .bind(input.order_id)
    .bind(input.visit_date)
    .bind(&input.visit_slot)
    .bind(is_own_change)
    .bind(search_again)
    .bind(input.search_expires_at)
    .fetch_one(&mut *tx)
    .await?;
    if search_again {
        // Jam baru berarti pencarian baru: yang tidak bisa di jam lama boleh ditawari lagi.
        let reset = ["PENDING", "DECLINED", "EXPIRED", "SUPERSEDED"];
        delete_unaccepted_offers_tx(&mut tx, input.order_id, &reset).await?;
    }
    if order.mitra_id.is_some() {
        trust_ops::insert_outbox_event_tx(
            &mut tx,
            if search_again {
                "ORDER_RELEASED"
            } else {
                "ORDER_RESCHEDULED"
            },
            "HIGH",
            &serde_json::json!({
                "order_id": row.id,
                "customer_id": row.customer_id,
                "mitra_id": order.mitra_id,
                "is_visit_moved": true,
            }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(row)
}

pub async fn insert_order_photo(
    pool: &PgPool,
    order_id: Uuid,
    kind: &str,
    slot: &str,
    r2_key: &str,
    media_id: Option<Uuid>,
) -> AppResult<OrderPhotoRow> {
    let row = sqlx::query_as::<_, OrderPhotoRow>(
        "INSERT INTO orders_dispatch.order_photos (order_id, kind, slot, r2_key, media_id)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING id, order_id, kind, slot, r2_key, media_id, ai_verdict, created_at",
    )
    .bind(order_id)
    .bind(kind)
    .bind(slot)
    .bind(r2_key)
    .bind(media_id)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn count_order_photos_by_kind(
    pool: &PgPool,
    order_id: Uuid,
    kind: &str,
) -> AppResult<i64> {
    let cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.order_photos WHERE order_id = $1 AND kind = $2",
    )
    .bind(order_id)
    .bind(kind)
    .fetch_one(pool)
    .await?;
    Ok(cnt)
}

pub async fn insert_order_extra(
    pool: &PgPool,
    order_id: Uuid,
    mitra_id: Uuid,
    description: &str,
    amount_rp: i64,
    photo_r2_key: Option<&str>,
    photo_media_id: Option<Uuid>,
) -> AppResult<OrderExtraRow> {
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, order_id).await?;
    if order.mitra_id != Some(mitra_id) {
        return Err(AppError::Forbidden);
    }
    ensure_extras_open(&order)?;
    let proposed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.order_extras
         WHERE order_id = $1 AND status <> 'WITHDRAWN'",
    )
    .bind(order_id)
    .fetch_one(&mut *tx)
    .await?;
    if proposed >= MAX_EXTRAS_PER_ORDER {
        return Err(AppError::Conflict(format!(
            "Maksimal {MAX_EXTRAS_PER_ORDER} biaya tambahan per pesanan."
        )));
    }

    let extra = sqlx::query_as::<_, OrderExtraRow>(
        "INSERT INTO orders_dispatch.order_extras (order_id, description, amount_rp, photo_r2_key, photo_media_id, status)
         VALUES ($1, $2, $3, $4, $5, 'PENDING')
         RETURNING id, order_id, description, amount_rp, photo_r2_key, photo_media_id, status, created_at",
    )
    .bind(order_id)
    .bind(description)
    .bind(amount_rp)
    .bind(photo_r2_key)
    .bind(photo_media_id)
    .fetch_one(&mut *tx)
    .await?;

    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "EXTRA_PROPOSED",
        "HIGH",
        &serde_json::json!({
            "order_id": order_id,
            "customer_id": order.customer_id,
            "extra_id": extra.id,
            "amount_rp": amount_rp,
            "description": description,
        }),
    )
    .await?;

    tx.commit().await?;
    Ok(extra)
}

/// Biaya tambahan hanya boleh berubah sebelum pekerjaan ditutup; setelah `AWAITING_PAYMENT`
/// nominal sudah ditagihkan ke pelanggan sehingga terkunci.
fn ensure_extras_open(order: &OrderRow) -> AppResult<()> {
    if matches!(order.status.as_str(), "ARRIVED" | "IN_PROGRESS") {
        Ok(())
    } else {
        Err(AppError::Conflict(
            "Biaya tambahan diajukan setelah tiba di lokasi dan sebelum pekerjaan selesai."
                .to_owned(),
        ))
    }
}

pub async fn approve_extra(
    pool: &PgPool,
    order_id: Uuid,
    extra_id: Uuid,
    customer_id: Uuid,
    is_inspection: bool,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;
    // Kunci order lebih dulu agar dua persetujuan bersamaan dihitung berurutan.
    let order = lock_order_tx(&mut tx, order_id).await?;
    if order.customer_id != customer_id {
        return Err(AppError::Forbidden);
    }
    ensure_extras_open(&order)?;

    let extra = resolve_pending_extra_tx(&mut tx, order_id, extra_id, "APPROVED").await?;
    let totals = compute_totals_after_extra(&order, extra.amount_rp, is_inspection)?;

    let sql = format!(
        "UPDATE orders_dispatch.orders
         SET subtotal_rp = $2,
             extras_total_rp = $3,
             mitra_share_rp = $4,
             locked_total_rp = $5,
             updated_at = NOW()
         WHERE id = $1
         RETURNING {ORDER_COLUMNS}"
    );
    let updated = sqlx::query_as::<_, OrderRow>(&sql)
        .bind(order_id)
        .bind(totals.subtotal_rp)
        .bind(totals.extras_total_rp)
        .bind(totals.mitra_share_rp)
        .bind(totals.locked_total_rp)
        .fetch_one(&mut *tx)
        .await?;
    emit_extra_answer_tx(&mut tx, &extra, true).await?;
    tx.commit().await?;
    Ok(updated)
}

async fn emit_extra_answer_tx(
    tx: &mut Transaction<'_, Postgres>,
    extra: &OrderExtraRow,
    is_approved: bool,
) -> AppResult<()> {
    trust_ops::insert_outbox_event_tx(
        tx,
        "EXTRA_ANSWERED",
        "HIGH",
        &serde_json::json!({
            "order_id": extra.order_id,
            "description": extra.description,
            "is_approved": is_approved,
        }),
    )
    .await?;
    Ok(())
}

/// `DECLINED` oleh pelanggan atau `WITHDRAWN` oleh mitra, selama pengajuannya masih `PENDING`.
pub async fn decline_extra(
    pool: &PgPool,
    order_id: Uuid,
    extra_id: Uuid,
    to_status: &str,
) -> AppResult<OrderExtraRow> {
    let mut tx = pool.begin().await?;
    lock_order_tx(&mut tx, order_id).await?;
    let extra = resolve_pending_extra_tx(&mut tx, order_id, extra_id, to_status).await?;
    if to_status == "DECLINED" {
        emit_extra_answer_tx(&mut tx, &extra, false).await?;
    }
    tx.commit().await?;
    Ok(extra)
}

async fn resolve_pending_extra_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    extra_id: Uuid,
    to_status: &str,
) -> AppResult<OrderExtraRow> {
    sqlx::query_as::<_, OrderExtraRow>(
        "UPDATE orders_dispatch.order_extras
         SET status = $3, updated_at = NOW()
         WHERE id = $1 AND order_id = $2 AND status = 'PENDING'
         RETURNING id, order_id, description, amount_rp, photo_r2_key, photo_media_id, status, created_at",
    )
    .bind(extra_id)
    .bind(order_id)
    .bind(to_status)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| {
        AppError::Conflict(
            "Pengajuan biaya tambahan tidak ditemukan atau sudah diproses.".to_owned(),
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_rating(
    pool: &PgPool,
    order_id: Uuid,
    mitra_id: Uuid,
    stars: i32,
    kebersihan: i32,
    ketepatan: i32,
    komunikasi: i32,
    harga: i32,
    tags: &[String],
    comment: &str,
) -> AppResult<Uuid> {
    let mut tx = pool.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO orders_dispatch.order_ratings
            (order_id, mitra_id, stars, kebersihan, ketepatan, komunikasi, harga, tags, comment)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         RETURNING id",
    )
    .bind(order_id)
    .bind(mitra_id)
    .bind(stars)
    .bind(kebersihan)
    .bind(ketepatan)
    .bind(komunikasi)
    .bind(harga)
    .bind(tags)
    .bind(comment)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            AppError::Conflict("Pesanan ini sudah dinilai.".to_owned())
        }
        _ => AppError::Database(err),
    })?;
    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "ORDER_RATED",
        "NORMAL",
        &serde_json::json!({ "order_id": order_id, "stars": stars, "comment": comment }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Fungsi lintas-modul untuk `ledger_payments` (`E2-3`): menandai order lunas & mengaktifkan garansi.
/// Pemanggil wajib sudah mengunci order lewat `lock_order_tx`.
pub async fn mark_order_completed_tx(
    tx: &mut Transaction<'_, Postgres>,
    order: &OrderRow,
    warranty_days: i32,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE orders_dispatch.orders
         SET status = 'COMPLETED',
             paid_at = NOW(),
             -- Jasa tanpa garansi tidak punya batas garansi.
             warranty_until = CASE WHEN $2 > 0 THEN NOW() + ($2 * INTERVAL '1 day') END,
             updated_at = NOW()
         WHERE id = $1 AND status = 'AWAITING_PAYMENT'",
    )
    .bind(order.id)
    .bind(warranty_days)
    .execute(&mut **tx)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Order tidak dalam status menunggu pembayaran.".to_owned(),
        ));
    }
    catalog_pricing::mark_promo_redemption_used_tx(tx, order.id, order.promo_discount_rp).await?;
    let paid = PaidOrder {
        id: order.id,
        customer_id: order.customer_id,
        total_rp: order.locked_total_rp,
        subtotal_rp: order.subtotal_rp,
    };
    reward_paid_order_tx(tx, &paid, Utc::now()).await
}

pub async fn mark_tip_paid_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    tip_rp: i64,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE orders_dispatch.orders
         SET tip_rp = tip_rp + $2, tip_paid_at = NOW(), updated_at = NOW()
         WHERE id = $1",
    )
    .bind(order_id)
    .bind(tip_rp)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn mark_cancellation_fee_paid_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    paid_rp: i64,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE orders_dispatch.orders
         SET cancellation_fee_paid_rp = cancellation_fee_paid_rp + $2, updated_at = NOW()
         WHERE id = $1",
    )
    .bind(order_id)
    .bind(paid_rp)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Pelanggan tidak memilih jam baru dalam 24 jam: pesanan ditutup tanpa biaya.
pub async fn expire_orders_without_new_slot(pool: &PgPool) -> AppResult<usize> {
    let mut tx = pool.begin().await?;

    let expired_ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE orders_dispatch.orders
         SET status = 'EXPIRED', updated_at = NOW()
         WHERE status = 'SEARCHING' AND needs_slot_at IS NOT NULL
           AND search_expires_at <= NOW()
         RETURNING id",
    )
    .fetch_all(&mut *tx)
    .await?;

    for order_id in &expired_ids {
        trust_ops::insert_outbox_event_tx(
            &mut tx,
            "ORDER_EXPIRED",
            "HIGH",
            &serde_json::json!({ "order_id": order_id }),
        )
        .await?;
    }
    if !expired_ids.is_empty() {
        catalog_pricing::release_discounts_tx(&mut tx, &expired_ids).await?;
        sqlx::query(
            "UPDATE orders_dispatch.order_offers
             SET status = 'EXPIRED', responded_at = NOW()
             WHERE order_id = ANY($1) AND status = 'PENDING'",
        )
        .bind(&expired_ids)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(expired_ids.len())
}

/// Fungsi lintas-modul untuk `trust_ops`/`mintol-worker` mencatat hasil verdict AI foto kerja.
pub async fn set_order_photo_ai_verdict(
    pool: &PgPool,
    order_id: Uuid,
    kind: &str,
    verdict: &str,
) -> AppResult<u64> {
    let res = sqlx::query(
        "UPDATE orders_dispatch.order_photos
         SET ai_verdict = $3
         WHERE order_id = $1 AND kind = $2",
    )
    .bind(order_id)
    .bind(kind)
    .bind(verdict)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn list_offered_mitra_ids(pool: &PgPool, order_id: Uuid) -> AppResult<Vec<Uuid>> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT mitra_id FROM orders_dispatch.order_offers WHERE order_id = $1
         UNION SELECT mitra_id FROM orders_dispatch.job_releases WHERE order_id = $1",
    )
    .bind(order_id)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Mencatat kode mulai yang salah; setelah 5 kali salah kode dikunci 5 menit.
pub async fn record_start_code_failure(pool: &PgPool, order_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE orders_dispatch.orders
         SET start_code_locked_until = CASE WHEN start_code_failed_attempts >= 4
                 THEN NOW() + INTERVAL '5 minutes' ELSE start_code_locked_until END,
             start_code_failed_attempts = CASE WHEN start_code_failed_attempts >= 4
                 THEN 0 ELSE start_code_failed_attempts + 1 END
         WHERE id = $1",
    )
    .bind(order_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn is_start_code_locked(pool: &PgPool, order_id: Uuid) -> AppResult<bool> {
    let locked: bool = sqlx::query_scalar(
        "SELECT COALESCE(start_code_locked_until > NOW(), FALSE)
         FROM orders_dispatch.orders WHERE id = $1",
    )
    .bind(order_id)
    .fetch_one(pool)
    .await?;
    Ok(locked)
}

#[derive(Debug, Clone, FromRow)]
pub struct SafetyCompensationRow {
    pub order_id: Uuid,
    pub mitra_id: Uuid,
    pub amount_rp: i64,
}

/// Fungsi lintas-modul untuk `ledger_payments`: kompensasi keselamatan menurut status.
pub async fn list_safety_compensations(
    pool: &PgPool,
    status: &str,
) -> AppResult<Vec<SafetyCompensationRow>> {
    let rows = sqlx::query_as::<_, SafetyCompensationRow>(
        "SELECT id AS order_id, mitra_id, safety_compensation_rp AS amount_rp
         FROM orders_dispatch.orders
         WHERE safety_compensation_status = $1
           AND safety_compensation_rp > 0 AND mitra_id IS NOT NULL
         ORDER BY cancelled_at ASC
         LIMIT 100",
    )
    .bind(status)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Memindahkan status kompensasi secara atomik; `false` bila sudah diproses pihak lain.
pub async fn transition_safety_compensation_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    from_status: &str,
    to_status: &str,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE orders_dispatch.orders
         SET safety_compensation_status = $3, updated_at = NOW()
         WHERE id = $1 AND safety_compensation_status = $2",
    )
    .bind(order_id)
    .bind(from_status)
    .bind(to_status)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Pelanggan memilih atau membatalkan bayar dari DOKU Wallet untuk pesanan ini.
pub async fn choose_wallet(
    pool: &PgPool,
    order_id: Uuid,
    customer_id: Uuid,
    enabled: bool,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, order_id).await?;
    if order.customer_id != customer_id {
        return Err(AppError::Forbidden);
    }
    // Setelah mitra berangkat, jaminan uangnya tidak boleh ditarik lagi.
    let allowed = matches!(order.status.as_str(), "SEARCHING" | "ASSIGNED")
        || (enabled
            && matches!(
                order.status.as_str(),
                "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS" | "AWAITING_PAYMENT"
            ));
    if !allowed {
        return Err(AppError::Conflict(
            "Cara bayar pesanan ini sudah tidak bisa diubah.".to_owned(),
        ));
    }
    let next = match (enabled, order.wallet_status.as_str()) {
        (false, _) => "NONE",
        (true, "HELD") => "HELD",
        (true, _) => "WAITING",
    };
    let row = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders SET wallet_status = $2, wallet_next_at = NULL, updated_at = NOW()
         WHERE id = $1
         RETURNING {ORDER_COLUMNS}"
    ))
    .bind(order_id)
    .bind(next)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

/// Pesanan yang uangnya masih harus diurus di DOKU Wallet.
pub async fn list_wallet_orders(pool: &PgPool) -> AppResult<Vec<OrderRow>> {
    let rows = sqlx::query_as::<_, OrderRow>(&format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders
         WHERE wallet_status IN ('WAITING', 'HELD', 'SHORT')
         ORDER BY visit_date, created_at"
    ))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Mencatat hasil dari DOKU dan mengabari pelanggan bila uangnya belum bisa dipakai.
/// Tidak berlaku bila pelanggan sudah mengganti cara bayarnya.
pub async fn set_wallet_status(
    pool: &PgPool,
    order_id: Uuid,
    status: &str,
    next_at: Option<DateTime<Utc>>,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, order_id).await?;
    if !matches!(order.wallet_status.as_str(), "WAITING" | "HELD" | "SHORT") {
        return Ok(());
    }
    sqlx::query(
        "UPDATE orders_dispatch.orders
         SET wallet_held_at = CASE WHEN $2 <> 'HELD' THEN NULL
                                   WHEN wallet_status = 'HELD' THEN wallet_held_at
                                   ELSE NOW() END,
             wallet_status = $2, wallet_next_at = $3, updated_at = NOW()
         WHERE id = $1",
    )
    .bind(order_id)
    .bind(status)
    .bind(next_at)
    .execute(&mut *tx)
    .await?;
    if order.wallet_status != status && matches!(status, "SHORT" | "FAILED") {
        trust_ops::insert_outbox_event_tx(
            &mut tx,
            "WALLET_NOT_READY",
            "CRITICAL",
            &serde_json::json!({
                "order_id": order_id,
                "customer_id": order.customer_id,
                "wallet_status": status,
            }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn list_average_stars(
    pool: &PgPool,
    mitra_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, f64>> {
    let rows: Vec<(Uuid, f64)> = sqlx::query_as(
        "SELECT mitra_id, AVG(stars)::float8 FROM orders_dispatch.order_ratings
         WHERE mitra_id = ANY($1) GROUP BY mitra_id",
    )
    .bind(mitra_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

pub async fn find_offered_order(
    pool: &PgPool,
    offer_id: Uuid,
    mitra_id: Uuid,
) -> AppResult<Option<OrderRow>> {
    let sql = format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders
         WHERE id = (SELECT order_id FROM orders_dispatch.order_offers
                     WHERE id = $1 AND mitra_id = $2)"
    );
    let order = sqlx::query_as(&sql)
        .bind(offer_id)
        .bind(mitra_id)
        .fetch_optional(pool)
        .await?;
    Ok(order)
}
