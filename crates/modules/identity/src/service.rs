use std::sync::Arc;

use adapters::OtpSender;
use axum::http::StatusCode;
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
        hash_refresh_token, validate_new_pin, validate_pin_format, verify_otp_code,
        verify_pin_argon2id,
    },
    jwt::{ACCESS_TOKEN_TTL_SECS, JwtKeys},
    phone::normalize_indonesian_phone,
    rate_limit::{
        OtpRateLimitConfig, check_and_record_otp_rate_limit, clear_resend_wait, resend_wait_secs,
    },
    repo,
};

pub const OTP_TTL_MINUTES: i64 = 5;
pub const OTP_MAX_ATTEMPTS: i32 = 5;
pub const REFRESH_TOKEN_TTL_DAYS: i64 = 30;
/// Token yang baru ditukar masih boleh diulang selama ini bila balasannya hilang di jalan.
pub const REFRESH_RETRY_MINUTES: i64 = 10;
/// HP yang pernah masuk dengan kode WhatsApp boleh masuk dengan PIN selama ini.
pub const TRUSTED_DEVICE_TTL_DAYS: i64 = 180;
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

#[derive(Debug, Clone, Copy)]
pub struct PinState {
    pub is_set: bool,
    pub locked_until: Option<DateTime<Utc>>,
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
        device_id: Option<&str>,
        integrity_token: Option<&str>,
    ) -> AppResult<()> {
        let phone_e164 = normalize_indonesian_phone(raw_phone)?;
        let audience = validate_public_audience(audience)?;
        let device_id = device_id.map(str::trim);
        if device_id.is_some_and(str::is_empty) {
            return Err(AppError::Validation(
                "Identitas perangkat (device_id) wajib disertakan.".to_owned(),
            ));
        }

        if self.config.enforce_device_integrity
            && device_id.is_some()
            && integrity_token.is_none_or(|t| t.trim().is_empty())
        {
            return Err(AppError::Forbidden);
        }

        let mut redis_conn = self.redis.clone();
        check_and_record_otp_rate_limit(
            &mut redis_conn,
            client_ip,
            &phone_e164,
            device_id,
            audience,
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

        let challenge_id =
            repo::insert_otp_challenge(&self.pool, &phone_e164, audience, &code_hash, expires_at)
                .await?;

        if let Err(err) = self.otp_sender.send_otp(&phone_e164, &code).await {
            // Kode yang tidak pernah terkirim tidak boleh menahan tombol kirim ulang.
            repo::delete_otp_challenge(&self.pool, challenge_id).await?;
            clear_resend_wait(&mut redis_conn, &phone_e164, audience).await?;
            return Err(err);
        }
        Ok(())
    }

    /// Sisa detik sebelum kode baru boleh diminta; 0 = boleh sekarang.
    pub async fn otp_resend_wait(&self, raw_phone: &str, audience: &str) -> AppResult<i64> {
        let phone_e164 = normalize_indonesian_phone(raw_phone)?;
        let audience = validate_public_audience(audience)?;
        resend_wait_secs(&mut self.redis.clone(), &phone_e164, audience).await
    }

    pub async fn verify_otp(
        &self,
        raw_phone: &str,
        audience: &str,
        code: &str,
    ) -> AppResult<AuthTokensDto> {
        let phone_e164 = normalize_indonesian_phone(raw_phone)?;
        let audience = validate_public_audience(audience)?;

        self.consume_otp(&phone_e164, audience, code).await?;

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

    /// Memeriksa dan memakai kode OTP terbaru; dipakai saat masuk dan saat membuat ulang PIN.
    async fn consume_otp(&self, phone_e164: &str, audience: &str, code: &str) -> AppResult<()> {
        let stale = || {
            AppError::Validation(
                "Kode OTP sudah tidak berlaku. Silakan minta kode baru.".to_owned(),
            )
        };
        let burned = || {
            AppError::Validation(
                "Kode OTP salah 5 kali dan sudah hangus. Silakan minta kode baru.".to_owned(),
            )
        };

        let challenge = repo::find_latest_otp_challenge(&self.pool, phone_e164, audience)
            .await?
            .ok_or_else(stale)?;
        if challenge.consumed_at.is_some() || challenge.expires_at <= Utc::now() {
            return Err(stale());
        }

        let attempts = repo::claim_otp_attempt(&self.pool, challenge.id, OTP_MAX_ATTEMPTS)
            .await?
            .ok_or_else(burned)?;

        if !verify_otp_code(
            &self.config.otp_pepper,
            phone_e164,
            code,
            &challenge.code_hash,
        )? {
            if attempts >= OTP_MAX_ATTEMPTS {
                return Err(burned());
            }
            return Err(AppError::Validation(
                "Kode OTP tidak sesuai. Periksa kembali pesanmu.".to_owned(),
            ));
        }

        if !repo::consume_otp(&self.pool, challenge.id).await? {
            return Err(stale());
        }
        clear_resend_wait(&mut self.redis.clone(), phone_e164, audience).await
    }

    pub async fn refresh_session(&self, raw_refresh_token: &str) -> AppResult<AuthTokensDto> {
        let new_raw_refresh = generate_refresh_token();
        let session = repo::rotate_refresh_token(
            &self.pool,
            &hash_refresh_token(raw_refresh_token.trim()),
            &hash_refresh_token(&new_raw_refresh),
            Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS),
            Duration::minutes(REFRESH_RETRY_MINUTES),
        )
        .await?
        .ok_or(AppError::Unauthorized)?;

        let account = repo::find_account_by_id(&self.pool, session.account_id)
            .await?
            .ok_or(AppError::Unauthorized)?;
        ensure_account_active(&account)?;

        Ok(AuthTokensDto {
            access_token: self.jwt.sign_access_token(
                account.id,
                &account.role,
                &session.audience,
            )?,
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
        let account = self.require_account(account_id).await?;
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
        if trimmed.is_empty() || trimmed.chars().count() > 80 {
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

    /// Pemanggil wajib memastikan tidak ada pesanan atau uang yang masih berjalan.
    pub async fn delete_me_anonymize(&self, account_id: Uuid) -> AppResult<()> {
        repo::anonymize_account_and_revoke_sessions(&self.pool, account_id).await
    }

    pub async fn get_pin_status(&self, account_id: Uuid) -> AppResult<PinState> {
        let row = repo::find_account_pin(&self.pool, account_id).await?;
        Ok(PinState {
            is_set: row.is_some(),
            locked_until: row
                .and_then(|r| r.locked_until)
                .filter(|until| *until > Utc::now()),
        })
    }

    /// Membuat PIN pertama, atau mengganti PIN dengan menyebutkan PIN lama.
    pub async fn set_pin(
        &self,
        account_id: Uuid,
        pin: &str,
        current_pin: Option<&str>,
    ) -> AppResult<()> {
        validate_new_pin(pin)?;
        let hash = hash_pin_argon2id(pin)?;
        if repo::insert_first_pin(&self.pool, account_id, &hash).await? {
            return Ok(());
        }
        let current_pin =
            current_pin.ok_or_else(|| AppError::Conflict("PIN sudah dibuat.".to_owned()))?;
        verify_account_pin(&self.pool, account_id, current_pin).await?;
        repo::upsert_account_pin(&self.pool, account_id, &hash).await
    }

    /// Lupa PIN: kode OTP ke nomor akun menggantikan PIN lama.
    pub async fn reset_pin(
        &self,
        account_id: Uuid,
        audience: &str,
        code: &str,
        pin: &str,
    ) -> AppResult<()> {
        validate_new_pin(pin)?;
        let account = self.require_account(account_id).await?;
        self.consume_otp(&account.phone_e164, audience, code)
            .await?;
        repo::upsert_account_pin(&self.pool, account_id, &hash_pin_argon2id(pin)?).await
    }

    /// Menandai HP ini pernah masuk dengan kode OTP; tokennya disimpan aplikasi.
    pub async fn trust_device(&self, account_id: Uuid) -> AppResult<String> {
        let token = generate_refresh_token();
        repo::insert_trusted_device(
            &self.pool,
            account_id,
            &hash_refresh_token(&token),
            Utc::now() + Duration::days(TRUSTED_DEVICE_TTL_DAYS),
        )
        .await?;
        Ok(token)
    }

    pub async fn can_login_with_pin(
        &self,
        raw_phone: &str,
        device_token: Option<&str>,
    ) -> AppResult<bool> {
        let account = self.find_trusted_account(raw_phone, device_token).await?;
        Ok(account.is_some())
    }

    /// Masuk tanpa OTP: hanya untuk akun yang punya PIN, di HP yang pernah masuk dengan OTP.
    pub async fn login_with_pin(
        &self,
        raw_phone: &str,
        pin: &str,
        audience: &str,
        device_token: Option<&str>,
    ) -> AppResult<AuthTokensDto> {
        let audience = validate_public_audience(audience)?;
        // Panel admin selalu lewat OTP. Pesannya sama untuk semua sebab, supaya nomor
        // terdaftar tidak bisa ditebak.
        let account = if audience == "admin" {
            None
        } else {
            self.find_trusted_account(raw_phone, device_token).await?
        }
        .ok_or_else(|| AppError::Validation("Masuk pakai kode WhatsApp dulu.".to_owned()))?;
        verify_account_pin(&self.pool, account.id, pin).await?;
        self.issue_session(account.id, &account.role, audience)
            .await
    }

    async fn find_trusted_account(
        &self,
        raw_phone: &str,
        device_token: Option<&str>,
    ) -> AppResult<Option<repo::AccountRow>> {
        let phone_e164 = normalize_indonesian_phone(raw_phone)?;
        let Some(token) = device_token else {
            return Ok(None);
        };
        let Some(account) = repo::find_active_account_by_phone(&self.pool, &phone_e164).await?
        else {
            return Ok(None);
        };
        let allowed = repo::has_pin(&self.pool, account.id).await?
            && repo::is_trusted_device(&self.pool, account.id, &hash_refresh_token(token)).await?;
        Ok(allowed.then_some(account))
    }

    async fn require_account(&self, account_id: Uuid) -> AppResult<repo::AccountRow> {
        let account = repo::find_account_by_id(&self.pool, account_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Akun tidak ditemukan.".to_owned()))?;
        ensure_account_active(&account)?;
        Ok(account)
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
/// dan mengunci PIN 15 menit setelah 5× salah berturut-turut.
pub async fn verify_account_pin(pool: &PgPool, account_id: Uuid, pin: &str) -> AppResult<()> {
    let row = repo::find_account_pin(pool, account_id)
        .await?
        .ok_or_else(|| {
            pin_error(
                "PIN_SETUP_REQUIRED",
                "Buat PIN keamanan dulu untuk melanjutkan.",
            )
        })?;
    if let Some(until) = row.locked_until
        && until > Utc::now()
    {
        return Err(pin_locked(until));
    }
    if pin.is_empty() {
        return Err(pin_error("PIN_REQUIRED", "Masukkan PIN untuk melanjutkan."));
    }
    validate_pin_format(pin)?;

    let lock_until = || Utc::now() + Duration::minutes(PIN_LOCK_MINUTES);
    let Some(attempts) = repo::claim_pin_attempt(pool, account_id, PIN_MAX_ATTEMPTS).await? else {
        return Err(pin_locked(
            repo::lock_pin(pool, account_id, lock_until()).await?,
        ));
    };

    if verify_pin_argon2id(pin, &row.argon2_hash)? {
        return repo::reset_pin_failures(pool, account_id).await;
    }

    let left = PIN_MAX_ATTEMPTS - attempts;
    if left <= 0 {
        return Err(pin_locked(
            repo::lock_pin(pool, account_id, lock_until()).await?,
        ));
    }
    Err(pin_error(
        "PIN_WRONG",
        &format!("PIN salah. Sisa {left} kali percobaan."),
    ))
}

/// Kode yang dibaca aplikasi untuk membuka layar PIN yang tepat.
fn pin_error(code: &'static str, message: &str) -> AppError {
    AppError::Coded {
        status: StatusCode::FORBIDDEN,
        code,
        message: message.to_owned(),
    }
}

fn pin_locked(until: DateTime<Utc>) -> AppError {
    let minutes = (until - Utc::now()).num_minutes().max(0) + 1;
    AppError::Coded {
        status: StatusCode::LOCKED,
        code: "PIN_LOCKED",
        message: format!(
            "PIN dikunci sekitar {minutes} menit karena salah {PIN_MAX_ATTEMPTS} kali. Pakai \"Lupa PIN\" untuk membuat PIN baru."
        ),
    }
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
