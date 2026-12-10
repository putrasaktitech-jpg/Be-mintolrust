//! Client dan kontrak trait untuk vendor eksternal Mintol.
//! Trait hanya dipakai pada batas vendor luar yang dapat berganti di masa depan.

use async_trait::async_trait;
use shared::AppResult;

pub mod citcall;
pub mod doku;
pub mod ekyc_apicoid;
pub mod gemini;
pub mod gmaps;
pub mod push;
pub mod r2_storage;
pub mod wa_meta;

pub use citcall::CitcallOtpSender;
pub use doku::{
    CheckoutResult, CreateCheckoutInput, DisbursementInput, DisbursementResult, DokuSnapClient,
    LocalSimulatorPaymentProvider, PaymentInquiryStatus, build_snap_symmetric_string_to_sign,
    sign_snap_hmac_sha512,
};
pub use ekyc_apicoid::{ApiCoIdEkyc, EkycVerifyInput, EkycVerifyResult, LocalMockEkycProvider};
pub use gemini::{
    DiagnosisTurnInput, DiagnosisTurnResult, GeminiFlashLiteClient, ProofJudgmentInput,
    ProofJudgmentResult, ResilientAiProvider, RuleBasedAiFallback,
};
pub use gmaps::{
    GoogleMapsClient, LocalMockMapsProvider, MapPlaceSuggestion, MapReverseResult, MapRouteResult,
};
pub use push::{FcmPushProvider, LogPushProvider, PushPayload, PushProvider};
pub use r2_storage::{LocalMockObjectStorage, R2ObjectStorage};
pub use wa_meta::MetaWaOtpSender;

#[async_trait]
pub trait OtpSender: Send + Sync {
    fn provider_name(&self) -> &'static str;
    async fn send_otp(&self, phone_e164: &str, code: &str) -> AppResult<()>;
}

/// Sender OTP lokal/staging yang mencetak kode ke log server (biaya Rp0).
#[derive(Debug, Default, Clone)]
pub struct LogOtpSender;

#[async_trait]
impl OtpSender for LogOtpSender {
    fn provider_name(&self) -> &'static str {
        "log"
    }

    async fn send_otp(&self, phone_e164: &str, code: &str) -> AppResult<()> {
        tracing::info!(
            provider = "log",
            phone_e164,
            otp_code = code,
            "[DEV/STAGING OTP] Kode OTP dikirim via LogOtpSender"
        );
        Ok(())
    }
}

/// Wrapper fallback berantai: coba `primary` (Meta WA), bila gagal otomatis pindah ke `fallback` (Citcall).
pub struct FallbackOtpSender {
    primary: Box<dyn OtpSender>,
    fallback: Box<dyn OtpSender>,
}

impl FallbackOtpSender {
    #[must_use]
    pub fn new(primary: Box<dyn OtpSender>, fallback: Box<dyn OtpSender>) -> Self {
        Self { primary, fallback }
    }
}

#[async_trait]
impl OtpSender for FallbackOtpSender {
    fn provider_name(&self) -> &'static str {
        "wa_meta_with_citcall_fallback"
    }

    async fn send_otp(&self, phone_e164: &str, code: &str) -> AppResult<()> {
        match self.primary.send_otp(phone_e164, code).await {
            Ok(()) => Ok(()),
            Err(primary_err) => {
                tracing::warn!(
                    primary = self.primary.provider_name(),
                    fallback = self.fallback.provider_name(),
                    error = %primary_err,
                    "pengiriman OTP primer gagal, beralih ke fallback"
                );
                self.fallback.send_otp(phone_e164, code).await
            }
        }
    }
}

#[async_trait]
pub trait PaymentProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    async fn create_checkout(&self, input: CreateCheckoutInput) -> AppResult<CheckoutResult>;
    async fn verify_webhook_signature(
        &self,
        timestamp: &str,
        body_bytes: &[u8],
        signature_b64: &str,
    ) -> AppResult<()>;
    async fn re_inquire(&self, external_ref: &str) -> AppResult<PaymentInquiryStatus>;
    async fn disburse_bifast(&self, input: DisbursementInput) -> AppResult<DisbursementResult>;
}

#[async_trait]
pub trait EkycProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    async fn verify_identity(&self, input: EkycVerifyInput) -> AppResult<EkycVerifyResult>;
}

#[async_trait]
pub trait MapsProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    async fn autocomplete(
        &self,
        query: &str,
        session_token: Option<&str>,
    ) -> AppResult<Vec<MapPlaceSuggestion>>;
    async fn reverse_geocode(&self, lat: f64, lng: f64) -> AppResult<MapReverseResult>;
    async fn compute_route(
        &self,
        origin_lat: f64,
        origin_lng: f64,
        dest_lat: f64,
        dest_lng: f64,
    ) -> AppResult<MapRouteResult>;
}

#[async_trait]
pub trait AiVisionProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    async fn judge_work_photo(&self, input: ProofJudgmentInput) -> AppResult<ProofJudgmentResult>;
    async fn diagnose_complaint(&self, input: DiagnosisTurnInput)
    -> AppResult<DiagnosisTurnResult>;
}

pub trait ObjectStorage: Send + Sync {
    fn provider_name(&self) -> &'static str;
    fn presign_put(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        expires_secs: u64,
    ) -> AppResult<String>;
    fn presign_get(&self, bucket: &str, key: &str, expires_secs: u64) -> AppResult<String>;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use shared::AppError;

    use super::*;

    struct FailingSender;

    #[async_trait]
    impl OtpSender for FailingSender {
        fn provider_name(&self) -> &'static str {
            "failing_primary"
        }

        async fn send_otp(&self, _phone_e164: &str, _code: &str) -> AppResult<()> {
            Err(AppError::ExternalService("timeout".to_owned()))
        }
    }

    struct RecordingSender {
        called: Arc<AtomicBool>,
    }

    #[async_trait]
    impl OtpSender for RecordingSender {
        fn provider_name(&self) -> &'static str {
            "recording_fallback"
        }

        async fn send_otp(&self, _phone_e164: &str, _code: &str) -> AppResult<()> {
            self.called.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn fallback_otp_sender_switches_when_primary_fails() {
        let called = Arc::new(AtomicBool::new(false));
        let sender = FallbackOtpSender::new(
            Box::new(FailingSender),
            Box::new(RecordingSender {
                called: Arc::clone(&called),
            }),
        );

        sender.send_otp("+6281234567890", "123456").await.unwrap();
        assert!(called.load(Ordering::SeqCst));
    }
}
