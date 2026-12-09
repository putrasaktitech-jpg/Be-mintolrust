//! Adapter fallback OTP misscall via Citcall (`E1-1`).

use async_trait::async_trait;
use shared::{AppError, AppResult};

use crate::OtpSender;

pub const PROVIDER: &str = "citcall";

#[derive(Debug, Clone)]
pub struct CitcallOtpSender {
    pub api_key: String,
}

#[async_trait]
impl OtpSender for CitcallOtpSender {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    async fn send_otp(&self, _phone_e164: &str, _code: &str) -> AppResult<()> {
        if self.api_key.trim().is_empty() {
            return Err(AppError::ExternalService(
                "Kredensial Citcall belum dikonfigurasi.".to_owned(),
            ));
        }
        Err(AppError::ExternalService(
            "Citcall API belum diaktifkan pada environment ini.".to_owned(),
        ))
    }
}
