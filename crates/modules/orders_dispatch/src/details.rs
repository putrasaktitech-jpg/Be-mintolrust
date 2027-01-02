//! Semua yang tampil bersama satu pesanan, dibaca sekaligus untuk banyak pesanan.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use shared::AppResult;
use sqlx::{FromRow, PgPool, postgres::PgRow};
use uuid::Uuid;

use crate::{
    damage::{DAMAGE_COLUMNS, DamageRow},
    repo::{OrderExtraRow, OrderPhotoRow, OrderRow},
};

#[derive(Debug, Clone, FromRow)]
pub struct RatingRow {
    pub order_id: Uuid,
    pub stars: i32,
    pub kebersihan: i32,
    pub ketepatan: i32,
    pub komunikasi: i32,
    pub harga: i32,
    pub tags: Vec<String>,
    pub comment: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct WarrantyClaimRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub mitra_id: Uuid,
    pub status: String,
    pub description: String,
    pub photo_media_ids: Vec<Uuid>,
    pub visit_date: Option<NaiveDate>,
    pub visit_slot: Option<String>,
    pub preferred_slots: Vec<String>,
    pub mitra_note: Option<String>,
    pub escalation_reason: Option<String>,
    pub customer_confirmed_at: Option<DateTime<Utc>>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl WarrantyClaimRow {
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "OPEN" | "SCHEDULED" | "ESCALATED")
    }
}

#[derive(Debug, Clone)]
pub struct OrderDetails {
    pub order: OrderRow,
    pub extras: Vec<OrderExtraRow>,
    pub photos: Vec<OrderPhotoRow>,
    pub rating: Option<RatingRow>,
    /// Klaim terbaru.
    pub claim: Option<WarrantyClaimRow>,
    /// Laporan kerusakan terbaru.
    pub damage: Option<DamageRow>,
    pub offers_count: i64,
    /// Mitra terakhir yang melepas pesanan ini.
    pub released_at: Option<DateTime<Utc>>,
}

pub const CLAIM_COLUMNS: &str = "id, order_id, mitra_id, status, description, photo_media_ids,
    visit_date, visit_slot, preferred_slots, mitra_note, escalation_reason, customer_confirmed_at,
    resolved_at, created_at";

/// Urutannya mengikuti `orders`.
pub async fn load_details(pool: &PgPool, orders: Vec<OrderRow>) -> AppResult<Vec<OrderDetails>> {
    let ids: Vec<Uuid> = orders.iter().map(|o| o.id).collect();
    let extras: Vec<OrderExtraRow> = rows(
        pool,
        "SELECT id, order_id, description, amount_rp, photo_r2_key, photo_media_id, status,
                created_at
         FROM orders_dispatch.order_extras
         WHERE order_id = ANY($1) AND status <> 'WITHDRAWN' ORDER BY created_at",
        &ids,
    )
    .await?;
    let photos: Vec<OrderPhotoRow> = rows(
        pool,
        "SELECT id, order_id, kind, slot, r2_key, media_id, ai_verdict, created_at
         FROM orders_dispatch.order_photos WHERE order_id = ANY($1) ORDER BY created_at",
        &ids,
    )
    .await?;
    let ratings: Vec<RatingRow> = rows(
        pool,
        "SELECT order_id, stars, kebersihan, ketepatan, komunikasi, harga, tags, comment
         FROM orders_dispatch.order_ratings WHERE order_id = ANY($1)",
        &ids,
    )
    .await?;
    let claims: Vec<WarrantyClaimRow> = rows(
        pool,
        &format!(
            "SELECT DISTINCT ON (order_id) {CLAIM_COLUMNS}
             FROM orders_dispatch.warranty_claims WHERE order_id = ANY($1)
             ORDER BY order_id, created_at DESC"
        ),
        &ids,
    )
    .await?;
    let damages: Vec<DamageRow> = rows(
        pool,
        &format!(
            "SELECT DISTINCT ON (order_id) {DAMAGE_COLUMNS}
             FROM orders_dispatch.damage_reports WHERE order_id = ANY($1)
             ORDER BY order_id, created_at DESC"
        ),
        &ids,
    )
    .await?;
    let offers: Vec<(Uuid, i64)> = rows(
        pool,
        "SELECT order_id, COUNT(*) FROM orders_dispatch.order_offers
         WHERE order_id = ANY($1) GROUP BY order_id",
        &ids,
    )
    .await?;
    let releases: Vec<(Uuid, DateTime<Utc>)> = rows(
        pool,
        "SELECT order_id, MAX(created_at) FROM orders_dispatch.job_releases
         WHERE order_id = ANY($1) GROUP BY order_id",
        &ids,
    )
    .await?;

    let mut extras_of: HashMap<Uuid, Vec<OrderExtraRow>> = HashMap::new();
    for extra in extras {
        extras_of.entry(extra.order_id).or_default().push(extra);
    }
    let mut photos_of: HashMap<Uuid, Vec<OrderPhotoRow>> = HashMap::new();
    for photo in photos {
        photos_of.entry(photo.order_id).or_default().push(photo);
    }
    let mut rating_of: HashMap<Uuid, RatingRow> =
        ratings.into_iter().map(|r| (r.order_id, r)).collect();
    let mut claim_of: HashMap<Uuid, WarrantyClaimRow> =
        claims.into_iter().map(|c| (c.order_id, c)).collect();
    let mut damage_of: HashMap<Uuid, DamageRow> =
        damages.into_iter().map(|d| (d.order_id, d)).collect();
    let offers_of: HashMap<Uuid, i64> = offers.into_iter().collect();
    let released_of: HashMap<Uuid, DateTime<Utc>> = releases.into_iter().collect();

    Ok(orders
        .into_iter()
        .map(|order| OrderDetails {
            extras: extras_of.remove(&order.id).unwrap_or_default(),
            photos: photos_of.remove(&order.id).unwrap_or_default(),
            rating: rating_of.remove(&order.id),
            claim: claim_of.remove(&order.id),
            damage: damage_of.remove(&order.id),
            offers_count: offers_of.get(&order.id).copied().unwrap_or(0),
            released_at: released_of.get(&order.id).copied(),
            order,
        })
        .collect())
}

#[derive(Debug, Clone, FromRow)]
pub struct PartnerRating {
    pub average: f64,
    pub count: i64,
}

/// `None` sebelum ada penilaian.
pub async fn partner_rating(pool: &PgPool, mitra_id: Uuid) -> AppResult<Option<PartnerRating>> {
    let rating = sqlx::query_as(
        "SELECT AVG(stars)::float8 AS average, COUNT(*) AS count
         FROM orders_dispatch.order_ratings WHERE mitra_id = $1 HAVING COUNT(*) > 0",
    )
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    Ok(rating)
}

async fn rows<T>(pool: &PgPool, sql: &str, ids: &[Uuid]) -> AppResult<Vec<T>>
where
    T: for<'r> FromRow<'r, PgRow> + Send + Unpin,
{
    Ok(sqlx::query_as(sql).bind(ids).fetch_all(pool).await?)
}
