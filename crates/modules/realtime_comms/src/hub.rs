use std::{collections::HashMap, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult};
use tokio::sync::{RwLock, broadcast, oneshot};
use utoipa::ToSchema;
use uuid::Uuid;

const CHANNEL_CAPACITY: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OrderMessageDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub sender_role: String,
    pub body_masked: String,
    pub contact_flagged: bool,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerEvent {
    Connected {
        account_id: Uuid,
        role: String,
    },
    Subscribed {
        order_id: Uuid,
    },
    ChatMessage {
        order_id: Uuid,
        message: OrderMessageDto,
    },
    GpsUpdate {
        order_id: Uuid,
        lat: f64,
        lng: f64,
        heading: Option<f64>,
        speed_kmh: Option<f64>,
        sent_at: DateTime<Utc>,
    },
    OrderEvent {
        order_id: Uuid,
        event: String,
        payload: Value,
    },
    Notification {
        id: Uuid,
        title: String,
        body: String,
        kind: String,
        data_json: Value,
        created_at: DateTime<Utc>,
    },
    Pong,
    Error {
        message: String,
    },
}

#[derive(Clone)]
pub struct RealtimeHub {
    redis_client: redis::Client,
    redis: redis::aio::ConnectionManager,
    channels: Arc<RwLock<HashMap<String, broadcast::Sender<String>>>>,
}

impl RealtimeHub {
    #[must_use]
    pub fn new(redis_client: redis::Client, redis: redis::aio::ConnectionManager) -> Self {
        Self {
            redis_client,
            redis,
            channels: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    #[must_use]
    pub fn order_channel(order_id: Uuid) -> String {
        format!("mintol:ws:order:{order_id}")
    }

    #[must_use]
    pub fn account_channel(account_id: Uuid) -> String {
        format!("mintol:ws:account:{account_id}")
    }

    /// Berlangganan kanal broadcast lokal pada node ini.
    pub async fn subscribe_local(&self, channel: &str) -> broadcast::Receiver<String> {
        let mut map = self.channels.write().await;
        if let Some(tx) = map.get(channel) {
            return tx.subscribe();
        }
        let (tx, rx) = broadcast::channel(CHANNEL_CAPACITY);
        map.insert(channel.to_owned(), tx);
        rx
    }

    /// Menerbitkan event terstruktur ke Redis Pub/Sub agar diterima seluruh node API/WS.
    pub async fn publish_event(&self, channel: &str, event: &WsServerEvent) -> AppResult<()> {
        let payload = serde_json::to_string(event).map_err(|err| {
            AppError::Internal(format!("Gagal serialisasi event WebSocket: {err}"))
        })?;

        let mut conn = self.redis.clone();
        redis::cmd("PUBLISH")
            .arg(channel)
            .arg(payload)
            .query_async::<i64>(&mut conn)
            .await
            .map_err(|err| {
                tracing::error!(error = %err, channel, "Redis PUBLISH event WebSocket gagal");
                AppError::ExternalService("Gagal mengirim pesan real-time.".to_owned())
            })?;

        Ok(())
    }

    /// Menjalankan listener latar Redis `PSUBSCRIBE mintol:ws:*` dan meneruskannya ke WebSocket lokal.
    pub fn spawn_pubsub_listener(&self) -> oneshot::Receiver<()> {
        let client = self.redis_client.clone();
        let channels = Arc::clone(&self.channels);
        let (ready_tx, ready_rx) = oneshot::channel();

        tokio::spawn(async move {
            let mut ready_signal = Some(ready_tx);

            loop {
                let Ok(mut pubsub) = client.get_async_pubsub().await else {
                    tracing::warn!(
                        "gagal membuka koneksi Redis PubSub, mencoba ulang 1 detik lagi"
                    );
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                };

                if let Err(err) = pubsub.psubscribe("mintol:ws:*").await {
                    tracing::warn!(error = %err, "Redis PSUBSCRIBE mintol:ws:* gagal, mencoba ulang");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }

                if let Some(tx) = ready_signal.take() {
                    let _ = tx.send(());
                }

                let mut stream = pubsub.into_on_message();
                while let Some(msg) = stream.next().await {
                    let channel_name = msg.get_channel_name().to_owned();
                    let Ok(payload) = msg.get_payload::<String>() else {
                        continue;
                    };

                    let sender = {
                        let guard = channels.read().await;
                        guard.get(&channel_name).cloned()
                    };

                    if let Some(tx) = sender
                        && tx.send(payload).is_err()
                    {
                        let mut guard = channels.write().await;
                        if guard
                            .get(&channel_name)
                            .is_some_and(|existing| existing.receiver_count() == 0)
                        {
                            guard.remove(&channel_name);
                        }
                    }
                }

                tracing::warn!("aliran Redis PubSub terputus, menyambung ulang");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });

        ready_rx
    }
}
