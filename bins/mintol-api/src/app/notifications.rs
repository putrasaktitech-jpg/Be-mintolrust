use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use identity::AuthUser;
use orders_dispatch::repo::list_order_states;
use realtime_comms::inbox::{list_inbox, mark_all_read, mark_read};
use serde::Serialize;
use serde_json::Value;
use shared::AppResult;
use uuid::Uuid;

use super::AppApi;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemView {
    id: Uuid,
    title: String,
    body: String,
    data: Value,
    created_at: DateTime<Utc>,
    read_at: Option<DateTime<Utc>>,
    updates: usize,
    order_status: Option<String>,
    order_code: Option<String>,
    /// Kabar pesanan yang sudah lunas atau batal.
    done: bool,
}

#[derive(Serialize)]
pub struct InboxView {
    items: Vec<ItemView>,
    unread: usize,
}

pub async fn list(State(state): State<AppApi>, user: AuthUser) -> AppResult<Json<InboxView>> {
    let inbox = list_inbox(state.pool(), user.account_id, &user.audience).await?;
    let order_ids: Vec<Uuid> = inbox.iter().filter_map(|i| i.order_id()).collect();
    let orders: HashMap<Uuid, _> = list_order_states(state.pool(), &order_ids)
        .await?
        .into_iter()
        .map(|o| (o.id, o))
        .collect();
    let items: Vec<ItemView> = inbox
        .into_iter()
        .map(|item| {
            let order = item.order_id().and_then(|id| orders.get(&id));
            ItemView {
                done: !item.is_warranty()
                    && order.is_some_and(|o| {
                        matches!(o.status.as_str(), "COMPLETED" | "CANCELLED" | "EXPIRED")
                    }),
                order_status: order.map(|o| o.status.clone()),
                order_code: order.map(|o| o.code.clone()),
                updates: item.updates,
                read_at: item.latest.read_at.filter(|_| !item.is_unread),
                id: item.latest.id,
                title: item.latest.title,
                body: item.latest.body,
                data: item.latest.data_json,
                created_at: item.latest.created_at,
            }
        })
        .collect();
    Ok(Json(InboxView {
        unread: items.iter().filter(|i| i.read_at.is_none()).count(),
        items,
    }))
}

pub async fn read_all(State(state): State<AppApi>, user: AuthUser) -> AppResult<StatusCode> {
    mark_all_read(state.pool(), user.account_id, &user.audience).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn read_one(
    State(state): State<AppApi>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    mark_read(state.pool(), user.account_id, &user.audience, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
