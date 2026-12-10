use chrono::{DateTime, Utc};
use serde_json::Value;
use shared::AppResult;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct OrderMessageRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub sender_role: String,
    pub body_masked: String,
    pub contact_flagged: bool,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct NotificationRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub audience: String,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub data_json: Value,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub async fn insert_order_message(
    pool: &PgPool,
    order_id: Uuid,
    sender_role: &str,
    body_masked: &str,
    contact_flagged: bool,
) -> AppResult<OrderMessageRow> {
    let row = sqlx::query_as::<_, OrderMessageRow>(
        "INSERT INTO realtime_comms.order_messages (order_id, sender_role, body_masked, contact_flagged)
         VALUES ($1, $2, $3, $4)
         RETURNING id, order_id, sender_role, body_masked, contact_flagged, read_at, created_at",
    )
    .bind(order_id)
    .bind(sender_role)
    .bind(body_masked)
    .bind(contact_flagged)
    .fetch_one(pool)
    .await?;

    Ok(row)
}

pub async fn list_order_messages(pool: &PgPool, order_id: Uuid) -> AppResult<Vec<OrderMessageRow>> {
    let rows = sqlx::query_as::<_, OrderMessageRow>(
        "SELECT id, order_id, sender_role, body_masked, contact_flagged, read_at, created_at
         FROM realtime_comms.order_messages
         WHERE order_id = $1
         ORDER BY created_at ASC
         LIMIT 200",
    )
    .bind(order_id)
    .fetch_all(pool)
    .await?;

    Ok(rows)
}

pub async fn insert_notification(
    pool: &PgPool,
    account_id: Uuid,
    audience: &str,
    title: &str,
    body: &str,
    kind: &str,
    data_json: &Value,
) -> AppResult<NotificationRow> {
    let row = sqlx::query_as::<_, NotificationRow>(
        "INSERT INTO realtime_comms.notifications (account_id, audience, title, body, kind, data_json)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, account_id, audience, title, body, kind, data_json, read_at, created_at",
    )
    .bind(account_id)
    .bind(audience)
    .bind(title)
    .bind(body)
    .bind(kind)
    .bind(data_json)
    .fetch_one(pool)
    .await?;

    Ok(row)
}

pub async fn list_notifications(
    pool: &PgPool,
    account_id: Uuid,
) -> AppResult<Vec<NotificationRow>> {
    let rows = sqlx::query_as::<_, NotificationRow>(
        "SELECT id, account_id, audience, title, body, kind, data_json, read_at, created_at
         FROM realtime_comms.notifications
         WHERE account_id = $1
         ORDER BY created_at DESC
         LIMIT 100",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;

    Ok(rows)
}

pub async fn mark_notification_read(
    pool: &PgPool,
    account_id: Uuid,
    notification_id: Uuid,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE realtime_comms.notifications
         SET read_at = COALESCE(read_at, NOW())
         WHERE id = $1 AND account_id = $2",
    )
    .bind(notification_id)
    .bind(account_id)
    .execute(pool)
    .await?;

    Ok(res.rows_affected() > 0)
}
