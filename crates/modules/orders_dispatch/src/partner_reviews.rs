//! Catatan kerja dan ulasan mitra yang boleh dilihat pelanggan.

use chrono::{DateTime, Utc};
use shared::AppResult;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// Pesanan dari pelanggan yang sama dihitung paling banyak sekian per bulan, supaya akun teman
/// tidak bisa menggelembungkan angka mitra.
const MAX_COUNTED_PER_CUSTOMER_MONTH: i64 = 2;
const TOP_TAGS: i64 = 6;
const RECENT_REVIEWS: i64 = 10;

#[derive(Debug, Clone, FromRow)]
pub struct RatingSummary {
    pub average: Option<f64>,
    pub count: i64,
    pub kebersihan: Option<f64>,
    pub ketepatan: Option<f64>,
    pub komunikasi: Option<f64>,
    pub harga: Option<f64>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReviewRow {
    pub stars: i32,
    pub tags: Vec<String>,
    pub comment: String,
    pub contact_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct TrackRecord {
    pub jobs_done: i64,
    /// Satu penilaian terbaru per pelanggan.
    pub rating: RatingSummary,
}

pub async fn track_record(pool: &PgPool, mitra_id: Uuid) -> AppResult<TrackRecord> {
    let jobs_done = sqlx::query_scalar(
        "SELECT COALESCE(SUM(LEAST(n, $2)), 0)::bigint FROM (
             SELECT COUNT(*) AS n FROM orders_dispatch.orders
             WHERE mitra_id = $1 AND status = 'COMPLETED'
             GROUP BY customer_id, date_trunc('month', paid_at AT TIME ZONE 'Asia/Jakarta')) m",
    )
    .bind(mitra_id)
    .bind(MAX_COUNTED_PER_CUSTOMER_MONTH)
    .fetch_one(pool)
    .await?;
    let rating = sqlx::query_as(
        "SELECT ROUND(AVG(stars), 1)::float8 AS average, COUNT(*) AS count,
                ROUND(AVG(kebersihan), 1)::float8 AS kebersihan,
                ROUND(AVG(ketepatan), 1)::float8 AS ketepatan,
                ROUND(AVG(komunikasi), 1)::float8 AS komunikasi,
                ROUND(AVG(harga), 1)::float8 AS harga
         FROM (
             SELECT DISTINCT ON (o.customer_id) r.*
             FROM orders_dispatch.order_ratings r
             JOIN orders_dispatch.orders o ON o.id = r.order_id
             WHERE r.mitra_id = $1 ORDER BY o.customer_id, r.created_at DESC) latest",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    Ok(TrackRecord { jobs_done, rating })
}

/// Pujian yang paling sering dipilih pelanggan.
pub async fn top_tags(pool: &PgPool, mitra_id: Uuid) -> AppResult<Vec<(String, i64)>> {
    let rows = sqlx::query_as(
        "SELECT tag, COUNT(*) FROM orders_dispatch.order_ratings, UNNEST(tags) AS tag
         WHERE mitra_id = $1 GROUP BY tag ORDER BY COUNT(*) DESC, tag LIMIT $2",
    )
    .bind(mitra_id)
    .bind(TOP_TAGS)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn recent_reviews(pool: &PgPool, mitra_id: Uuid) -> AppResult<Vec<ReviewRow>> {
    let rows = sqlx::query_as(
        "SELECT r.stars, r.tags, r.comment, o.contact_name, r.created_at
         FROM orders_dispatch.order_ratings r
         JOIN orders_dispatch.orders o ON o.id = r.order_id
         WHERE r.mitra_id = $1 ORDER BY r.created_at DESC LIMIT $2",
    )
    .bind(mitra_id)
    .bind(RECENT_REVIEWS)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
