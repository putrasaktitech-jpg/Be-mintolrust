//! Laporan ke tim Mintol dari pelanggan dan mitra, beserta balasannya.

use chrono::{DateTime, Utc};
use serde::Serialize;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::repo::{
    AccountNotice, insert_account_notice_tx, insert_admin_audit_log_tx, open_support_ticket_tx,
};

pub const CATEGORIES: [&str; 6] = [
    "KEAMANAN",
    "PEMBAYARAN",
    "TEKNISI",
    "PELANGGAN",
    "APLIKASI",
    "LAINNYA",
];
const TICKETS_PER_HOUR: i64 = 5;
const MESSAGES_PER_HOUR: i64 = 20;
const MINE_LIMIT: i64 = 30;
const QUEUE_LIMIT: i64 = 100;

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TicketMessage {
    pub from_admin: bool,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Ticket {
    pub id: Uuid,
    pub order_id: Option<Uuid>,
    pub category: String,
    pub message: String,
    /// Jawaban terakhir tim Mintol.
    pub reply: Option<String>,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub thread: Vec<TicketMessage>,
}

#[derive(FromRow)]
struct TicketRow {
    id: Uuid,
    account_id: Uuid,
    audience: String,
    order_id: Option<Uuid>,
    category: String,
    subject: String,
    created_at: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct MessageRow {
    ticket_id: Uuid,
    sender_role: String,
    body: String,
    created_at: DateTime<Utc>,
}

const TICKET_SQL: &str = "SELECT id, account_id, audience, order_id, category, subject, created_at,
                                 resolved_at
                          FROM trust_ops.support_tickets";

fn missing() -> AppError {
    AppError::NotFound("Laporan tidak ditemukan.".to_owned())
}

fn checked(text: &str, min: usize, max: usize) -> AppResult<&str> {
    let text = text.trim();
    if (min..=max).contains(&text.chars().count()) {
        Ok(text)
    } else {
        Err(AppError::Validation(format!("Tulis {min}–{max} karakter.")))
    }
}

async fn with_threads(pool: &PgPool, rows: Vec<TicketRow>) -> AppResult<Vec<Ticket>> {
    let ids: Vec<Uuid> = rows.iter().map(|t| t.id).collect();
    let messages: Vec<MessageRow> = sqlx::query_as(
        "SELECT ticket_id, sender_role, body, created_at FROM trust_ops.support_messages
         WHERE ticket_id = ANY($1) ORDER BY created_at",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|t| {
            let mut thread = vec![TicketMessage {
                from_admin: false,
                body: t.subject.clone(),
                created_at: t.created_at,
            }];
            let of_ticket = messages.iter().filter(|m| m.ticket_id == t.id);
            thread.extend(of_ticket.map(|m| TicketMessage {
                from_admin: m.sender_role != "USER",
                body: m.body.clone(),
                created_at: m.created_at,
            }));
            Ticket {
                reply: thread
                    .iter()
                    .rev()
                    .find(|m| m.from_admin)
                    .map(|m| m.body.clone()),
                id: t.id,
                order_id: t.order_id,
                category: t.category,
                message: t.subject,
                created_at: t.created_at,
                resolved_at: t.resolved_at,
                thread,
            }
        })
        .collect())
}

async fn find_row(pool: &PgPool, ticket_id: Uuid) -> AppResult<TicketRow> {
    sqlx::query_as(&format!("{TICKET_SQL} WHERE id = $1"))
        .bind(ticket_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(missing)
}

async fn show(pool: &PgPool, ticket_id: Uuid) -> AppResult<Ticket> {
    let row = find_row(pool, ticket_id).await?;
    with_threads(pool, vec![row])
        .await?
        .pop()
        .ok_or_else(missing)
}

/// Pemanggil memastikan `order_id` memang milik akun ini.
pub async fn open_ticket(
    pool: &PgPool,
    account_id: Uuid,
    audience: &str,
    category: &str,
    message: &str,
    order_id: Option<Uuid>,
) -> AppResult<Ticket> {
    if !CATEGORIES.contains(&category) {
        return Err(AppError::Validation("Pilih jenis masalahnya.".to_owned()));
    }
    let message = checked(message, 10, 1000)?;
    let recent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM trust_ops.support_tickets
         WHERE account_id = $1 AND created_at > NOW() - INTERVAL '1 hour'",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    if recent >= TICKETS_PER_HOUR {
        return Err(AppError::RateLimited);
    }
    let mut tx = pool.begin().await?;
    let id =
        open_support_ticket_tx(&mut tx, account_id, audience, order_id, category, message).await?;
    tx.commit().await?;
    show(pool, id).await
}

pub async fn list_mine(pool: &PgPool, account_id: Uuid, audience: &str) -> AppResult<Vec<Ticket>> {
    let rows = sqlx::query_as(&format!(
        "{TICKET_SQL} WHERE account_id = $1 AND audience = $2 ORDER BY created_at DESC LIMIT $3"
    ))
    .bind(account_id)
    .bind(audience)
    .bind(MINE_LIMIT)
    .fetch_all(pool)
    .await?;
    with_threads(pool, rows).await
}

/// Membalas jawaban tim Mintol; laporannya masuk antrean lagi.
pub async fn follow_up(
    pool: &PgPool,
    account_id: Uuid,
    audience: &str,
    ticket_id: Uuid,
    body: &str,
) -> AppResult<Ticket> {
    let body = checked(body, 2, 1000)?;
    let ticket = find_row(pool, ticket_id).await?;
    if ticket.account_id != account_id || ticket.audience != audience {
        return Err(missing());
    }
    let recent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM trust_ops.support_messages
         WHERE sender_id = $1 AND sender_role = 'USER' AND created_at > NOW() - INTERVAL '1 hour'",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    if recent >= MESSAGES_PER_HOUR {
        return Err(AppError::RateLimited);
    }
    let mut tx = pool.begin().await?;
    let reopened = sqlx::query(
        "UPDATE trust_ops.support_tickets
         SET status = 'OPEN', resolved_at = NULL, updated_at = NOW()
         WHERE id = $1 AND resolved_at IS NOT NULL",
    )
    .bind(ticket_id)
    .execute(&mut *tx)
    .await?;
    if reopened.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Laporan ini masih menunggu jawaban tim Mintol.".to_owned(),
        ));
    }
    insert_message_tx(&mut tx, ticket_id, account_id, "USER", body).await?;
    tx.commit().await?;
    show(pool, ticket_id).await
}

async fn insert_message_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ticket_id: Uuid,
    sender_id: Uuid,
    role: &str,
    body: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO trust_ops.support_messages (ticket_id, sender_id, sender_role, body)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(ticket_id)
    .bind(sender_id)
    .bind(role)
    .bind(body)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn list_queue(pool: &PgPool) -> AppResult<Vec<Ticket>> {
    let rows = sqlx::query_as(&format!(
        "{TICKET_SQL} ORDER BY (resolved_at IS NULL AND category = 'KEAMANAN') DESC,
                               resolved_at IS NULL DESC, created_at DESC LIMIT $1"
    ))
    .bind(QUEUE_LIMIT)
    .fetch_all(pool)
    .await?;
    with_threads(pool, rows).await
}

pub async fn reply(
    pool: &PgPool,
    admin_id: Uuid,
    ticket_id: Uuid,
    body: &str,
) -> AppResult<Ticket> {
    let body = checked(body, 3, 1000)?;
    let ticket = find_row(pool, ticket_id).await?;
    let mut tx = pool.begin().await?;
    let answered = sqlx::query(
        "UPDATE trust_ops.support_tickets
         SET status = 'RESOLVED', resolved_at = NOW(), updated_at = NOW()
         WHERE id = $1 AND resolved_at IS NULL",
    )
    .bind(ticket_id)
    .execute(&mut *tx)
    .await?;
    if answered.rows_affected() == 0 {
        return Err(AppError::Conflict("Laporan ini sudah dijawab.".to_owned()));
    }
    insert_message_tx(&mut tx, ticket_id, admin_id, "CS", body).await?;
    insert_admin_audit_log_tx(
        &mut tx,
        admin_id,
        "/admin/support-tickets/{id}/reply",
        ticket_id,
        &serde_json::json!({}),
    )
    .await?;
    let notice = AccountNotice {
        account_id: ticket.account_id,
        audience: ticket.audience,
        title: "Tim Mintol membalas laporanmu".to_owned(),
        body: body.to_owned(),
        kind: "SUPPORT".to_owned(),
        data: serde_json::json!({ "type": "support" }),
    };
    insert_account_notice_tx(&mut tx, &notice).await?;
    tx.commit().await?;
    show(pool, ticket_id).await
}
