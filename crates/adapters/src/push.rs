use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushPayload {
    pub push_token: String,
    pub title: String,
    pub body: String,
    /// Kanal Android: `tawaran`, `pesanan`, atau `chat`.
    pub channel: String,
    pub data_json: Value,
}

#[async_trait]
pub trait PushProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    async fn send_push(&self, payload: PushPayload) -> AppResult<()>;
}

/// Provider push lokal/staging yang mencetak notifikasi ke log server (biaya Rp0).
#[derive(Debug, Default, Clone)]
pub struct LogPushProvider;

#[async_trait]
impl PushProvider for LogPushProvider {
    fn provider_name(&self) -> &'static str {
        "log"
    }

    async fn send_push(&self, payload: PushPayload) -> AppResult<()> {
        tracing::info!(
            provider = "log",
            push_token = %payload.push_token,
            title = %payload.title,
            body = %payload.body,
            "[DEV/STAGING PUSH] Notifikasi push dikirim"
        );
        Ok(())
    }
}

/// Provider Firebase Cloud Messaging (HTTP endpoint dengan timeout 5 detik).
#[derive(Clone)]
pub struct FcmPushProvider {
    client: reqwest::Client,
    endpoint: String,
    bearer_or_server_key: String,
}

impl FcmPushProvider {
    pub fn new(
        endpoint: impl Into<String>,
        bearer_or_server_key: impl Into<String>,
    ) -> AppResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|e| {
                AppError::Internal(format!("Gagal menginisialisasi HTTP client FCM: {e}"))
            })?;

        Ok(Self {
            client,
            endpoint: endpoint.into(),
            bearer_or_server_key: bearer_or_server_key.into(),
        })
    }
}

#[async_trait]
impl PushProvider for FcmPushProvider {
    fn provider_name(&self) -> &'static str {
        "fcm"
    }

    async fn send_push(&self, payload: PushPayload) -> AppResult<()> {
        let body = serde_json::json!({
            "message": {
                "token": payload.push_token,
                "notification": {
                    "title": payload.title,
                    "body": payload.body,
                },
                "data": payload.data_json,
            }
        });

        let res = self
            .client
            .post(&self.endpoint)
            .bearer_auth(&self.bearer_or_server_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("FCM gagal dihubungi: {e}")))?;

        if !res.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "FCM mengembalikan status {}",
                res.status()
            )));
        }

        Ok(())
    }
}

const EXPO_URL: &str = "https://exp.host/--/api/v2/push/send";

/// Aplikasi Mintol dibuat dengan Expo dan mendaftarkan token `ExponentPushToken[...]`; Expo yang
/// meneruskannya ke FCM dan APNs.
#[derive(Clone)]
pub struct ExpoPushProvider {
    client: reqwest::Client,
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct ExpoReply {
    data: ExpoTicket,
}

#[derive(Deserialize)]
struct ExpoTicket {
    status: String,
    message: Option<String>,
}

impl ExpoPushProvider {
    pub fn new(access_token: Option<String>) -> AppResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|e| {
                AppError::Internal(format!("Gagal menginisialisasi HTTP client Expo: {e}"))
            })?;
        Ok(Self {
            client,
            access_token,
        })
    }
}

fn expo_message(payload: &PushPayload) -> Value {
    serde_json::json!({
        "to": payload.push_token,
        "title": payload.title,
        "body": payload.body,
        "data": payload.data_json,
        "channelId": payload.channel,
        "sound": "default",
        "priority": "high",
    })
}

#[async_trait]
impl PushProvider for ExpoPushProvider {
    fn provider_name(&self) -> &'static str {
        "expo"
    }

    async fn send_push(&self, payload: PushPayload) -> AppResult<()> {
        let mut request = self.client.post(EXPO_URL).json(&expo_message(&payload));
        if let Some(token) = &self.access_token {
            request = request.bearer_auth(token);
        }
        let reply: ExpoReply = request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| AppError::ExternalService(format!("Expo Push gagal dihubungi: {e}")))?
            .json()
            .await
            .map_err(|e| {
                AppError::ExternalService(format!("Balasan Expo Push tidak terbaca: {e}"))
            })?;
        if reply.data.status == "ok" {
            return Ok(());
        }
        Err(AppError::ExternalService(format!(
            "Expo Push menolak: {}",
            reply.data.message.unwrap_or_default()
        )))
    }
}

/// Penyedia push menurut environment: `PUSH_SENDER=expo` untuk aplikasi Mintol, `FCM_ENDPOINT`
/// untuk token FCM langsung, selain itu hanya dicatat di log.
pub fn push_provider_from_env() -> AppResult<Arc<dyn PushProvider>> {
    let read = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
    if read("PUSH_SENDER").as_deref() == Some("expo") {
        return Ok(Arc::new(ExpoPushProvider::new(read("EXPO_ACCESS_TOKEN"))?));
    }
    if let (Some(endpoint), Some(token)) = (read("FCM_ENDPOINT"), read("FCM_AUTH_TOKEN")) {
        return Ok(Arc::new(FcmPushProvider::new(endpoint, token)?));
    }
    tracing::warn!("push belum diatur (PUSH_SENDER=expo); notifikasi hanya dicatat di log");
    Ok(Arc::new(LogPushProvider))
}
