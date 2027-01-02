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
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "production" | "prod" => Some(Self::Production),
            "staging" => Some(Self::Staging),
            "" | "development" | "dev" | "local" | "test" => Some(Self::Development),
            _ => None,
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

pub const DOKU_PRODUCTION_BASE_URL: &str = "https://api.doku.com";
pub const DOKU_SANDBOX_BASE_URL: &str = "https://api-sandbox.doku.com";
pub const DOKU_DEFAULT_NOTIFICATION_PATH: &str = "/v1/webhooks/doku";

/// Data pengirim & kunci SNAP untuk pencairan `Kirim DOKU` (BI-FAST).
#[derive(Clone)]
pub struct DokuPayoutConfig {
    pub private_key_pem: String,
    pub sender_name: String,
    pub sender_phone: String,
    pub sender_id_number: String,
    pub sender_id_type: String,
}

/// Embedded Wallet DOKU: pelanggan membayar dari DOKU Wallet miliknya sendiri.
#[derive(Clone)]
pub struct DokuWalletConfig {
    pub private_key_pem: String,
    /// Kunci AES pembuka authCode; bawaan DOKU sama dengan Secret Key.
    pub aes_key: String,
    /// `true` bila DOKU meminta `amount` sebagai `{ value, currency }`, bukan teks.
    pub amount_as_object: bool,
    /// Alamat publik API ini, tujuan kembali dari halaman DOKU.
    pub public_url: String,
    /// Tautan yang membuka aplikasi pelanggan setelah proses di DOKU.
    pub app_return_url: String,
}

/// Kredensial DOKU. Sengaja tidak menurunkan `Debug` agar rahasia tidak ikut tercetak di log.
#[derive(Clone)]
pub struct DokuConfig {
    pub base_url: String,
    pub client_id: String,
    pub secret_key: String,
    pub notification_path: String,
    /// `None` bila data Kirim DOKU belum diisi: pembayaran tetap jalan, pencairan ditolak.
    pub payout: Option<DokuPayoutConfig>,
    /// `None` = fitur mati (bawaan).
    pub wallet: Option<DokuWalletConfig>,
}

/// Konfigurasi inti aplikasi yang dibaca dari environment variable.
#[derive(Clone)]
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
    pub doku: Option<DokuConfig>,
    /// Nomor pemilik platform yang otomatis menjadi SUPERADMIN saat API menyala.
    pub superadmin_phone: Option<String>,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, AppError> {
        let _ = dotenvy::dotenv();

        let raw_env = env::var("APP_ENV").unwrap_or_default();
        let app_env = AppEnv::parse(&raw_env).ok_or_else(|| {
            AppError::Internal(format!(
                "APP_ENV='{raw_env}' tidak dikenali; gunakan development, staging, atau production."
            ))
        })?;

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
        let jwt_private_key_pem = pem_env("JWT_PRIVATE_KEY_PEM");
        let jwt_public_key_pem = pem_env("JWT_PUBLIC_KEY_PEM");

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

        let doku = load_doku_config(app_env)?;

        if app_env == AppEnv::Production {
            let mut problems = missing_production_vars(&otp_sender);
            if otp_pepper == "mintol-dev-otp-pepper" {
                problems.push("OTP_PEPPER (masih nilai development)".to_owned());
            }
            if nik_encryption_secret == "mintol-dev-nik-encryption-secret" {
                problems.push("NIK_ENCRYPTION_SECRET (masih nilai development)".to_owned());
            }
            if non_empty_env("DEMO_LOGIN_PHONES").is_some() {
                problems.push("DEMO_LOGIN_PHONES (wajib kosong di production)".to_owned());
            }
            if !problems.is_empty() {
                return Err(AppError::Internal(format!(
                    "Konfigurasi production belum lengkap, perbaiki: {}.",
                    problems.join(", ")
                )));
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
            doku,
            superadmin_phone: non_empty_env("SUPERADMIN_PHONE"),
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

fn bool_env(key: &str) -> bool {
    non_empty_env(key)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// PEM di file `.env` / panel hosting lazim ditulis satu baris dengan `\n` literal.
fn pem_env(key: &str) -> Option<String> {
    non_empty_env(key).map(|v| v.replace("\\n", "\n"))
}

/// Variabel yang bila kosong akan membuat aplikasi diam-diam memakai mock/simulator.
fn missing_production_vars(otp_sender: &str) -> Vec<String> {
    let mut missing: Vec<String> = [
        "DATABASE_URL",
        "REDIS_URL",
        "JWT_PRIVATE_KEY_PEM",
        "JWT_PUBLIC_KEY_PEM",
        "DOKU_CLIENT_ID",
        "DOKU_SECRET_KEY",
        "R2_ENDPOINT",
        "R2_ACCESS_KEY_ID",
        "R2_SECRET_ACCESS_KEY",
        "API_CO_ID_KEY",
        "GMAPS_API_KEY",
        "WA_PHONE_NUMBER_ID",
        "WA_CLOUD_TOKEN",
        "SUPERADMIN_PHONE",
        "LEGAL_ENTITY",
        "LEGAL_ADDRESS",
        "LEGAL_CONTACT",
    ]
    .into_iter()
    .filter(|key| non_empty_env(key).is_none())
    .map(ToOwned::to_owned)
    .collect();

    if !otp_sender.trim().eq_ignore_ascii_case("wa_meta") {
        missing.push("OTP_SENDER (harus wa_meta)".to_owned());
    }
    missing
}

fn load_doku_config(app_env: AppEnv) -> Result<Option<DokuConfig>, AppError> {
    let doku_env = non_empty_env("DOKU_ENV")
        .unwrap_or_else(|| "sandbox".to_owned())
        .trim()
        .to_ascii_lowercase();
    let base_url = resolve_doku_base_url(app_env, &doku_env, non_empty_env("DOKU_BASE_URL"))?;

    let (client_id, secret_key) = match (
        non_empty_env("DOKU_CLIENT_ID"),
        non_empty_env("DOKU_SECRET_KEY"),
    ) {
        (Some(id), Some(secret)) => (id.trim().to_owned(), secret.trim().to_owned()),
        (None, None) if bool_env("DOKU_EMBEDDED_WALLET") => {
            return Err(AppError::Internal(
                "DOKU_EMBEDDED_WALLET=true membutuhkan DOKU_CLIENT_ID dan DOKU_SECRET_KEY."
                    .to_owned(),
            ));
        }
        (None, None) => return Ok(None),
        _ => {
            return Err(AppError::Internal(
                "DOKU_CLIENT_ID dan DOKU_SECRET_KEY harus diisi berpasangan.".to_owned(),
            ));
        }
    };

    let notification_path = non_empty_env("DOKU_NOTIFICATION_PATH")
        .unwrap_or_else(|| DOKU_DEFAULT_NOTIFICATION_PATH.to_owned());

    let payout_vars = [
        pem_env("DOKU_PRIVATE_KEY_PEM"),
        non_empty_env("DOKU_SENDER_NAME"),
        non_empty_env("DOKU_SENDER_PHONE"),
        non_empty_env("DOKU_SENDER_ID_NUMBER"),
    ];
    let payout = match payout_vars {
        [
            Some(private_key_pem),
            Some(sender_name),
            Some(sender_phone),
            Some(sender_id_number),
        ] => Some(DokuPayoutConfig {
            private_key_pem,
            sender_name,
            sender_phone,
            sender_id_number,
            sender_id_type: non_empty_env("DOKU_SENDER_ID_TYPE")
                .unwrap_or_else(|| "KTP".to_owned()),
        }),
        _ => None,
    };

    let wallet = if bool_env("DOKU_EMBEDDED_WALLET") {
        Some(resolve_doku_wallet(
            pem_env("DOKU_PRIVATE_KEY_PEM"),
            non_empty_env("DOKU_PUBLIC_URL"),
            non_empty_env("DOKU_WALLET_APP_URL"),
            non_empty_env("DOKU_WALLET_AES_KEY").unwrap_or_else(|| secret_key.clone()),
            bool_env("DOKU_WALLET_AMOUNT_OBJECT"),
        )?)
    } else {
        None
    };

    Ok(Some(DokuConfig {
        base_url,
        client_id,
        secret_key,
        notification_path,
        payout,
        wallet,
    }))
}

/// Setengah terisi lebih berbahaya daripada mati, jadi aplikasi menolak menyala.
fn resolve_doku_wallet(
    private_key_pem: Option<String>,
    public_url: Option<String>,
    app_return_url: Option<String>,
    aes_key: String,
    amount_as_object: bool,
) -> Result<DokuWalletConfig, AppError> {
    let private_key_pem = private_key_pem.ok_or_else(|| {
        AppError::Internal("DOKU_EMBEDDED_WALLET=true membutuhkan DOKU_PRIVATE_KEY_PEM.".to_owned())
    })?;
    let public_url = public_url
        .map(|url| url.trim().trim_end_matches('/').to_owned())
        .filter(|url| url.starts_with("https://"))
        .ok_or_else(|| {
            AppError::Internal(
                "DOKU_EMBEDDED_WALLET=true membutuhkan DOKU_PUBLIC_URL berawalan https://."
                    .to_owned(),
            )
        })?;
    Ok(DokuWalletConfig {
        private_key_pem,
        aes_key,
        amount_as_object,
        public_url,
        app_return_url: app_return_url.unwrap_or_else(|| "krayo://saldo".to_owned()),
    })
}

/// Menjaga uang asli dan uang uji tidak tertukar: `APP_ENV=production` hanya boleh memakai
/// DOKU production, dan selain production tidak boleh menyentuh DOKU production.
fn resolve_doku_base_url(
    app_env: AppEnv,
    doku_env: &str,
    override_url: Option<String>,
) -> Result<String, AppError> {
    match (app_env, doku_env) {
        (AppEnv::Production, "production") => Ok(DOKU_PRODUCTION_BASE_URL.to_owned()),
        (AppEnv::Production, _) => Err(AppError::Internal(
            "DOKU_ENV wajib 'production' saat APP_ENV=production.".to_owned(),
        )),
        (_, "sandbox") => {
            let url = override_url.unwrap_or_else(|| DOKU_SANDBOX_BASE_URL.to_owned());
            if url.contains("//api.doku.com") {
                return Err(AppError::Internal(
                    "DOKU_BASE_URL production tidak boleh dipakai di luar APP_ENV=production."
                        .to_owned(),
                ));
            }
            Ok(url)
        }
        _ => Err(AppError::Internal(
            "DOKU_ENV harus 'sandbox' di luar APP_ENV=production.".to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_env_typo_is_rejected_instead_of_falling_back_to_development() {
        assert_eq!(AppEnv::parse("Production"), Some(AppEnv::Production));
        assert_eq!(AppEnv::parse(""), Some(AppEnv::Development));
        assert_eq!(AppEnv::parse("prodution"), None);
    }

    #[test]
    fn doku_wallet_refuses_half_filled_configuration() {
        let resolve = |pem: Option<&str>, url: Option<&str>| {
            resolve_doku_wallet(
                pem.map(ToOwned::to_owned),
                url.map(ToOwned::to_owned),
                None,
                "kunci".to_owned(),
                false,
            )
        };
        assert!(resolve(None, Some("https://api.uji.test")).is_err());
        assert!(resolve(Some("pem"), None).is_err());
        assert!(resolve(Some("pem"), Some("http://api.uji.test")).is_err());
        let wallet = resolve(Some("pem"), Some("https://api.uji.test/")).unwrap();
        assert_eq!(wallet.public_url, "https://api.uji.test");
        assert_eq!(wallet.app_return_url, "krayo://saldo");
    }

    #[test]
    fn doku_environment_can_never_be_mixed_up() {
        assert_eq!(
            resolve_doku_base_url(AppEnv::Production, "production", None).unwrap(),
            DOKU_PRODUCTION_BASE_URL
        );
        assert!(resolve_doku_base_url(AppEnv::Production, "sandbox", None).is_err());
        assert!(resolve_doku_base_url(AppEnv::Staging, "production", None).is_err());
        assert!(
            resolve_doku_base_url(
                AppEnv::Staging,
                "sandbox",
                Some(DOKU_PRODUCTION_BASE_URL.to_owned())
            )
            .is_err()
        );
        assert_eq!(
            resolve_doku_base_url(AppEnv::Staging, "sandbox", None).unwrap(),
            DOKU_SANDBOX_BASE_URL
        );
    }
}
