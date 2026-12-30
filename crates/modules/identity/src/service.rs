use std::sync::Arc;

use adapters::OtpSender;
use chrono::{DateTime, Duration, Utc};
use redis::aio::ConnectionManager;
use serde::Serialize;
use shared::{AppError, AppResult};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    crypto::{
        generate_otp_code, generate_refresh_token, hash_otp_code, hash_pin_argon2id,
        hash_refresh_token, verify_otp_code, verify_pin_argon2id,
    },
    jwt::{ACCESS_TOKEN_TTL_SECS, JwtKeys},
    phone::normalize_indonesian_phone,
    rate_limit::{OtpRateLimitConfig, check_and_record_otp_rate_limit},
    repo,
};

pub const OTP_TTL_MINUTES: i64 = 5;
pub const OTP_MAX_ATTEMPTS: i32 = 5;
pub const REFRESH_TOKEN_TTL_DAYS: i64 = 30;
pub const PIN_MAX_ATTEMPTS: i32 = 5;
pub const PIN_LOCK_MINUTES: i64 = 15;

#[derive(Debug, Clone)]
pub struct IdentityConfig {
    pub otp_pepper: String,
    pub demo_login_phones: Vec<String>,
    pub enforce_device_integrity: bool,
    pub rate_limit: OtpRateLimitConfig,
}

#[derive(Clone)]
pub struct IdentityService {
    pub pool: PgPool,
    pub redis: ConnectionManager,
    pub jwt: JwtKeys,
    pub otp_sender: Arc<dyn OtpSender>,
    pub config: IdentityConfig,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthTokensDto {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in_secs: i64,
    pub token_type: &'static str,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AccountProfileDto {
    pub id: Uuid,
    pub phone_e164: String,
    pub name: String,
    pub role: String,
    pub has_pin: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ConsentDto {
    pub id: Uuid,
    pub kind: String,
    pub version: String,
    pub accepted_at: DateTime<Utc>,
    pub withdrawn_at: Option<DateTime<Utc>>,
}

impl IdentityService {
    pub async fn request_otp(
        &self,
        raw_phone: &str,
        audience: &str,
        client_ip: &str,
        device_id: &str,
        integrity_token: Option<&str>,
    ) -> AppResult<()> {
        let phone_e164 = normalize_indonesian_phone(raw_phone)?;
        let audience = validate_public_audience(audience)?;
        let trimmed_device = device_id.trim();
        if trimmed_device.is_empty() {
            return Err(AppError::Validation(
                "Identitas perangkat (device_id) wajib disertakan.".to_owned(),
            ));
        }

        if self.config.enforce_device_integrity
            && integrity_token.is_none_or(|t| t.trim().is_empty())
        {
            return Err(AppError::Forbidden);
        }

        let mut redis_conn = self.redis.clone();
        check_and_record_otp_rate_limit(
            &mut redis_conn,
            client_ip,
            &phone_e164,
            trimmed_device,
            &self.config.rate_limit,
        )
        .await?;

        // Panel admin: OTP hanya dikirim ke nomor staf terdaftar. Balasan tetap sama agar
        // orang luar tidak bisa menebak nomor mana yang merupakan staf.
        if audience == "admin"
            && repo::find_staff_account_by_phone(&self.pool, &phone_e164)
                .await?
                .is_none()
        {
            return Ok(());
        }

        let is_demo = audience != "admin"
            && self
                .config
                .demo_login_phones
                .iter()
                .any(|p| p == &phone_e164);
        let code = if is_demo {
            "123456".to_owned()
        } else {
            generate_otp_code()
        };

        let code_hash = hash_otp_code(&self.config.otp_pepper, &phone_e164, &code)?;
        let expires_at = Utc::now() + Duration::minutes(OTP_TTL_MINUTES);

        repo::insert_otp_challenge(&self.pool, &phone_e164, audience, &code_hash, expires_at)
            .await?;

        self.otp_sender.send_otp(&phone_e164, &code).await
    }

    pub async fn verify_otp(
        &self,
        raw_phone: &str,
        audience: &str,
        code: &str,
    ) -> AppResult<AuthTokensDto> {
        let phone_e164 = normalize_indonesian_phone(raw_phone)?;
        let audience = validate_public_audience(audience)?;

        let challenge = repo::find_latest_active_otp_challenge(&self.pool, &phone_e164, audience)
            .await?
            .ok_or_else(|| {
                AppError::Validation(
                    "Kode OTP belum diminta atau sudah kedaluwarsa. Silakan minta kode baru."
                        .to_owned(),
                )
            })?;

        if challenge.expires_at < Utc::now() {
            repo::mark_otp_consumed(&self.pool, challenge.id).await?;
            return Err(AppError::Validation(
                "Kode OTP sudah kedaluwarsa. Silakan minta kode baru.".to_owned(),
            ));
        }

        let valid = verify_otp_code(
            &self.config.otp_pepper,
            &phone_e164,
            code,
            &challenge.code_hash,
        )?;

        if !valid {
            let next_attempts = challenge.attempts + 1;
            let burn = next_attempts >= OTP_MAX_ATTEMPTS;
            repo::increment_otp_attempts(&self.pool, challenge.id, burn).await?;
            if burn {
                return Err(AppError::Validation(
                    "Kode OTP salah 5 kali berturut-turut dan sudah hangus. Silakan minta kode baru."
                        .to_owned(),
                ));
            }
            return Err(AppError::Validation(
                "Kode OTP tidak sesuai. Periksa kembali pesanmu.".to_owned(),
            ));
        }

        repo::mark_otp_consumed(&self.pool, challenge.id).await?;

        let account = match audience {
            "admin" => repo::find_staff_account_by_phone(&self.pool, &phone_e164)
                .await?
                .ok_or(AppError::Forbidden)?,
            "mitra" => repo::upsert_account_by_phone(&self.pool, &phone_e164, "MITRA").await?,
            _ => repo::upsert_account_by_phone(&self.pool, &phone_e164, "CUSTOMER").await?,
        };
        ensure_account_active(&account)?;

        self.issue_session(account.id, &account.role, audience)
            .await
    }

    pub async fn refresh_session(&self, raw_refresh_token: &str) -> AppResult<AuthTokensDto> {
        let trimmed = raw_refresh_token.trim();
        if trimmed.is_empty() {
            return Err(AppError::Unauthorized);
        }

        let token_hash = hash_refresh_token(trimmed);
        let stored = repo::find_refresh_token_by_hash(&self.pool, &token_hash)
            .await?
            .ok_or(AppError::Unauthorized)?;

        // Deteksi pencurian / reuse token: token yang sudah dipakai ulang -> cabut 1 family_id seketika!
        if stored.revoked_at.is_some() {
            tracing::warn!(
                account_id = %stored.account_id,
                family_id = %stored.family_id,
                "terdeteksi reuse refresh token, mencabut seluruh sesi family_id"
            );
            repo::revoke_refresh_token_family(&self.pool, stored.family_id).await?;
            return Err(AppError::Unauthorized);
        }

        if stored.expires_at < Utc::now() {
            return Err(AppError::Unauthorized);
        }

        let account = repo::find_account_by_id(&self.pool, stored.account_id)
            .await?
            .ok_or(AppError::Unauthorized)?;
        ensure_account_active(&account)?;

        let new_raw_refresh = generate_refresh_token();
        let new_hash = hash_refresh_token(&new_raw_refresh);
        let new_expires_at = Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS);

        repo::rotate_refresh_token(
            &self.pool,
            stored.id,
            account.id,
            &stored.audience,
            stored.family_id,
            &new_hash,
            new_expires_at,
        )
        .await?;

        let access_token =
            self.jwt
                .sign_access_token(account.id, &account.role, &stored.audience)?;

        Ok(AuthTokensDto {
            access_token,
            refresh_token: new_raw_refresh,
            expires_in_secs: ACCESS_TOKEN_TTL_SECS,
            token_type: "Bearer",
        })
    }

    pub async fn logout(&self, raw_refresh_token: &str) -> AppResult<()> {
        let token_hash = hash_refresh_token(raw_refresh_token.trim());
        if let Some(stored) = repo::find_refresh_token_by_hash(&self.pool, &token_hash).await? {
            repo::revoke_refresh_token_family(&self.pool, stored.family_id).await?;
        }
        Ok(())
    }

    pub async fn get_me(&self, account_id: Uuid) -> AppResult<AccountProfileDto> {
        let account = repo::find_account_by_id(&self.pool, account_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Akun tidak ditemukan.".to_owned()))?;
        ensure_account_active(&account)?;
        let has_pin = repo::has_pin(&self.pool, account_id).await?;

        Ok(AccountProfileDto {
            id: account.id,
            phone_e164: account.phone_e164,
            name: account.name,
            role: account.role,
            has_pin,
        })
    }

    pub async fn update_me(&self, account_id: Uuid, name: &str) -> AppResult<AccountProfileDto> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 80 {
            return Err(AppError::Validation(
                "Nama harus berisi 1 sampai 80 karakter.".to_owned(),
            ));
        }

        let account = repo::update_account_name(&self.pool, account_id, trimmed).await?;
        let has_pin = repo::has_pin(&self.pool, account_id).await?;
        Ok(AccountProfileDto {
            id: account.id,
            phone_e164: account.phone_e164,
            name: account.name,
            role: account.role,
            has_pin,
        })
    }

    pub async fn delete_me_anonymize(&self, account_id: Uuid) -> AppResult<()> {
        repo::anonymize_account_and_revoke_sessions(&self.pool, account_id).await
    }

    pub async fn get_pin_status(&self, account_id: Uuid) -> AppResult<bool> {
        repo::has_pin(&self.pool, account_id).await
    }

    pub async fn set_pin(&self, account_id: Uuid, pin: &str) -> AppResult<()> {
        let hash = hash_pin_argon2id(pin)?;
        repo::upsert_account_pin(&self.pool, account_id, &hash).await
    }

    pub async fn verify_pin_login(&self, account_id: Uuid, pin: &str) -> AppResult<()> {
        verify_account_pin(&self.pool, account_id, pin).await
    }

    pub async fn list_consents(&self, account_id: Uuid) -> AppResult<Vec<ConsentDto>> {
        let rows = repo::list_user_consents(&self.pool, account_id).await?;
        Ok(rows
            .into_iter()
            .map(|r| ConsentDto {
                id: r.id,
                kind: r.kind,
                version: r.version,
                accepted_at: r.accepted_at,
                withdrawn_at: r.withdrawn_at,
            })
            .collect())
    }

    pub async fn accept_consent(
        &self,
        account_id: Uuid,
        kind: &str,
        version: &str,
    ) -> AppResult<ConsentDto> {
        let k = kind.trim();
        let v = version.trim();
        if k.is_empty() || v.is_empty() {
            return Err(AppError::Validation(
                "Jenis dan versi persetujuan UU PDP wajib diisi.".to_owned(),
            ));
        }

        let r = repo::upsert_user_consent(&self.pool, account_id, k, v).await?;
        Ok(ConsentDto {
            id: r.id,
            kind: r.kind,
            version: r.version,
            accepted_at: r.accepted_at,
            withdrawn_at: r.withdrawn_at,
        })
    }

    pub async fn withdraw_consent(&self, account_id: Uuid, kind: &str) -> AppResult<()> {
        repo::withdraw_user_consent(&self.pool, account_id, kind.trim()).await
    }

    pub async fn register_device(
        &self,
        account_id: Uuid,
        audience: &str,
        push_token: &str,
        platform: &str,
        device_id: &str,
        integrity_verified: bool,
    ) -> AppResult<()> {
        let token = push_token.trim();
        let dev = device_id.trim();
        if token.is_empty() || dev.is_empty() {
            return Err(AppError::Validation(
                "push_token dan device_id wajib diisi.".to_owned(),
            ));
        }
        let plat = match platform.trim().to_ascii_lowercase().as_str() {
            "android" => "android",
            "ios" => "ios",
            "web" => "web",
            _ => {
                return Err(AppError::Validation(
                    "Platform perangkat harus android, ios, atau web.".to_owned(),
                ));
            }
        };

        repo::upsert_device(
            &self.pool,
            token,
            account_id,
            audience,
            plat,
            dev,
            integrity_verified,
        )
        .await
    }

    pub async fn delete_device(&self, account_id: Uuid, push_token: &str) -> AppResult<()> {
        repo::delete_device(&self.pool, account_id, push_token).await
    }

    async fn issue_session(
        &self,
        account_id: Uuid,
        role: &str,
        audience: &str,
    ) -> AppResult<AuthTokensDto> {
        let access_token = self.jwt.sign_access_token(account_id, role, audience)?;
        let raw_refresh = generate_refresh_token();
        let token_hash = hash_refresh_token(&raw_refresh);
        let family_id = Uuid::new_v4();
        let expires_at = Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS);

        repo::insert_refresh_token(
            &self.pool,
            account_id,
            audience,
            family_id,
            &token_hash,
            expires_at,
        )
        .await?;

        Ok(AuthTokensDto {
            access_token,
            refresh_token: raw_refresh,
            expires_in_secs: ACCESS_TOKEN_TTL_SECS,
            token_type: "Bearer",
        })
    }
}

/// Fungsi publik lintas-modul (Aturan DOMA): memverifikasi PIN Argon2id milik akun
/// dan mengunci akun 15 menit setelah 5× salah berturut-turut.
pub async fn verify_account_pin(pool: &PgPool, account_id: Uuid, pin: &str) -> AppResult<()> {
    let row = repo::find_account_pin(pool, account_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Kamu belum mengatur PIN keamanan.".to_owned()))?;

    if let Some(until) = row.locked_until
        && until > Utc::now()
    {
        return Err(AppError::RateLimited);
    }

    if verify_pin_argon2id(pin, &row.argon2_hash)? {
        repo::reset_pin_failures(pool, account_id).await?;
        return Ok(());
    }

    let next_attempts = row.failed_attempts + 1;
    let locked_until = if next_attempts >= PIN_MAX_ATTEMPTS {
        Some(Utc::now() + Duration::minutes(PIN_LOCK_MINUTES))
    } else {
        None
    };

    repo::record_pin_failure(pool, account_id, next_attempts, locked_until).await?;

    if locked_until.is_some() {
        return Err(AppError::RateLimited);
    }

    Err(AppError::Validation(
        "PIN keamanan yang kamu masukkan salah.".to_owned(),
    ))
}

fn validate_public_audience(audience: &str) -> AppResult<&'static str> {
    match audience.trim().to_ascii_lowercase().as_str() {
        "customer" => Ok("customer"),
        "mitra" => Ok("mitra"),
        "admin" => Ok("admin"),
        _ => Err(AppError::Validation(
            "Audience harus bernilai 'customer', 'mitra', atau 'admin'.".to_owned(),
        )),
    }
}

fn ensure_account_active(account: &repo::AccountRow) -> AppResult<()> {
    if account.banned_at.is_some() || account.deleted_at.is_some() {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
