//! Adapter e-KYC Dukcapil via api.co.id (`E1-2`) beserta mode mock lokal (Rp0).

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};

use crate::EkycProvider;

pub const PROVIDER: &str = "api.co.id";
pub const DEFAULT_APICOID_URL: &str = "https://use.api.co.id/id-verification/verify";

#[derive(Debug, Clone)]
pub struct EkycVerifyInput {
    pub nik: String,
    pub full_name: String,
    pub ktp_image_url: String,
    pub selfie_image_url: String,
}

#[derive(Debug, Clone)]
pub struct EkycVerifyResult {
    pub verified: bool,
    pub provider_ref: String,
    pub reject_reason: Option<String>,
}

/// Adapter lokal untuk development / testing tanpa memotong kuota e-KYC Rp4.000/hit.
#[derive(Debug, Default, Clone)]
pub struct LocalMockEkycProvider;

#[async_trait]
impl EkycProvider for LocalMockEkycProvider {
    fn provider_name(&self) -> &'static str {
        "local_mock_ekyc"
    }

    async fn verify_identity(&self, input: EkycVerifyInput) -> AppResult<EkycVerifyResult> {
        let suffix = input.nik.get(12..16).unwrap_or("0000");
        Ok(EkycVerifyResult {
            verified: true,
            provider_ref: format!("mock-apicoid-{suffix}"),
            reject_reason: None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ApiCoIdEkyc {
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
}

#[derive(Debug, Serialize)]
struct ApiCoIdRequest<'a> {
    nik: &'a str,
    name: &'a str,
    ktp_url: &'a str,
    selfie_url: &'a str,
}

#[derive(Debug, Deserialize)]
struct ApiCoIdResponse {
    is_success: Option<bool>,
    verified: Option<bool>,
    reference_id: Option<String>,
    message: Option<String>,
}

impl ApiCoIdEkyc {
    pub fn new(api_key: impl Into<String>) -> AppResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|err| AppError::Internal(format!("Gagal membuat HTTP client e-KYC: {err}")))?;

        Ok(Self {
            client,
            endpoint: DEFAULT_APICOID_URL.to_owned(),
            api_key: api_key.into(),
        })
    }
}

#[async_trait]
impl EkycProvider for ApiCoIdEkyc {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    async fn verify_identity(&self, input: EkycVerifyInput) -> AppResult<EkycVerifyResult> {
        if self.api_key.trim().is_empty() {
            return Err(AppError::ExternalService(
                "API_CO_ID_KEY belum dikonfigurasi.".to_owned(),
            ));
        }

        let resp = self
            .client
            .post(&self.endpoint)
            .header("x-api-co-id", &self.api_key)
            .json(&ApiCoIdRequest {
                nik: &input.nik,
                name: &input.full_name,
                ktp_url: &input.ktp_image_url,
                selfie_url: &input.selfie_image_url,
            })
            .send()
            .await
            .map_err(|err| {
                AppError::ExternalService(format!("Gagal menghubungi api.co.id: {err}"))
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            return Err(AppError::ExternalService(format!(
                "api.co.id mengembalikan status HTTP {status}"
            )));
        }

        let payload: ApiCoIdResponse = resp.json().await.map_err(|err| {
            AppError::ExternalService(format!("Respons JSON api.co.id tidak valid: {err}"))
        })?;

        let verified = payload.verified.unwrap_or(false) && payload.is_success.unwrap_or(true);
        let provider_ref = payload
            .reference_id
            .unwrap_or_else(|| "apicoid-ref".to_owned());
        let reject_reason =
            if verified {
                None
            } else {
                Some(payload.message.unwrap_or_else(|| {
                    "Data KTP atau swafoto belum cocok dengan Dukcapil.".to_owned()
                }))
            };

        Ok(EkycVerifyResult {
            verified,
            provider_ref,
            reject_reason,
        })
    }
}
