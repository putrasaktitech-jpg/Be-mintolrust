//! Kotak notifikasi aplikasi: kabar satu pesanan diringkas menjadi satu baris.

use std::collections::HashMap;

use shared::AppResult;
use sqlx::PgPool;
use uuid::Uuid;

use crate::repo::NotificationRow;

const INBOX_LIMIT: usize = 50;
/// Dibaca lebih banyak dari yang ditampilkan supaya kabar satu pesanan bisa diringkas.
const INBOX_SCAN: i64 = 300;

#[derive(Debug, Clone)]
pub struct InboxItem {
    pub latest: NotificationRow,
    pub updates: usize,
    pub is_unread: bool,
}

impl InboxItem {
    #[must_use]
    pub fn order_id(&self) -> Option<Uuid> {
        order_id_of(&self.latest)
    }

    /// Kabar garansi tetap berlaku setelah pesanannya lunas.
    #[must_use]
    pub fn is_warranty(&self) -> bool {
        is_warranty(&self.latest)
    }
}

fn order_id_of(row: &NotificationRow) -> Option<Uuid> {
    row.data_json["orderId"].as_str()?.parse().ok()
}

fn is_warranty(row: &NotificationRow) -> bool {
    row.data_json["warranty"]
        .as_str()
        .is_some_and(|v| !v.is_empty())
}

fn group_key(row: &NotificationRow) -> String {
    let kind = row.data_json["type"].as_str().unwrap_or_default();
    match order_id_of(row) {
        Some(id) if is_warranty(row) => format!("warranty:{id}"),
        Some(id) if matches!(kind, "order" | "job") => format!("{kind}:{id}"),
        _ => row.id.to_string(),
    }
}

/// `rows` terbaru dulu; urutan itu dipertahankan.
fn collapse(rows: Vec<NotificationRow>) -> Vec<InboxItem> {
    let mut items: Vec<InboxItem> = Vec::new();
    let mut position: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let key = group_key(&row);
        if let Some(item) = position.get(&key).and_then(|&i| items.get_mut(i)) {
            item.updates += 1;
            item.is_unread |= row.read_at.is_none();
        } else {
            position.insert(key, items.len());
            items.push(InboxItem {
                is_unread: row.read_at.is_none(),
                latest: row,
                updates: 1,
            });
        }
    }
    items.truncate(INBOX_LIMIT);
    items
}

pub async fn list_inbox(
    pool: &PgPool,
    account_id: Uuid,
    audience: &str,
) -> AppResult<Vec<InboxItem>> {
    let rows = sqlx::query_as(
        "SELECT id, account_id, audience, title, body, kind, data_json, read_at, created_at
         FROM realtime_comms.notifications
         WHERE account_id = $1 AND audience = $2
         ORDER BY created_at DESC LIMIT $3",
    )
    .bind(account_id)
    .bind(audience)
    .bind(INBOX_SCAN)
    .fetch_all(pool)
    .await?;
    Ok(collapse(rows))
}

pub async fn mark_all_read(pool: &PgPool, account_id: Uuid, audience: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE realtime_comms.notifications SET read_at = NOW()
         WHERE account_id = $1 AND audience = $2 AND read_at IS NULL",
    )
    .bind(account_id)
    .bind(audience)
    .execute(pool)
    .await?;
    Ok(())
}

/// Kabar lain tentang pesanan yang sama ikut terbaca. Notifikasi orang lain dibiarkan.
pub async fn mark_read(
    pool: &PgPool,
    account_id: Uuid,
    audience: &str,
    notification_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE realtime_comms.notifications n SET read_at = NOW()
         FROM realtime_comms.notifications opened
         WHERE opened.id = $3 AND opened.account_id = $1 AND opened.audience = $2
           AND n.account_id = $1 AND n.audience = $2 AND n.read_at IS NULL
           AND (n.id = opened.id
                OR (opened.data_json->>'type' IN ('order', 'job')
                    AND n.data_json->>'type' = opened.data_json->>'type'
                    AND n.data_json->>'orderId' = opened.data_json->>'orderId'))",
    )
    .bind(account_id)
    .bind(audience)
    .bind(notification_id)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use serde_json::{Value, json};

    use super::*;

    fn row(data_json: Value, is_read: bool) -> NotificationRow {
        NotificationRow {
            id: Uuid::new_v4(),
            account_id: Uuid::nil(),
            audience: "customer".to_owned(),
            title: String::new(),
            body: String::new(),
            kind: "ORDER".to_owned(),
            data_json,
            read_at: is_read.then(Utc::now),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn news_about_one_order_becomes_one_line() {
        let id = Uuid::new_v4();
        let order = json!({ "type": "order", "orderId": id });
        let warranty = json!({ "type": "order", "orderId": id, "warranty": "SCHEDULED" });
        let items = collapse(vec![
            row(order.clone(), true),
            row(warranty, true),
            row(json!({ "type": "payout" }), true),
            row(json!({ "type": "payout" }), true),
            row(order, false),
        ]);
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].updates, 2);
        assert!(items[0].is_unread && !items[1].is_unread);
        assert!(items[1].is_warranty());
    }
}
