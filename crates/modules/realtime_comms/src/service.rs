use std::sync::Arc;

use adapters::{PushPayload, PushProvider};
use chrono::{DateTime, Utc};
use identity::{AuthUser, list_push_tokens_for_account};
use orders_dispatch::{find_order_by_id, repo::OrderRow};
use partner::get_mitra_id_for_account;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    filter::mask_contacts,
    hub::{OrderMessageDto, RealtimeHub, WsServerEvent},
    repo::{self, NotificationRow, OrderMessageRow},
};

#[derive(Clone)]
pub struct RealtimeService {
    pub pool: PgPool,
    pub hub: RealtimeHub,
    pub push: Arc<dyn PushProvider>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SendMessageInput {
    pub body: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct GpsLocationInput {
    pub lat: f64,
    pub lng: f64,
    pub heading: Option<f64>,
    pub speed_kmh: Option<f64>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NotificationDto {
    pub id: Uuid,
    pub audience: String,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub data_json: Value,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl RealtimeService {
    /// Memverifikasi kepemilikan Anti-IDOR peserta order (`CUSTOMER`, `MITRA` terpasang, atau `ADMIN`).
    pub async fn authorize_order_participant(
        &self,
        order_id: Uuid,
        user: &AuthUser,
    ) -> AppResult<(&'static str, OrderRow)> {
        let order = find_order_by_id(&self.pool, order_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Order tidak ditemukan.".to_owned()))?;

        if order.customer_id == user.account_id {
            return Ok(("CUSTOMER", order));
        }

        if user.role.eq_ignore_ascii_case("MITRA")
            && let Ok(mitra_id) = get_mitra_id_for_account(&self.pool, user.account_id).await
            && order.mitra_id == Some(mitra_id)
        {
            return Ok(("MITRA", order));
        }

        if matches!(user.role.as_str(), "SUPERADMIN" | "OPS_MITRA" | "CS") {
            return Ok(("SYSTEM", order));
        }

        Err(AppError::Forbidden)
    }

    pub async fn send_chat_message(
        &self,
        order_id: Uuid,
        user: &AuthUser,
        raw_body: &str,
    ) -> AppResult<OrderMessageDto> {
        let (sender_role, _order) = self.authorize_order_participant(order_id, user).await?;
        self.post_message(order_id, sender_role, raw_body).await
    }

    /// Menyimpan dan menyiarkan pesan. Pemanggil wajib sudah memastikan pengirimnya peserta order.
    pub async fn post_message(
        &self,
        order_id: Uuid,
        sender_role: &str,
        raw_body: &str,
    ) -> AppResult<OrderMessageDto> {
        let trimmed = raw_body.trim();
        if trimmed.is_empty() {
            return Err(AppError::Validation(
                "Pesan chat tidak boleh kosong.".to_owned(),
            ));
        }
        if trimmed.chars().count() > 1000 {
            return Err(AppError::Validation(
                "Pesan chat maksimal 1000 karakter.".to_owned(),
            ));
        }

        let filtered = mask_contacts(trimmed);
        let row = repo::insert_order_message(
            &self.pool,
            order_id,
            sender_role,
            &filtered.body_masked,
            filtered.contact_flagged,
        )
        .await?;

        let dto = OrderMessageDto::from(row);
        self.hub
            .publish_event(
                &RealtimeHub::order_channel(order_id),
                &WsServerEvent::ChatMessage {
                    order_id,
                    message: dto.clone(),
                },
            )
            .await?;

        Ok(dto)
    }

    pub async fn list_order_messages(
        &self,
        order_id: Uuid,
        user: &AuthUser,
    ) -> AppResult<Vec<OrderMessageDto>> {
        let _ = self.authorize_order_participant(order_id, user).await?;
        let rows = repo::list_order_messages(&self.pool, order_id).await?;
        Ok(rows.into_iter().map(OrderMessageDto::from).collect())
    }

    /// Menyiarkan koordinat GPS mitra secara ephemereal lewat Redis Pub/Sub (tanpa membebani Postgres).
    pub async fn broadcast_gps(
        &self,
        order_id: Uuid,
        user: &AuthUser,
        input: GpsLocationInput,
    ) -> AppResult<()> {
        let (role, order) = self.authorize_order_participant(order_id, user).await?;
        if role != "MITRA" {
            return Err(AppError::Forbidden);
        }
        if !matches!(
            order.status.as_str(),
            "ASSIGNED" | "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS"
        ) {
            return Err(AppError::Conflict(
                "Tracking GPS hanya aktif saat order sedang berjalan.".to_owned(),
            ));
        }
        if !(-90.0..=90.0).contains(&input.lat) || !(-180.0..=180.0).contains(&input.lng) {
            return Err(AppError::Validation(
                "Koordinat GPS tidak valid.".to_owned(),
            ));
        }

        self.hub
            .publish_event(
                &RealtimeHub::order_channel(order_id),
                &WsServerEvent::GpsUpdate {
                    order_id,
                    lat: input.lat,
                    lng: input.lng,
                    heading: input.heading,
                    speed_kmh: input.speed_kmh,
                    sent_at: Utc::now(),
                },
            )
            .await
    }

    /// Menyimpan notifikasi ke inbox akun sekaligus menyiarkan lewat WebSocket & FCM/APNs.
    pub async fn notify_account(
        &self,
        account_id: Uuid,
        audience: &str,
        title: &str,
        body: &str,
        kind: &str,
        data_json: Value,
    ) -> AppResult<NotificationDto> {
        let row = repo::insert_notification(
            &self.pool, account_id, audience, title, body, kind, &data_json,
        )
        .await?;

        let dto = to_notification_dto(row);
        let _ = self
            .hub
            .publish_event(
                &RealtimeHub::account_channel(account_id),
                &WsServerEvent::Notification {
                    id: dto.id,
                    title: dto.title.clone(),
                    body: dto.body.clone(),
                    kind: dto.kind.clone(),
                    data_json: dto.data_json.clone(),
                    created_at: dto.created_at,
                },
            )
            .await;

        self.push_account(account_id, audience, title, body, "pesanan", &dto.data_json)
            .await?;
        Ok(dto)
    }

    /// Push saja, tanpa kotak notifikasi: untuk tawaran yang cepat basi dan pesan chat.
    pub async fn push_account(
        &self,
        account_id: Uuid,
        audience: &str,
        title: &str,
        body: &str,
        channel: &str,
        data_json: &Value,
    ) -> AppResult<()> {
        for token in list_push_tokens_for_account(&self.pool, account_id, audience).await? {
            let sent = self
                .push
                .send_push(PushPayload {
                    push_token: token,
                    title: title.to_owned(),
                    body: body.to_owned(),
                    channel: channel.to_owned(),
                    data_json: data_json.clone(),
                })
                .await;
            if let Err(err) = sent {
                tracing::warn!(error = %err, %account_id, "pengiriman push notification gagal");
            }
        }
        Ok(())
    }

    pub async fn list_notifications(&self, account_id: Uuid) -> AppResult<Vec<NotificationDto>> {
        let rows = repo::list_notifications(&self.pool, account_id).await?;
        Ok(rows.into_iter().map(to_notification_dto).collect())
    }

    pub async fn mark_notification_read(&self, account_id: Uuid, id: Uuid) -> AppResult<()> {
        if !repo::mark_notification_read(&self.pool, account_id, id).await? {
            return Err(AppError::NotFound("Notifikasi tidak ditemukan.".to_owned()));
        }
        Ok(())
    }
}

impl From<OrderMessageRow> for OrderMessageDto {
    fn from(row: OrderMessageRow) -> Self {
        Self {
            id: row.id,
            order_id: row.order_id,
            sender_role: row.sender_role,
            body_masked: row.body_masked,
            contact_flagged: row.contact_flagged,
            read_at: row.read_at,
            created_at: row.created_at,
        }
    }
}

fn to_notification_dto(row: NotificationRow) -> NotificationDto {
    NotificationDto {
        id: row.id,
        audience: row.audience,
        title: row.title,
        body: row.body,
        kind: row.kind,
        data_json: row.data_json,
        read_at: row.read_at,
        created_at: row.created_at,
    }
}
