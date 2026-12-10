use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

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

const ORDER_SELECT: &str = "
    SELECT id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
           units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
           partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
           mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
           safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
           visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
           warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
           paid_at, cancelled_at, cancelled_by, created_at
    FROM orders_dispatch.orders
";

pub async fn has_unpaid_cancellation_fee(pool: &PgPool, customer_id: Uuid) -> AppResult<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM orders_dispatch.orders
            WHERE customer_id = $1
              AND cancellation_fee_waived = FALSE
              AND cancellation_fee_rp > cancellation_fee_paid_rp
        )",
    )
    .bind(customer_id)
    .fetch_one(pool)
    .await?;
    Ok(exists)
}

pub async fn count_customer_cancellations(pool: &PgPool, customer_id: Uuid) -> AppResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.orders
         WHERE customer_id = $1 AND status = 'CANCELLED' AND cancelled_by = 'CUSTOMER'",
    )
    .bind(customer_id)
    .fetch_one(pool)
    .await?;
    Ok(count)
}

pub async fn insert_order_with_outbox(pool: &PgPool, data: &NewOrderInsert) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;

    let (dest_lng, dest_lat) = match data.dest_lat_lng {
        Some((lat, lng)) => (Some(lng), Some(lat)),
        None => (None, None),
    };

    let sql = "INSERT INTO orders_dispatch.orders (
            code, customer_id, preferred_mitra_id, service_code, variant_code, units,
            price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
            partner_commission_rp, promo_discount_rp, locked_total_rp, mitra_share_rp,
            start_code_4digit, district_code, location, dest_address_line, dest_district_code,
            dest_location, visit_date, visit_slot, search_expires_at, partner_gender,
            recipient_relation, intake_json
        ) VALUES (
            $1, $2, $3, $4, $5, $6,
            $7, $8, 'SEARCHING', $9, $10,
            $11, $12, $13, $14,
            $15, $16, ST_SetSRID(ST_MakePoint($17, $18), 4326)::geography, $19, $20,
            CASE WHEN $21::double precision IS NOT NULL AND $22::double precision IS NOT NULL
                 THEN ST_SetSRID(ST_MakePoint($21, $22), 4326)::geography
                 ELSE NULL END,
            $23, $24, $25, $26, $27, $28
        )
        RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                  units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                  partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                  mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                  safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                  visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                  warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                  paid_at, cancelled_at, cancelled_by, created_at";

    let row = sqlx::query_as::<_, OrderRow>(sql)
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
        .fetch_one(&mut *tx)
        .await?;

    trust_ops::insert_outbox_event_tx(
        &mut tx,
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

    tx.commit().await?;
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
    let sql = format!("{ORDER_SELECT} WHERE id = $1");
    let row = sqlx::query_as::<_, OrderRow>(&sql)
        .bind(order_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub async fn list_customer_orders(pool: &PgPool, customer_id: Uuid) -> AppResult<Vec<OrderRow>> {
    let sql = format!("{ORDER_SELECT} WHERE customer_id = $1 ORDER BY created_at DESC LIMIT 50");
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
    let update_sql = "UPDATE orders_dispatch.orders
         SET status = 'ASSIGNED',
             mitra_id = $2,
             assigned_at = NOW(),
             updated_at = NOW()
         WHERE id = $1 AND status = 'SEARCHING'
         RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                   units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                   partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                   mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                   safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                   visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                   warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                   paid_at, cancelled_at, cancelled_by, created_at";

    let updated = sqlx::query_as::<_, OrderRow>(update_sql)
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
    let row = sqlx::query_as::<_, OrderRow>(
        "UPDATE orders_dispatch.orders
         SET status = $4,
             departed_at = CASE WHEN $4 = 'ON_THE_WAY' THEN NOW() ELSE departed_at END,
             arrived_at = CASE WHEN $4 = 'ARRIVED' THEN NOW() ELSE arrived_at END,
             started_at = CASE WHEN $4 = 'IN_PROGRESS' THEN NOW() ELSE started_at END,
             work_done_at = CASE WHEN $4 = 'AWAITING_PAYMENT' THEN NOW() ELSE work_done_at END,
             updated_at = NOW()
         WHERE id = $1 AND mitra_id = $2 AND status = $3
         RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                   units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                   partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                   mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                   safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                   visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                   warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                   paid_at, cancelled_at, cancelled_by, created_at",
    )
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

    let row = sqlx::query_as::<_, OrderRow>(
        "UPDATE orders_dispatch.orders
         SET status = 'SEARCHING',
             mitra_id = NULL,
             assigned_at = NULL,
             departed_at = NULL,
             updated_at = NOW()
         WHERE id = $1 AND mitra_id = $2 AND status IN ('ASSIGNED', 'ON_THE_WAY')
         RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                   units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                   partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                   mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                   safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                   visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                   warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                   paid_at, cancelled_at, cancelled_by, created_at",
    )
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

pub async fn cancel_order(
    pool: &PgPool,
    order_id: Uuid,
    cancelled_by: &str,
    fee_rp: i64,
    waived: bool,
    safety_compensation_rp: i64,
) -> AppResult<OrderRow> {
    let mut tx = pool.begin().await?;

    let row = sqlx::query_as::<_, OrderRow>(
        "UPDATE orders_dispatch.orders
         SET status = 'CANCELLED',
             cancellation_fee_rp = $2,
             cancellation_fee_waived = $3,
             safety_compensation_rp = $4,
             cancelled_at = NOW(),
             cancelled_by = $5,
             updated_at = NOW()
         WHERE id = $1 AND status IN ('SEARCHING', 'ASSIGNED', 'ON_THE_WAY', 'ARRIVED')
         RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                   units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                   partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                   mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                   safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                   visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                   warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                   paid_at, cancelled_at, cancelled_by, created_at",
    )
    .bind(order_id)
    .bind(fee_rp)
    .bind(waived)
    .bind(safety_compensation_rp)
    .bind(cancelled_by)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        AppError::Conflict("Order sudah tidak berada pada status yang bisa dibatalkan.".to_owned())
    })?;

    trust_ops::insert_outbox_event_tx(
        &mut tx,
        "ORDER_CANCELLED",
        "CRITICAL",
        &serde_json::json!({
            "order_id": row.id,
            "customer_id": row.customer_id,
            "mitra_id": row.mitra_id,
            "cancelled_by": cancelled_by,
            "cancellation_fee_rp": fee_rp,
        }),
    )
    .await?;

    tx.commit().await?;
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
    let row = sqlx::query_as::<_, OrderRow>(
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
         RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                   units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                   partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                   mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                   safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                   visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                   warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                   paid_at, cancelled_at, cancelled_by, created_at",
    )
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
    description: &str,
    amount_rp: i64,
    photo_r2_key: Option<&str>,
) -> AppResult<OrderExtraRow> {
    let mut tx = pool.begin().await?;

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
            "extra_id": extra.id,
            "amount_rp": amount_rp,
        }),
    )
    .await?;

    tx.commit().await?;
    Ok(extra)
}

pub async fn approve_extra_tx(
    pool: &PgPool,
    order_id: Uuid,
    extra_id: Uuid,
    extra_commission_rp: i64,
    is_inspection: bool,
) -> AppResult<(OrderExtraRow, OrderRow)> {
    let mut tx = pool.begin().await?;

    let extra = sqlx::query_as::<_, OrderExtraRow>(
        "UPDATE orders_dispatch.order_extras
         SET status = 'APPROVED', updated_at = NOW()
         WHERE id = $1 AND order_id = $2 AND status = 'PENDING'
         RETURNING id, order_id, description, amount_rp, photo_r2_key, status, created_at",
    )
    .bind(extra_id)
    .bind(order_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        AppError::Conflict(
            "Pengajuan biaya tambahan tidak ditemukan atau sudah diproses.".to_owned(),
        )
    })?;

    let mitra_extra_share = extra.amount_rp - extra_commission_rp;

    let order = if is_inspection {
        // Aturan inspeksi: biaya cek awal gugur menjadi Rp0 saat perbaikan disetujui pelanggan.
        sqlx::query_as::<_, OrderRow>(
            "UPDATE orders_dispatch.orders
             SET subtotal_rp = 0,
                 partner_commission_rp = 0,
                 extras_total_rp = extras_total_rp + $2,
                 locked_total_rp = app_fee_rp + extras_total_rp + $2 - promo_discount_rp,
                 mitra_share_rp = (extras_total_rp + $2) - ((extras_total_rp + $2) * 5 / 100),
                 updated_at = NOW()
             WHERE id = $1
             RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                       units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                       partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                       mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                       safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                       visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                       warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                       paid_at, cancelled_at, cancelled_by, created_at",
        )
        .bind(order_id)
        .bind(extra.amount_rp)
        .fetch_one(&mut *tx)
        .await?
    } else {
        sqlx::query_as::<_, OrderRow>(
            "UPDATE orders_dispatch.orders
             SET extras_total_rp = extras_total_rp + $2,
                 locked_total_rp = locked_total_rp + $2,
                 mitra_share_rp = mitra_share_rp + $3,
                 updated_at = NOW()
             WHERE id = $1
             RETURNING id, code, customer_id, mitra_id, preferred_mitra_id, service_code, variant_code,
                       units, price_per_unit_rp, items_json, status, subtotal_rp, app_fee_rp,
                       partner_commission_rp, promo_discount_rp, extras_total_rp, locked_total_rp,
                       mitra_share_rp, cancellation_fee_rp, cancellation_fee_paid_rp, cancellation_fee_waived,
                       safety_compensation_rp, tip_rp, tip_paid_at, start_code_4digit, district_code,
                       visit_date, visit_slot, rescheduled_at, search_expires_at, partner_gender,
                       warranty_until, assigned_at, departed_at, arrived_at, started_at, work_done_at,
                       paid_at, cancelled_at, cancelled_by, created_at",
        )
        .bind(order_id)
        .bind(extra.amount_rp)
        .bind(mitra_extra_share)
        .fetch_one(&mut *tx)
        .await?
    };

    tx.commit().await?;
    Ok((extra, order))
}

pub async fn decline_extra(
    pool: &PgPool,
    order_id: Uuid,
    extra_id: Uuid,
) -> AppResult<OrderExtraRow> {
    let extra = sqlx::query_as::<_, OrderExtraRow>(
        "UPDATE orders_dispatch.order_extras
         SET status = 'DECLINED', updated_at = NOW()
         WHERE id = $1 AND order_id = $2 AND status = 'PENDING'
         RETURNING id, order_id, description, amount_rp, photo_r2_key, status, created_at",
    )
    .bind(extra_id)
    .bind(order_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| {
        AppError::Conflict(
            "Pengajuan biaya tambahan tidak ditemukan atau sudah diproses.".to_owned(),
        )
    })?;
    Ok(extra)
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
    .await?;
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
pub async fn mark_order_completed_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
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
    .bind(order_id)
    .bind(warranty_days)
    .execute(&mut **tx)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Order tidak dalam status menunggu pembayaran.".to_owned(),
        ));
    }
    Ok(())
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
