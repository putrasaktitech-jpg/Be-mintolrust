use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{
        FromRef, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use identity::{AuthUser, JwtKeys};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult, ErrorResponse};
use tokio::sync::mpsc;
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::{
    hub::{OrderMessageDto, RealtimeHub, WsServerEvent},
    service::{GpsLocationInput, NotificationDto, RealtimeService, SendMessageInput},
};

#[derive(Clone)]
pub struct RealtimeRouterState {
    pub service: Arc<RealtimeService>,
    pub jwt: JwtKeys,
}

impl FromRef<RealtimeRouterState> for JwtKeys {
    fn from_ref(state: &RealtimeRouterState) -> Self {
        state.jwt.clone()
    }
}

#[derive(Debug, Deserialize)]
pub struct WsQuery {
    pub token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum WsClientCommand {
    SubscribeOrder {
        order_id: Uuid,
    },
    SendChat {
        order_id: Uuid,
        body: String,
    },
    GpsUpdate {
        order_id: Uuid,
        lat: f64,
        lng: f64,
        heading: Option<f64>,
        speed_kmh: Option<f64>,
    },
    Ping,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RealtimeAckDto {
    pub message: String,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        list_messages,
        post_message,
        post_location,
        list_notifications,
        mark_notification_read
    ),
    components(schemas(
        OrderMessageDto,
        SendMessageInput,
        GpsLocationInput,
        NotificationDto,
        RealtimeAckDto,
        ErrorResponse
    ))
)]
pub struct RealtimeApiDoc;

pub fn router(service: Arc<RealtimeService>, jwt: JwtKeys) -> Router {
    let state = RealtimeRouterState { service, jwt };

    Router::new()
        .route("/ws", get(ws_upgrade))
        .route(
            "/orders/{id}/messages",
            get(list_messages).post(post_message),
        )
        .route("/orders/{id}/location", post(post_location))
        .route("/notifications", get(list_notifications))
        .route("/notifications/{id}/read", post(mark_notification_read))
        .with_state(state)
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<RealtimeRouterState>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
) -> AppResult<impl IntoResponse> {
    let token = extract_ws_token(&headers, query.token.as_deref()).ok_or(AppError::Unauthorized)?;
    let user = state.jwt.verify_access_token(&token)?;

    Ok(ws.on_upgrade(move |socket| handle_ws_socket(socket, state.service, user)))
}

fn extract_ws_token(headers: &HeaderMap, query_token: Option<&str>) -> Option<String> {
    if let Some(auth_val) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
    {
        let prefix = "Bearer ";
        if let Some(stripped) = auth_val.strip_prefix(prefix) {
            let trimmed = stripped.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }

    query_token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(ToOwned::to_owned)
}

async fn handle_ws_socket(socket: WebSocket, service: Arc<RealtimeService>, user: AuthUser) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(128);

    // Kirim salam awal + langganan notifikasi pribadi akun ini
    if let Ok(hello) = serde_json::to_string(&WsServerEvent::Connected {
        account_id: user.account_id,
        role: user.role.clone(),
    }) {
        let _ = out_tx.send(hello).await;
    }

    let account_rx = service
        .hub
        .subscribe_local(&RealtimeHub::account_channel(user.account_id))
        .await;
    spawn_forwarder(account_rx, out_tx.clone());

    let writer_task = tokio::spawn(async move {
        while let Some(text) = out_rx.recv().await {
            if ws_tx.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(raw) => {
                handle_client_text(&raw, &service, &user, &out_tx).await;
            }
            Message::Ping(payload) => {
                let _ = payload;
                if let Ok(pong) = serde_json::to_string(&WsServerEvent::Pong) {
                    let _ = out_tx.send(pong).await;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer_task.abort();
}

async fn handle_client_text(
    raw: &str,
    service: &Arc<RealtimeService>,
    user: &AuthUser,
    out_tx: &mpsc::Sender<String>,
) {
    let cmd = match serde_json::from_str::<WsClientCommand>(raw) {
        Ok(c) => c,
        Err(_) => {
            send_ws_error(out_tx, "Format perintah WebSocket tidak dikenali.").await;
            return;
        }
    };

    match cmd {
        WsClientCommand::Ping => {
            if let Ok(pong) = serde_json::to_string(&WsServerEvent::Pong) {
                let _ = out_tx.send(pong).await;
            }
        }
        WsClientCommand::SubscribeOrder { order_id } => {
            match service.authorize_order_participant(order_id, user).await {
                Ok(_) => {
                    let rx = service
                        .hub
                        .subscribe_local(&RealtimeHub::order_channel(order_id))
                        .await;
                    spawn_forwarder(rx, out_tx.clone());
                    if let Ok(ack) = serde_json::to_string(&WsServerEvent::Subscribed { order_id })
                    {
                        let _ = out_tx.send(ack).await;
                    }
                }
                Err(err) => send_ws_error(out_tx, &err.to_string()).await,
            }
        }
        WsClientCommand::SendChat { order_id, body } => {
            if let Err(err) = service.send_chat_message(order_id, user, &body).await {
                send_ws_error(out_tx, &err.to_string()).await;
            }
        }
        WsClientCommand::GpsUpdate {
            order_id,
            lat,
            lng,
            heading,
            speed_kmh,
        } => {
            if let Err(err) = service
                .broadcast_gps(
                    order_id,
                    user,
                    GpsLocationInput {
                        lat,
                        lng,
                        heading,
                        speed_kmh,
                    },
                )
                .await
            {
                send_ws_error(out_tx, &err.to_string()).await;
            }
        }
    }
}

fn spawn_forwarder(mut rx: tokio::sync::broadcast::Receiver<String>, out_tx: mpsc::Sender<String>) {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(payload) => {
                    if out_tx.send(payload).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

async fn send_ws_error(out_tx: &mpsc::Sender<String>, msg: &str) {
    if let Ok(json) = serde_json::to_string(&WsServerEvent::Error {
        message: msg.to_owned(),
    }) {
        let _ = out_tx.send(json).await;
    }
}

#[utoipa::path(
    get,
    path = "/v1/orders/{id}/messages",
    tag = "realtime_comms",
    params(("id" = Uuid, Path, description = "ID order")),
    responses(
        (status = 200, description = "Riwayat pesan chat tersensor", body = [OrderMessageDto]),
        (status = 403, description = "Bukan peserta order", body = ErrorResponse)
    )
)]
async fn list_messages(
    State(state): State<RealtimeRouterState>,
    user: AuthUser,
    Path(order_id): Path<Uuid>,
) -> AppResult<Json<Vec<OrderMessageDto>>> {
    let msgs = state.service.list_order_messages(order_id, &user).await?;
    Ok(Json(msgs))
}

#[utoipa::path(
    post,
    path = "/v1/orders/{id}/messages",
    tag = "realtime_comms",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = SendMessageInput,
    responses(
        (status = 201, description = "Pesan terkirim dan tersensor", body = OrderMessageDto),
        (status = 403, description = "Bukan peserta order", body = ErrorResponse)
    )
)]
async fn post_message(
    State(state): State<RealtimeRouterState>,
    user: AuthUser,
    Path(order_id): Path<Uuid>,
    Json(input): Json<SendMessageInput>,
) -> AppResult<(StatusCode, Json<OrderMessageDto>)> {
    let dto = state
        .service
        .send_chat_message(order_id, &user, &input.body)
        .await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

#[utoipa::path(
    post,
    path = "/v1/orders/{id}/location",
    tag = "realtime_comms",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = GpsLocationInput,
    responses(
        (status = 200, description = "Koordinat GPS mitra disiarkan", body = RealtimeAckDto),
        (status = 403, description = "Bukan mitra order ini", body = ErrorResponse)
    )
)]
async fn post_location(
    State(state): State<RealtimeRouterState>,
    user: AuthUser,
    Path(order_id): Path<Uuid>,
    Json(input): Json<GpsLocationInput>,
) -> AppResult<Json<RealtimeAckDto>> {
    state.service.broadcast_gps(order_id, &user, input).await?;
    Ok(Json(RealtimeAckDto {
        message: "Koordinat GPS terkirim.".to_owned(),
    }))
}

#[utoipa::path(
    get,
    path = "/v1/notifications",
    tag = "realtime_comms",
    responses(
        (status = 200, description = "Daftar notifikasi akun", body = [NotificationDto])
    )
)]
async fn list_notifications(
    State(state): State<RealtimeRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<NotificationDto>>> {
    let list = state.service.list_notifications(user.account_id).await?;
    Ok(Json(list))
}

#[utoipa::path(
    post,
    path = "/v1/notifications/{id}/read",
    tag = "realtime_comms",
    params(("id" = Uuid, Path, description = "ID notifikasi")),
    responses(
        (status = 200, description = "Notifikasi ditandai sudah dibaca", body = RealtimeAckDto),
        (status = 404, description = "Notifikasi tidak ditemukan", body = ErrorResponse)
    )
)]
async fn mark_notification_read(
    State(state): State<RealtimeRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<RealtimeAckDto>> {
    state
        .service
        .mark_notification_read(user.account_id, id)
        .await?;
    Ok(Json(RealtimeAckDto {
        message: "Notifikasi ditandai sudah dibaca.".to_owned(),
    }))
}
