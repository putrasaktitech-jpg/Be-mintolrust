//! Chat pesanan, sama untuk pelanggan dan mitra.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Duration, Utc};
use orders_dispatch::{
    details::{OrderDetails, WarrantyClaimRow, load_details},
    find_order_by_id,
    repo::{OrderSide, list_partnered_orders},
};
use realtime_comms::{
    OrderMessageDto,
    order_events::{clip, district_name},
    repo::{list_chat_previews, list_order_messages, mark_messages_read},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use shared::{AppError, AppResult};
use uuid::Uuid;

use super::{AppApi, AppJson, Customer, Mitra, order_view::OrderBook, orders::required};

const INBOX_LIMIT: i64 = 30;
const OPEN_HOURS_AFTER_CLOSE: i64 = 24;
const PUSH_BODY_MAX: usize = 120;

const fn role_of(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Customer(_) => "CUSTOMER",
        OrderSide::Mitra(_) => "MITRA",
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LastMessage {
    body: String,
    mine: bool,
    created_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatView {
    order_id: Uuid,
    code: String,
    status: String,
    /// Aplikasi menggabungkan chat beberapa pesanan dengan orang yang sama.
    peer_id: Option<Uuid>,
    title: String,
    context: String,
    last_message: Option<LastMessage>,
    unread: i64,
    open: bool,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageView {
    id: Uuid,
    body: String,
    mine: bool,
    created_at: DateTime<Utc>,
    read: bool,
    flagged: bool,
}

impl MessageView {
    fn new(message: OrderMessageDto, reader_role: &str) -> Self {
        Self {
            id: message.id,
            body: message.body_masked,
            mine: message.sender_role == reader_role,
            created_at: message.created_at,
            read: message.read_at.is_some(),
            flagged: message.contact_flagged,
        }
    }
}

#[derive(Serialize)]
pub struct ThreadView {
    open: bool,
    messages: Vec<MessageView>,
}

#[derive(Deserialize)]
pub struct MessageBody {
    body: String,
}

pub async fn customer_chats(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<Vec<ChatView>>> {
    list_chats(&state, OrderSide::Customer(account_id)).await
}

pub async fn customer_thread(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ThreadView>> {
    thread(&state, OrderSide::Customer(account_id), id).await
}

pub async fn customer_send(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(message): AppJson<MessageBody>,
) -> AppResult<(StatusCode, Json<MessageView>)> {
    send(&state, OrderSide::Customer(account_id), id, message.body).await
}

pub async fn mitra_chats(
    State(state): State<AppApi>,
    mitra: Mitra,
) -> AppResult<Json<Vec<ChatView>>> {
    list_chats(&state, OrderSide::Mitra(mitra.id(&state).await?)).await
}

pub async fn mitra_thread(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ThreadView>> {
    let side = OrderSide::Mitra(mitra.id(&state).await?);
    thread(&state, side, id).await
}

pub async fn mitra_send(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(message): AppJson<MessageBody>,
) -> AppResult<(StatusCode, Json<MessageView>)> {
    let side = OrderSide::Mitra(mitra.id(&state).await?);
    send(&state, side, id, message.body).await
}

async fn list_chats(state: &AppApi, side: OrderSide) -> AppResult<Json<Vec<ChatView>>> {
    let role = role_of(side);
    let orders = list_partnered_orders(state.pool(), side, INBOX_LIMIT).await?;
    let ids: Vec<Uuid> = orders.iter().map(|o| o.id).collect();
    let mut previews: HashMap<Uuid, _> = list_chat_previews(state.pool(), &ids, role)
        .await?
        .into_iter()
        .map(|p| (p.order_id, p))
        .collect();
    let book = OrderBook::load(state, orders).await?;
    let mut chats: Vec<ChatView> = book
        .orders
        .iter()
        .filter_map(|details| {
            let order = &details.order;
            let last = previews.remove(&order.id);
            if last.is_none() && matches!(order.status.as_str(), "CANCELLED" | "EXPIRED") {
                return None;
            }
            let (peer_id, title) = match side {
                OrderSide::Customer(_) => (
                    order.mitra_id,
                    book.partner(order)
                        .map_or_else(|| "Partner Mintol".to_owned(), |p| p.name.clone()),
                ),
                OrderSide::Mitra(_) => (Some(order.customer_id), order.contact_name.clone()),
            };
            Some(ChatView {
                order_id: order.id,
                code: order.code.clone(),
                status: order.status.clone(),
                peer_id,
                title,
                context: format!(
                    "{} · {}",
                    book.summary(&order.service_code, &order.variant_code, order.units),
                    district_name(&order.area_label)
                ),
                unread: last.as_ref().map_or(0, |m| m.unread),
                open: is_open(details, Utc::now()),
                updated_at: last.as_ref().map_or(order.updated_at, |m| m.created_at),
                last_message: last.map(|m| LastMessage {
                    mine: m.sender_role == role,
                    body: m.body_masked,
                    created_at: m.created_at,
                }),
            })
        })
        .collect();
    chats.sort_by_key(|chat| std::cmp::Reverse(chat.updated_at));
    Ok(Json(chats))
}

async fn thread(state: &AppApi, side: OrderSide, order_id: Uuid) -> AppResult<Json<ThreadView>> {
    let details = find_thread(state, side, order_id).await?;
    let role = role_of(side);
    mark_messages_read(state.pool(), order_id, role).await?;
    Ok(Json(ThreadView {
        open: is_open(&details, Utc::now()),
        messages: list_order_messages(state.pool(), order_id)
            .await?
            .into_iter()
            .map(|row| MessageView::new(row.into(), role))
            .collect(),
    }))
}

async fn send(
    state: &AppApi,
    side: OrderSide,
    order_id: Uuid,
    body: String,
) -> AppResult<(StatusCode, Json<MessageView>)> {
    let body = required(body, 1, 1000, "Pesan 1–1.000 karakter.")?;
    let details = find_thread(state, side, order_id).await?;
    if !is_open(&details, Utc::now()) {
        return Err(AppError::Conflict(
            "Chat untuk pesanan ini sudah ditutup.".to_owned(),
        ));
    }
    let role = role_of(side);
    let message = state.realtime.post_message(order_id, role, &body).await?;
    let (state, text) = (state.clone(), message.body_masked.clone());
    // Push hanya pelengkap; pengirim tidak perlu menunggu layanan push.
    tokio::spawn(async move {
        if let Err(err) = tell_other_side(&state, side, &details, &text).await {
            tracing::warn!(%order_id, error = %err, "push chat gagal");
        }
    });
    Ok((StatusCode::CREATED, Json(MessageView::new(message, role))))
}

async fn tell_other_side(
    state: &AppApi,
    side: OrderSide,
    details: &OrderDetails,
    text: &str,
) -> AppResult<()> {
    let order = &details.order;
    let ids = Vec::from_iter(order.mitra_id);
    let Some(partner) = partner::list_partner_cards(state.pool(), &ids).await?.pop() else {
        return Ok(());
    };
    let (account_id, audience, title) = match side {
        OrderSide::Customer(_) => (partner.account_id, "mitra", order.contact_name.as_str()),
        OrderSide::Mitra(_) => (Some(order.customer_id), "customer", partner.name.as_str()),
    };
    let Some(account_id) = account_id else {
        return Ok(());
    };
    let data = json!({ "type": "chat", "orderId": order.id });
    state
        .realtime
        .push_account(
            account_id,
            audience,
            title,
            &clip(text, PUSH_BODY_MAX),
            "chat",
            &data,
        )
        .await
}

/// Percakapan orang lain dijawab sama dengan yang tidak ada.
async fn find_thread(state: &AppApi, side: OrderSide, order_id: Uuid) -> AppResult<OrderDetails> {
    let missing = || AppError::NotFound("Percakapan tidak ditemukan.".to_owned());
    let order = find_order_by_id(state.pool(), order_id)
        .await?
        .filter(|order| order.mitra_id.is_some() && side.owns(order))
        .ok_or_else(missing)?;
    load_details(state.pool(), vec![order])
        .await?
        .pop()
        .ok_or_else(missing)
}

fn is_open(details: &OrderDetails, now: DateTime<Utc>) -> bool {
    // Klaim garansi yang berjalan membuka lagi chat pesanan yang sudah ditutup.
    if details
        .claim
        .as_ref()
        .is_some_and(WarrantyClaimRow::is_open)
    {
        return true;
    }
    match details.order.status.as_str() {
        "SEARCHING" | "EXPIRED" => false,
        "COMPLETED" | "CANCELLED" => {
            now - details.order.updated_at < Duration::hours(OPEN_HOURS_AFTER_CLOSE)
        }
        _ => true,
    }
}
