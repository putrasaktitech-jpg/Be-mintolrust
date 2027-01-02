//! Client dan kontrak trait untuk vendor eksternal Mintol.
//! Trait hanya dipakai pada batas vendor luar yang dapat berganti di masa depan.

use std::sync::Arc;

use async_trait::async_trait;
use shared::{AppConfig, AppEnv, AppError, AppResult};
use uuid::Uuid;

pub mod citcall;
pub mod doku;
pub mod doku_wallet;
pub mod ekyc_apicoid;
pub mod gemini;
pub mod gmaps;
pub mod open_maps;
pub mod push;
pub mod r2_storage;
pub mod wa_meta;

pub use citcall::CitcallOtpSender;
pub use doku::{
    BankAccountInput, BankAccountInquiry, CheckoutResult, CreateCheckoutInput, DisbursementInput,
    DisbursementOutcome, DisbursementStatusInput, DokuClient, LocalSimulatorPaymentProvider,
    NotificationHeaders, PaymentInquiry, PaymentInquiryStatus, PaymentNotification,
    SIMULATOR_CLIENT_ID, SIMULATOR_PROVIDER, holder_names_match, normalize_bank_code,
    sign_non_snap,
};
pub use doku_wallet::{
    CreateWalletAccountInput, CustomerToken, DokuWalletClient, UnbindWalletInput, WalletBinding,
    WalletError, WalletHoldCommand, WalletOp, WalletOpStatus, WalletOtpInput, WalletProvider,
    WalletResult,
};
pub use ekyc_apicoid::{ApiCoIdEkyc, EkycVerifyInput, EkycVerifyResult, LocalMockEkycProvider};
pub use gemini::{
    DiagnosisTurnInput, DiagnosisTurnResult, GeminiFlashLiteClient, ProofJudgmentInput,
    ProofJudgmentResult, ResilientAiProvider, RuleBasedAiFallback,
};
pub use gmaps::{
    GoogleMapsClient, LocalMockMapsProvider, MapPlaceSuggestion, MapReverseResult, MapRouteResult,
};
pub use open_maps::{OpenMapsClient, PlaceHit, RoadRoute};
pub use push::{
    ExpoPushProvider, FcmPushProvider, LogPushProvider, PushPayload, PushProvider,
    push_provider_from_env,
};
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
    fn payout_enabled(&self) -> bool;
    async fn create_checkout(&self, input: CreateCheckoutInput) -> AppResult<CheckoutResult>;
    fn verify_notification(
        &self,
        headers: &NotificationHeaders,
        body: &[u8],
    ) -> AppResult<PaymentNotification>;
    async fn inquire_payment(&self, external_ref: &str) -> AppResult<PaymentInquiry>;
    async fn inquire_bank_account(&self, input: BankAccountInput) -> AppResult<BankAccountInquiry>;
    /// `Err` diperlakukan sama dengan `Pending`: hasil belum pasti, dilarang kirim ulang.
    async fn disburse(&self, input: DisbursementInput) -> AppResult<DisbursementOutcome>;
    async fn inquire_disbursement(
        &self,
        input: DisbursementStatusInput,
    ) -> AppResult<DisbursementOutcome>;
}

/// Memilih penyedia pembayaran. Simulator hanya boleh dipakai di luar production.
pub fn build_payment_provider(config: &AppConfig) -> AppResult<Arc<dyn PaymentProvider>> {
    if let Some(doku) = &config.doku {
        let client = DokuClient::new(doku)?;
        if !client.payout_enabled() {
            tracing::warn!(
                "data Kirim DOKU belum lengkap: pembayaran aktif, pencairan mitra nonaktif"
            );
        }
        return Ok(Arc::new(client));
    }
    match config.app_env {
        AppEnv::Production => Err(AppError::Internal(
            "Kredensial DOKU wajib diisi di production.".to_owned(),
        )),
        AppEnv::Staging => {
            // Secret acak: staging bisa diakses publik, jadi notifikasi simulator tak boleh ditebak.
            tracing::warn!("DOKU belum diisi; memakai simulator dengan secret acak (staging)");
            Ok(Arc::new(LocalSimulatorPaymentProvider {
                webhook_secret: format!("{}{}", Uuid::new_v4(), Uuid::new_v4()),
            }))
        }
        AppEnv::Development => {
            tracing::warn!("DOKU belum diisi; memakai simulator (khusus development)");
            Ok(Arc::new(LocalSimulatorPaymentProvider::default()))
        }
    }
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

#[async_trait]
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
    async fn put(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        data: Vec<u8>,
    ) -> AppResult<()>;
    async fn get(&self, bucket: &str, key: &str) -> AppResult<Vec<u8>>;
    /// Berkas yang memang sudah tidak ada bukan kesalahan.
    async fn delete(&self, bucket: &str, key: &str) -> AppResult<()>;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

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
