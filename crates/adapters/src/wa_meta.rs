//! Adapter OTP WhatsApp Cloud API Meta (`E1-1`).

use async_trait::async_trait;
use shared::{AppError, AppResult};

use crate::OtpSender;

pub const PROVIDER: &str = "wa_meta";

#[derive(Debug, Clone)]
pub struct MetaWaOtpSender {
    pub phone_number_id: String,
    pub access_token: String,
}

#[async_trait]
impl OtpSender for MetaWaOtpSender {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    async fn send_otp(&self, _phone_e164: &str, _code: &str) -> AppResult<()> {
        if self.phone_number_id.trim().is_empty() || self.access_token.trim().is_empty() {
            return Err(AppError::ExternalService(
                "Kredensial Meta WhatsApp Cloud API belum dikonfigurasi.".to_owned(),
            ));
        }
        // Implementasi HTTP POST ke graph.facebook.com dengan timeout 10s diaktifkan saat kredensial Meta WABA siap.
        Err(AppError::ExternalService(
            "Meta WhatsApp Cloud API belum diaktifkan pada environment ini.".to_owned(),
        ))
    }
}
