use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::state_machine::{MAX_EXTRAS_PER_ORDER, compute_totals_after_extra};

#[derive(Debug, Clone, FromRow)]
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
    pub promo_discount_rp: i64,
    pub extras_total_rp: i64,
    pub locked_total_rp: i64,
    pub mitra_share_rp: i64,
    pub cancellation_fee_rp: i64,
    pub cancellation_fee_paid_rp: i64,
    pub cancellation_fee_waived: bool,
    pub safety_compensation_rp: i64,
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
    /// Bayar dari DOKU Wallet: `NONE`, `WAITING`, `HELD`, `SHORT`, `FAILED`, atau `DONE`.
    pub wallet_status: String,
    /// Belum perlu dicoba lagi ke DOKU sebelum waktu ini.
    pub wallet_next_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrderOfferRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub mitra_id: Uuid,
    pub status: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrderExtraRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub description: String,
    pub amount_rp: i64,
    pub photo_r2_key: Option<String>,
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
    pub ai_verdict: Option<String>,
    pub created_at: DateTime<Utc>,
}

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
    pub promo_discount_rp: i64,
    pub locked_total_rp: i64,
    pub mitra_share_rp: i64,
    pub start_code_4digit: String,
    pub district_code: String,
    pub lat: f64,
    pub lng: f64,
    pub dest_address_line: Option<String>,
    pub dest_district_code: Option<String>,
    pub dest_lat_lng: Option<(f64, f64)>,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub search_expires_at: DateTime<Utc>,
    pub partner_gender: Option<String>,
    pub recipient_relation: Option<String>,
    pub intake_json: Value,
}

const ORDER_COLUMNS: &str = "
           id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
           units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
           partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
           mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
           safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
           visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
           warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
           paid_at, cancelled_at, cancelled_by, wallet_status, wallet_next_at,
           created_at";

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

/// Mengembalikan `(jumlah order belum dibayar, jumlah order berjalan)`.
pub async fn count_open_orders_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
) -> AppResult<(i64, i64)> {
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status = 'AWAITING_PAYMENT'),
                COUNT(*) FILTER (WHERE status IN ('SEARCHING', 'ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS'))
         FROM orders_dispatch.orders
         WHERE customer_id = $1",
    )
    .bind(customer_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(counts)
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

/// Pembatalan keselamatan mitra dalam 30 hari terakhir (untuk menentukan perlu ditinjau admin).
pub async fn count_recent_safety_cancels_tx(
    tx: &mut Transaction<'_, Postgres>,
    mitra_id: Uuid,
) -> AppResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND cancelled_by = 'MITRA_SAFETY'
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
    let (dest_lng, dest_lat) = match data.dest_lat_lng {
        Some((lat, lng)) => (Some(lng), Some(lat)),
        None => (None, None),
    };

    let sql = format!(
        "INSERT INTO orders_dispatch.orders (
            id, code, customer_id, preferred_mitra_id, service_code, variant_code, units,
            price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
            partner_commission_rp, promo_discount_rp, locked_total_rp, mitra_share_rp,
            start_code_4digit, district_code, location, dest_address_line, dest_district_code,
            dest_location, visit_date, visit_slot, search_expires_at, partner_gender,
            recipient_relation, intake_json
        ) VALUES (
            $29, $1, $2, $3, $4, $5, $6,
            $7, $8, 'SEARCHING', $9, $10,
            $11, $12, $13, $14,
            $15, $16, ST_SetSRID(ST_MakePoint($17, $18), 4326)::geography, $19, $20,
            CASE WHEN $21::double precision IS NOT NULL AND $22::double precision IS NOT NULL
                 THEN ST_SetSRID(ST_MakePoint($21, $22), 4326)::geography
                 ELSE NULL END,
            $23, $24, $25, $26, $27, $28
        )
        RETURNING {ORDER_COLUMNS}"
    );

    let row = sqlx::query_as::<_, OrderRow>(&sql)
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
        .bind(data.lng)
        .bind(data.lat)
        .bind(&data.dest_address_line)
        .bind(&data.dest_district_code)
        .bind(dest_lng)
        .bind(dest_lat)
        .bind(data.visit_date)
        .bind(&data.visit_slot)
        .bind(data.search_expires_at)
        .bind(&data.partner_gender)
        .bind(&data.recipient_relation)
        .bind(&data.intake_json)
        .bind(data.id)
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

pub async fn insert_offers_batch(
    pool: &PgPool,
    order_id: Uuid,
    mitra_ids: &[Uuid],
    expires_at: DateTime<Utc>,
) -> AppResult<Vec<OrderOfferRow>> {
    let mut created = Vec::with_capacity(mitra_ids.len());
    for &mitra_id in mitra_ids {
        let offer = sqlx::query_as::<_, OrderOfferRow>(
            "INSERT INTO orders_dispatch.order_offers (order_id, mitra_id, status, expires_at)
             VALUES ($1, $2, 'PENDING', $3)
             RETURNING id, order_id, mitra_id, status, expires_at",
        )
        .bind(order_id)
        .bind(mitra_id)
        .bind(expires_at)
        .fetch_one(pool)
        .await?;
        created.push(offer);
    }
    Ok(created)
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

pub async fn list_pending_offers_for_mitra(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<Vec<OrderOfferRow>> {
    let rows = sqlx::query_as::<_, OrderOfferRow>(
        "SELECT id, order_id, mitra_id, status, expires_at
         FROM orders_dispatch.order_offers
         WHERE mitra_id = $1 AND status = 'PENDING' AND expires_at > NOW()
         ORDER BY created_at DESC",
    )
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Penguncian atomik saat mitra menerima penawaran (`Atomic Accept Lock`).
/// Menjamin hanya tepat 1 mitra yang dapat mengambil 1 order walau 10+ request masuk di milidetik sama.
pub async fn accept_offer_atomic(
    pool: &PgPool,
    offer_id: Uuid,
    mitra_id: Uuid,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;

    let offer = sqlx::query_as::<_, OrderOfferRow>(
        "SELECT id, order_id, mitra_id, status, expires_at
         FROM orders_dispatch.order_offers
         WHERE id = $1 AND mitra_id = $2",
    )
    .bind(offer_id)
    .bind(mitra_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Penawaran order tidak ditemukan.".to_owned()))?;

    if offer.status != "PENDING" {
        return Err(AppError::Conflict(
            "Penawaran ini sudah tidak berlaku atau sudah diambil partner lain.".to_owned(),
        ));
    }
    if offer.expires_at < Utc::now() {
        return Err(AppError::Conflict(
            "Waktu penawaran order sudah habis.".to_owned(),
        ));
    }

    // Kunci parent (`orders`) lebih dulu sebelum child (`order_offers`) untuk mencegah deadlock.
    let update_sql = format!(
        "UPDATE orders_dispatch.orders
         SET status = 'ASSIGNED',
             mitra_id = $2,
             assigned_at = NOW(),
             updated_at = NOW()
         WHERE id = $1 AND status = 'SEARCHING'
         RETURNING {ORDER_COLUMNS}"
    );

    let updated = sqlx::query_as::<_, OrderRow>(&update_sql)
        .bind(offer.order_id)
        .bind(mitra_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::Conflict("Order baru saja diambil partner lain.".to_owned()))?;

    let accepted = sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'ACCEPTED', responded_at = NOW()
         WHERE id = $1 AND status = 'PENDING'",
    )
    .bind(offer.id)
    .execute(&mut *tx)
    .await?;

    if accepted.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Penawaran ini sudah tidak berlaku atau sudah diambil partner lain.".to_owned(),
        ));
    }

    sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'SUPERSEDED', responded_at = NOW()
         WHERE order_id = $1 AND id <> $2 AND status = 'PENDING'",
    )
    .bind(offer.order_id)
    .bind(offer.id)
    .execute(&mut *tx)
    .await?;

    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "ORDER_ASSIGNED",
        "CRITICAL",
        &serde_json::json!({
            "order_id": updated.id,
            "customer_id": updated.customer_id,
            "mitra_id": mitra_id,
        }),
    )
    .await?;

    tx.commit().await?;
    Ok(updated)
}

pub async fn decline_offer(
    pool: &PgPool,
    offer_id: Uuid,
    mitra_id: Uuid,
    reason: Option<&str>,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE orders_dispatch.order_offers
         SET status = 'DECLINED', decline_reason = $3, responded_at = NOW()
         WHERE id = $1 AND mitra_id = $2 AND status = 'PENDING'",
    )
    .bind(offer_id)
    .bind(mitra_id)
    .bind(reason)
    .execute(pool)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(
            "Penawaran order aktif tidak ditemukan.".to_owned(),
        ));
    }
    Ok(())
}

pub async fn advance_order_status(
    pool: &PgPool,
    order_id: Uuid,
    mitra_id: Uuid,
    from_status: &str,
    to_status: &str,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, order_id).await?;
    // Mitra tidak berangkat untuk uang yang belum pasti ada.
    if to_status == "ON_THE_WAY" && matches!(order.wallet_status.as_str(), "WAITING" | "SHORT") {
        return Err(AppError::Conflict(
            "Uang pesanan belum tertahan di DOKU Wallet pelanggan. Penahanan dimulai 3 jam sebelum jadwal. Coba lagi sebentar lagi, ya."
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
                "Masih ada biaya tambahan yang belum dijawab pelanggan. Minta persetujuan atau tarik pengajuannya dulu."
                    .to_owned(),
            ));
        }
    }
    let row = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders
         SET status = $4,
             departed_at = CASE WHEN $4 = 'ON_THE_WAY' THEN NOW() ELSE departed_at END,
             arrived_at = CASE WHEN $4 = 'ARRIVED' THEN NOW() ELSE arrived_at END,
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
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        AppError::Conflict("Status order sudah berubah atau bukan tugas kamu.".to_owned())
    })?;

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
    reason: &str,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;

    let row = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders
         SET status = 'SEARCHING',
             mitra_id = NULL,
             assigned_at = NULL,
             departed_at = NULL,
             search_expires_at = GREATEST(search_expires_at, NOW() + INTERVAL '30 minutes'),
             updated_at = NOW()
         WHERE id = $1 AND mitra_id = $2 AND status IN ('ASSIGNED', 'ON_THE_WAY')
         RETURNING {ORDER_COLUMNS}"
    ))
    .bind(order_id)
    .bind(mitra_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        AppError::Conflict("Order tidak dapat dilepas pada status saat ini.".to_owned())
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

    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "ORDER_RELEASED",
        "HIGH",
        &serde_json::json!({
            "order_id": order_id,
            "mitra_id": mitra_id,
        }),
    )
    .await?;

    tx.commit().await?;
    Ok(row)
}

pub struct CancelOrderUpdate {
    pub order_id: Uuid,
    /// Status saat biaya dihitung; pembatalan gagal bila status sudah berubah.
    pub from_status: String,
    pub cancelled_by: String,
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
             updated_at = NOW()
         WHERE id = $1 AND status = $6
           AND status IN ('SEARCHING', 'ASSIGNED', 'ON_THE_WAY', 'ARRIVED')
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
    catalog_pricing::release_promo_redemptions_tx(tx, &[input.order_id]).await?;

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
        }),
    )
    .await?;
    Ok(row)
}

pub async fn reschedule_order(
    pool: &PgPool,
    order_id: Uuid,
    customer_id: Uuid,
    visit_date: NaiveDate,
    visit_slot: &str,
    new_search_expiry: DateTime<Utc>,
) -> AppResult<OrderRow> {
    let row = sqlx::query_as::<_, OrderRow>(&format!(
        "UPDATE orders_dispatch.orders
         SET visit_date = $3,
             visit_slot = $4,
             search_expires_at = $5,
             rescheduled_at = NOW(),
             updated_at = NOW()
         WHERE id = $1
           AND customer_id = $2
           AND status IN ('SEARCHING', 'ASSIGNED')
           AND rescheduled_at IS NULL
         RETURNING {ORDER_COLUMNS}"
    ))
    .bind(order_id)
    .bind(customer_id)
    .bind(visit_date)
    .bind(visit_slot)
    .bind(new_search_expiry)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| {
        AppError::Conflict(
            "Jadwal hanya bisa diubah maksimal 1 kali saat order belum dimulai.".to_owned(),
        )
    })?;
    Ok(row)
}

pub async fn insert_order_photo(
    pool: &PgPool,
    order_id: Uuid,
    kind: &str,
    slot: &str,
    r2_key: &str,
) -> AppResult<OrderPhotoRow> {
    let row = sqlx::query_as::<_, OrderPhotoRow>(
        "INSERT INTO orders_dispatch.order_photos (order_id, kind, slot, r2_key)
         VALUES ($1, $2, $3, $4)
         RETURNING id, order_id, kind, slot, r2_key, ai_verdict, created_at",
    )
    .bind(order_id)
    .bind(kind)
    .bind(slot)
    .bind(r2_key)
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
) -> AppResult<OrderExtraRow> {
    let mut tx = pool.begin().await?;
    let order = lock_order_tx(&mut tx, order_id).await?;
    if order.mitra_id != Some(mitra_id) {
        return Err(AppError::Forbidden);
    }
    ensure_extras_open(&order)?;
    // NOTE: penarikan mitra juga tercatat `DECLINED`, jadi ikut dihitung.
    let proposed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM orders_dispatch.order_extras WHERE order_id = $1")
            .bind(order_id)
            .fetch_one(&mut *tx)
            .await?;
    if proposed >= MAX_EXTRAS_PER_ORDER {
        return Err(AppError::Conflict(format!(
            "Maksimal {MAX_EXTRAS_PER_ORDER} biaya tambahan per pesanan."
        )));
    }

    let extra = sqlx::query_as::<_, OrderExtraRow>(
        "INSERT INTO orders_dispatch.order_extras (order_id, description, amount_rp, photo_r2_key, status)
         VALUES ($1, $2, $3, $4, 'PENDING')
         RETURNING id, order_id, description, amount_rp, photo_r2_key, status, created_at",
    )
    .bind(order_id)
    .bind(description)
    .bind(amount_rp)
    .bind(photo_r2_key)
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
            "Biaya tambahan hanya dapat diproses saat mitra di lokasi atau sedang bekerja."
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
    tx.commit().await?;
    Ok(updated)
}

/// Menolak (pelanggan) atau menarik kembali (mitra) pengajuan biaya tambahan yang masih `PENDING`.
pub async fn decline_extra(
    pool: &PgPool,
    order_id: Uuid,
    extra_id: Uuid,
) -> AppResult<OrderExtraRow> {
    let mut tx = pool.begin().await?;
    lock_order_tx(&mut tx, order_id).await?;
    let extra = resolve_pending_extra_tx(&mut tx, order_id, extra_id, "DECLINED").await?;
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
         RETURNING id, order_id, description, amount_rp, photo_r2_key, status, created_at",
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
    .fetch_one(pool)
    .await
    .map_err(|err| match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            AppError::Conflict("Pesanan ini sudah pernah kamu nilai.".to_owned())
        }
        _ => AppError::Database(err),
    })?;
    Ok(id)
}

pub async fn insert_warranty_claim(
    pool: &PgPool,
    order_id: Uuid,
    mitra_id: Uuid,
    description: &str,
    photo_r2_keys: &[String],
) -> AppResult<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO orders_dispatch.warranty_claims (order_id, mitra_id, status, description, photo_r2_keys)
         VALUES ($1, $2, 'OPEN', $3, $4)
         RETURNING id",
    )
    .bind(order_id)
    .bind(mitra_id)
    .bind(description)
    .bind(photo_r2_keys)
    .fetch_one(pool)
    .await?;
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
             warranty_until = NOW() + ($2 * INTERVAL '1 day'),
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
    catalog_pricing::mark_promo_redemption_used_tx(tx, order.id, order.promo_discount_rp).await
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

/// Sweeper latar (`E2-4`): menandai order `SEARCHING` yang sudah melewati `search_expires_at` menjadi `EXPIRED`.
pub async fn expire_stale_searching_orders(pool: &PgPool) -> AppResult<u64> {
    let mut tx = pool.begin().await?;

    let expired_ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE orders_dispatch.orders
         SET status = 'EXPIRED', updated_at = NOW()
         WHERE status = 'SEARCHING' AND search_expires_at < NOW()
         RETURNING id",
    )
    .fetch_all(&mut *tx)
    .await?;

    if !expired_ids.is_empty() {
        catalog_pricing::release_promo_redemptions_tx(&mut tx, &expired_ids).await?;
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
    Ok(expired_ids.len() as u64)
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

/// Order `SEARCHING` yang tidak lagi memiliki penawaran aktif (ditolak, kedaluwarsa, atau dilepas mitra).
#[derive(Debug, Clone, FromRow)]
pub struct UndispatchedOrderRow {
    pub id: Uuid,
    pub service_code: String,
    pub district_code: String,
    pub lat: f64,
    pub lng: f64,
    pub partner_gender: Option<String>,
}

pub async fn list_undispatched_orders(
    pool: &PgPool,
    only_order: Option<Uuid>,
) -> AppResult<Vec<UndispatchedOrderRow>> {
    let rows = sqlx::query_as::<_, UndispatchedOrderRow>(
        "SELECT o.id, o.service_code, o.district_code,
                ST_Y(o.location::geometry) AS lat, ST_X(o.location::geometry) AS lng,
                o.partner_gender
         FROM orders_dispatch.orders o
         WHERE o.status = 'SEARCHING' AND o.search_expires_at > NOW()
           AND ($1::uuid IS NULL OR o.id = $1)
           AND NOT EXISTS (
               SELECT 1 FROM orders_dispatch.order_offers f
               WHERE f.order_id = o.id AND f.status = 'PENDING' AND f.expires_at > NOW()
           )
         ORDER BY o.created_at ASC
         LIMIT 100",
    )
    .bind(only_order)
    .fetch_all(pool)
    .await?;
    Ok(rows)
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

/// Mencatat kode mulai yang salah; setelah 5 kali salah kode dikunci 10 menit.
pub async fn record_start_code_failure(pool: &PgPool, order_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE orders_dispatch.orders
         SET start_code_locked_until = CASE WHEN start_code_failed_attempts >= 4
                 THEN NOW() + INTERVAL '10 minutes' ELSE start_code_locked_until END,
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
         SET wallet_status = $2, wallet_next_at = $3, updated_at = NOW()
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
