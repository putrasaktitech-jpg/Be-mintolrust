use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushPayload {
    pub push_token: String,
    pub title: String,
    pub body: String,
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
