use std::env;

use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEnv {
    Development,
    Staging,
    Production,
}

impl AppEnv {
    #[must_use]
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "production" | "prod" => Self::Production,
            "staging" => Self::Staging,
            _ => Self::Development,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }
}

/// Konfigurasi inti aplikasi yang dibaca dari environment variable.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub app_env: AppEnv,
    pub api_host: String,
    pub api_port: u16,
    pub database_url: Option<String>,
    pub redis_url: Option<String>,
    pub otp_sender: String,
    pub otp_pepper: String,
    pub jwt_private_key_pem: Option<String>,
    pub jwt_public_key_pem: Option<String>,
    pub demo_login_phones: Vec<String>,
    pub enforce_device_integrity: bool,
    pub r2_endpoint: Option<String>,
    pub r2_access_key_id: Option<String>,
    pub r2_secret_access_key: Option<String>,
    pub r2_bucket_kyc: String,
    pub r2_bucket_media: String,
    pub api_co_id_key: Option<String>,
    pub nik_encryption_secret: String,
    pub gmaps_api_key: Option<String>,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, AppError> {
        let _ = dotenvy::dotenv();

        let app_env = env::var("APP_ENV")
            .map(|v| AppEnv::from_str_lossy(&v))
            .unwrap_or(AppEnv::Development);

        let api_host = env::var("API_HOST").unwrap_or_else(|_| "0.0.0.0".to_owned());
        let api_port = match env::var("API_PORT") {
            Ok(raw) => raw.parse::<u16>().map_err(|_| {
                AppError::Internal("API_PORT harus berupa angka port valid (0-65535).".to_owned())
            })?,
            Err(_) => 3000,
        };

        let database_url = non_empty_env("DATABASE_URL");
        let redis_url = non_empty_env("REDIS_URL");
        let otp_sender = env::var("OTP_SENDER").unwrap_or_else(|_| "log".to_owned());
        let otp_pepper =
            non_empty_env("OTP_PEPPER").unwrap_or_else(|| "mintol-dev-otp-pepper".to_owned());
        let jwt_private_key_pem = non_empty_env("JWT_PRIVATE_KEY_PEM");
        let jwt_public_key_pem = non_empty_env("JWT_PUBLIC_KEY_PEM");

        let demo_login_phones = env::var("DEMO_LOGIN_PHONES")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        let enforce_device_integrity = env::var("ENFORCE_DEVICE_INTEGRITY")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(app_env == AppEnv::Production);

        let r2_endpoint = non_empty_env("R2_ENDPOINT");
        let r2_access_key_id = non_empty_env("R2_ACCESS_KEY_ID");
        let r2_secret_access_key = non_empty_env("R2_SECRET_ACCESS_KEY");
        let r2_bucket_kyc =
            non_empty_env("R2_BUCKET_KYC").unwrap_or_else(|| "mintol-private-kyc".to_owned());
        let r2_bucket_media =
            non_empty_env("R2_BUCKET_MEDIA").unwrap_or_else(|| "mintol-job-media".to_owned());
        let api_co_id_key = non_empty_env("API_CO_ID_KEY");
        let nik_encryption_secret = non_empty_env("NIK_ENCRYPTION_SECRET")
            .unwrap_or_else(|| "mintol-dev-nik-encryption-secret".to_owned());
        let gmaps_api_key = non_empty_env("GMAPS_API_KEY");

        if app_env == AppEnv::Production {
            if database_url.is_none() || redis_url.is_none() {
                return Err(AppError::Internal(
                    "DATABASE_URL dan REDIS_URL wajib diisi di mode production.".to_owned(),
                ));
            }
            if jwt_private_key_pem.is_none() || jwt_public_key_pem.is_none() {
                return Err(AppError::Internal(
                    "JWT_PRIVATE_KEY_PEM dan JWT_PUBLIC_KEY_PEM wajib diisi di mode production."
                        .to_owned(),
                ));
            }
            if otp_pepper == "mintol-dev-otp-pepper" {
                return Err(AppError::Internal(
                    "OTP_PEPPER wajib diganti pada mode production.".to_owned(),
                ));
            }
            if nik_encryption_secret == "mintol-dev-nik-encryption-secret" {
                return Err(AppError::Internal(
                    "NIK_ENCRYPTION_SECRET wajib diganti pada mode production.".to_owned(),
                ));
            }
        }

        Ok(Self {
            app_env,
            api_host,
            api_port,
            database_url,
            redis_url,
            otp_sender,
            otp_pepper,
            jwt_private_key_pem,
            jwt_public_key_pem,
            demo_login_phones,
            enforce_device_integrity,
            r2_endpoint,
            r2_access_key_id,
            r2_secret_access_key,
            r2_bucket_kyc,
            r2_bucket_media,
            api_co_id_key,
            nik_encryption_secret,
            gmaps_api_key,
        })
    }

    #[must_use]
    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.api_host, self.api_port)
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}
