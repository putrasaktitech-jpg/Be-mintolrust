//! Pengumuman dan pelatihan dari tim Mintol untuk semua mitra.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Post {
    pub id: Uuid,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub duration_minutes: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub read_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewPost {
    /// `PENGUMUMAN` atau `PELATIHAN`.
    pub kind: String,
    pub title: String,
    pub body: String,
    pub duration_minutes: Option<i32>,
}

pub async fn list_posts(pool: &PgPool, mitra_id: Uuid, kind: &str) -> AppResult<Vec<Post>> {
    let rows = sqlx::query_as(
        "SELECT p.id, p.kind, p.title, p.body, p.duration_minutes, p.created_at, r.read_at
         FROM partner.mitra_posts p
         LEFT JOIN partner.mitra_post_reads r ON r.post_id = p.id AND r.mitra_id = $1
         WHERE p.kind = $2 AND p.archived_at IS NULL
         ORDER BY p.created_at DESC LIMIT 50",
    )
    .bind(mitra_id)
    .bind(kind)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn count_unread_announcements(pool: &PgPool, mitra_id: Uuid) -> AppResult<i64> {
    let count = sqlx::query_scalar(
        "SELECT COUNT(*) FROM partner.mitra_posts p
         WHERE p.kind = 'PENGUMUMAN' AND p.archived_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM partner.mitra_post_reads r
                           WHERE r.post_id = p.id AND r.mitra_id = $1)",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    Ok(count)
}

pub async fn mark_read(pool: &PgPool, mitra_id: Uuid, post_id: Uuid) -> AppResult<()> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM partner.mitra_posts WHERE id = $1 AND archived_at IS NULL)",
    )
    .bind(post_id)
    .fetch_one(pool)
    .await?;
    if !exists {
        return Err(AppError::NotFound("Konten tidak ditemukan.".to_owned()));
    }
    sqlx::query(
        "INSERT INTO partner.mitra_post_reads (post_id, mitra_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(post_id)
    .bind(mitra_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn create_post(pool: &PgPool, admin_id: Uuid, post: &NewPost) -> AppResult<Uuid> {
    let (title, body) = (post.title.trim(), post.body.trim());
    if !matches!(post.kind.as_str(), "PENGUMUMAN" | "PELATIHAN")
        || !(3..=120).contains(&title.chars().count())
        || !(3..=5_000).contains(&body.chars().count())
        || post.duration_minutes.is_some_and(|m| m <= 0)
    {
        return Err(AppError::Validation(
            "Isi jenis (PENGUMUMAN/PELATIHAN), judul 3–120 huruf, dan isi 3–5.000 huruf."
                .to_owned(),
        ));
    }
    let id = sqlx::query_scalar(
        "INSERT INTO partner.mitra_posts (kind, title, body, duration_minutes, created_by)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(&post.kind)
    .bind(title)
    .bind(body)
    .bind(post.duration_minutes)
    .bind(admin_id)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn archive_post(pool: &PgPool, post_id: Uuid) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE partner.mitra_posts SET archived_at = NOW() WHERE id = $1 AND archived_at IS NULL",
    )
    .bind(post_id)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound("Konten tidak ditemukan.".to_owned()));
    }
    Ok(())
}
