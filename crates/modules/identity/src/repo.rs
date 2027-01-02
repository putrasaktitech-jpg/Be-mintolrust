use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgExecutor, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct AccountRow {
    pub id: Uuid,
    pub phone_e164: String,
    pub name: String,
    pub role: String,
    pub banned_at: Option<DateTime<Utc>>,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OtpChallengeRow {
    pub id: Uuid,
    pub code_hash: String,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RefreshTokenRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub audience: String,
    pub family_id: Uuid,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AccountPinRow {
    pub account_id: Uuid,
    pub argon2_hash: String,
    pub failed_attempts: i32,
    pub locked_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct UserConsentRow {
    pub id: Uuid,
    pub kind: String,
    pub version: String,
    pub accepted_at: DateTime<Utc>,
    pub withdrawn_at: Option<DateTime<Utc>>,
}

pub async fn insert_otp_challenge(
    pool: &PgPool,
    phone_e164: &str,
    audience: &str,
    code_hash: &str,
    expires_at: DateTime<Utc>,
) -> AppResult<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO identity.otp_challenges (phone_e164, audience, code_hash, expires_at)
         VALUES ($1, $2, $3, $4)
         RETURNING id",
    )
    .bind(phone_e164)
    .bind(audience)
    .bind(code_hash)
    .bind(expires_at)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// Kode terbaru, terpakai atau belum: meminta kode baru membatalkan kode lama untuk selamanya.
pub async fn find_latest_otp_challenge(
    pool: &PgPool,
    phone_e164: &str,
    audience: &str,
) -> AppResult<Option<OtpChallengeRow>> {
    let row = sqlx::query_as::<_, OtpChallengeRow>(
        "SELECT id, code_hash, expires_at, consumed_at
         FROM identity.otp_challenges
         WHERE phone_e164 = $1 AND audience = $2
         ORDER BY created_at DESC
         LIMIT 1",
    )
    .bind(phone_e164)
    .bind(audience)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Memakai satu jatah tebakan sebelum kode dibandingkan, supaya tebakan yang dikirim
/// bersamaan tidak bisa melewati batas. `None` = jatah habis atau kode sudah terpakai.
pub async fn claim_otp_attempt(
    pool: &PgPool,
    challenge_id: Uuid,
    max_attempts: i32,
) -> AppResult<Option<i32>> {
    let attempts = sqlx::query_scalar(
        "UPDATE identity.otp_challenges
         SET attempts = attempts + 1
         WHERE id = $1 AND consumed_at IS NULL AND attempts < $2
         RETURNING attempts",
    )
    .bind(challenge_id)
    .bind(max_attempts)
    .fetch_optional(pool)
    .await?;
    Ok(attempts)
}

/// `true` hanya untuk satu pemanggil: satu kode tidak bisa membuka dua sesi.
pub async fn consume_otp(pool: &PgPool, challenge_id: Uuid) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE identity.otp_challenges SET consumed_at = NOW()
         WHERE id = $1 AND consumed_at IS NULL",
    )
    .bind(challenge_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn delete_otp_challenge(pool: &PgPool, challenge_id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM identity.otp_challenges WHERE id = $1")
        .bind(challenge_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn upsert_account_by_phone(
    pool: &PgPool,
    phone_e164: &str,
    default_role: &str,
) -> AppResult<AccountRow> {
    let row = sqlx::query_as::<_, AccountRow>(
        "INSERT INTO identity.accounts (phone_e164, role)
         VALUES ($1, $2)
         ON CONFLICT (phone_e164) DO UPDATE
         SET updated_at = NOW()
         RETURNING id, phone_e164, name, role, banned_at, deleted_at",
    )
    .bind(phone_e164)
    .bind(default_role)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn find_account_by_id(pool: &PgPool, account_id: Uuid) -> AppResult<Option<AccountRow>> {
    let row = sqlx::query_as::<_, AccountRow>(
        "SELECT id, phone_e164, name, role, banned_at, deleted_at
         FROM identity.accounts
         WHERE id = $1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn find_active_account_by_phone(
    pool: &PgPool,
    phone_e164: &str,
) -> AppResult<Option<AccountRow>> {
    let row = sqlx::query_as::<_, AccountRow>(
        "SELECT id, phone_e164, name, role, banned_at, deleted_at
         FROM identity.accounts
         WHERE phone_e164 = $1 AND deleted_at IS NULL AND banned_at IS NULL",
    )
    .bind(phone_e164)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn update_account_name(
    pool: &PgPool,
    account_id: Uuid,
    name: &str,
) -> AppResult<AccountRow> {
    let row = sqlx::query_as::<_, AccountRow>(
        "UPDATE identity.accounts
         SET name = $2, updated_at = NOW()
         WHERE id = $1 AND deleted_at IS NULL
         RETURNING id, phone_e164, name, role, banned_at, deleted_at",
    )
    .bind(account_id)
    .bind(name)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Akun tidak ditemukan.".to_owned()))?;
    Ok(row)
}

/// Menganonimkan akun (UU PDP) serta menghapus sesi, perangkat, PIN, alamat, dan OTP dalam 1 transaksi.
pub async fn anonymize_account_and_revoke_sessions(
    pool: &PgPool,
    account_id: Uuid,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let anonymized_phone = format!("deleted:{account_id}");

    sqlx::query(
        "DELETE FROM identity.otp_challenges
         WHERE phone_e164 = (SELECT phone_e164 FROM identity.accounts WHERE id = $1)",
    )
    .bind(account_id)
    .execute(&mut *tx)
    .await?;

    let res = sqlx::query(
        "UPDATE identity.accounts
         SET phone_e164 = $2,
             name = 'Pengguna Dihapus',
             deleted_at = NOW(),
             updated_at = NOW()
         WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(account_id)
    .bind(anonymized_phone)
    .execute(&mut *tx)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Akun tidak ditemukan.".to_owned()));
    }

    sqlx::query(
        "UPDATE identity.refresh_tokens
         SET revoked_at = NOW()
         WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(account_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM identity.devices WHERE account_id = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("DELETE FROM identity.account_pins WHERE account_id = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("DELETE FROM identity.trusted_devices WHERE account_id = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("DELETE FROM identity.customer_addresses WHERE account_id = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(())
}

pub async fn insert_refresh_token(
    pool: &PgPool,
    account_id: Uuid,
    audience: &str,
    family_id: Uuid,
    token_hash: &str,
    expires_at: DateTime<Utc>,
) -> AppResult<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO identity.refresh_tokens (account_id, audience, family_id, token_hash, expires_at)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING id",
    )
    .bind(account_id)
    .bind(audience)
    .bind(family_id)
    .bind(token_hash)
    .bind(expires_at)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn find_refresh_token_by_hash(
    pool: &PgPool,
    token_hash: &str,
) -> AppResult<Option<RefreshTokenRow>> {
    let row = sqlx::query_as::<_, RefreshTokenRow>(
        "SELECT id, account_id, audience, family_id, expires_at, revoked_at
         FROM identity.refresh_tokens
         WHERE token_hash = $1",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn revoke_refresh_token_family(pool: &PgPool, family_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE identity.refresh_tokens
         SET revoked_at = NOW()
         WHERE family_id = $1 AND revoked_at IS NULL",
    )
    .bind(family_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Menukar refresh token dalam satu transaksi. `None` = token ditolak.
///
/// Token yang sudah ditukar dan dipakai lagi biasanya berarti dicuri: seluruh sesi itu dicabut.
/// Kecuali bila baru saja ditukar dan penggantinya belum pernah dipakai, artinya balasan sebelumnya
/// hilang karena sinyal: pengganti itu dibatalkan dan sesi berlanjut.
pub async fn rotate_refresh_token(
    pool: &PgPool,
    old_token_hash: &str,
    new_token_hash: &str,
    new_expires_at: DateTime<Utc>,
    retry_window: Duration,
) -> AppResult<Option<RefreshTokenRow>> {
    let now = Utc::now();
    let mut tx = pool.begin().await?;

    let Some(old) = sqlx::query_as::<_, RefreshTokenRow>(
        "SELECT id, account_id, audience, family_id, expires_at, revoked_at
         FROM identity.refresh_tokens
         WHERE token_hash = $1
         FOR UPDATE",
    )
    .bind(old_token_hash)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };

    let alive = old.expires_at > now;
    let accepted = match old.revoked_at {
        None => {
            if alive {
                sqlx::query("UPDATE identity.refresh_tokens SET revoked_at = $2 WHERE id = $1")
                    .bind(old.id)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
            }
            alive
        }
        Some(revoked_at) if alive && now - revoked_at <= retry_window => {
            // `expires_at = now` menandai token ini batal, jadi pemakaiannya nanti tetap
            // terbaca sebagai pencurian, bukan sinyal putus.
            sqlx::query(
                "UPDATE identity.refresh_tokens
                 SET revoked_at = $2, expires_at = $2
                 WHERE family_id = $1 AND revoked_at IS NULL",
            )
            .bind(old.family_id)
            .bind(now)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                > 0
        }
        Some(_) => false,
    };

    if accepted {
        sqlx::query(
            "INSERT INTO identity.refresh_tokens (account_id, audience, family_id, token_hash, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(old.account_id)
        .bind(&old.audience)
        .bind(old.family_id)
        .bind(new_token_hash)
        .bind(new_expires_at)
        .execute(&mut *tx)
        .await?;
    } else if old.revoked_at.is_some() {
        tracing::warn!(
            account_id = %old.account_id,
            family_id = %old.family_id,
            "refresh token lama dipakai ulang, seluruh sesi dicabut"
        );
        sqlx::query(
            "UPDATE identity.refresh_tokens
             SET revoked_at = $2
             WHERE family_id = $1 AND revoked_at IS NULL",
        )
        .bind(old.family_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(accepted.then_some(old))
}

pub async fn has_pin(pool: &PgPool, account_id: Uuid) -> AppResult<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM identity.account_pins WHERE account_id = $1)",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    Ok(exists)
}

pub async fn upsert_account_pin(
    pool: &PgPool,
    account_id: Uuid,
    argon2_hash: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO identity.account_pins (account_id, argon2_hash, failed_attempts, locked_until)
         VALUES ($1, $2, 0, NULL)
         ON CONFLICT (account_id) DO UPDATE
         SET argon2_hash = EXCLUDED.argon2_hash,
             failed_attempts = 0,
             locked_until = NULL,
             updated_at = NOW()",
    )
    .bind(account_id)
    .bind(argon2_hash)
    .execute(pool)
    .await?;
    Ok(())
}

/// `false` bila akun ini sudah punya PIN: PIN lama tidak pernah ditimpa lewat jalur ini.
pub async fn insert_first_pin(
    pool: &PgPool,
    account_id: Uuid,
    argon2_hash: &str,
) -> AppResult<bool> {
    let res = sqlx::query(
        "INSERT INTO identity.account_pins (account_id, argon2_hash) VALUES ($1, $2)
         ON CONFLICT (account_id) DO NOTHING",
    )
    .bind(account_id)
    .bind(argon2_hash)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn find_account_pin(pool: &PgPool, account_id: Uuid) -> AppResult<Option<AccountPinRow>> {
    let row = sqlx::query_as::<_, AccountPinRow>(
        "SELECT account_id, argon2_hash, failed_attempts, locked_until
         FROM identity.account_pins
         WHERE account_id = $1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Memakai satu jatah tebakan PIN sebelum PIN dibandingkan (lihat `claim_otp_attempt`).
/// Jatah kembali penuh setelah masa kunci lewat. `None` = terkunci atau jatah habis.
pub async fn claim_pin_attempt(
    pool: &PgPool,
    account_id: Uuid,
    max_attempts: i32,
) -> AppResult<Option<i32>> {
    let attempts = sqlx::query_scalar(
        "UPDATE identity.account_pins
         SET failed_attempts = CASE WHEN locked_until IS NULL THEN failed_attempts + 1 ELSE 1 END,
             locked_until = NULL,
             updated_at = NOW()
         WHERE account_id = $1
           AND ((locked_until IS NULL AND failed_attempts < $2) OR locked_until <= NOW())
         RETURNING failed_attempts",
    )
    .bind(account_id)
    .bind(max_attempts)
    .fetch_optional(pool)
    .await?;
    Ok(attempts)
}

/// Mengunci PIN yang jatahnya habis; mengembalikan akhir masa kunci.
pub async fn lock_pin(
    pool: &PgPool,
    account_id: Uuid,
    until: DateTime<Utc>,
) -> AppResult<DateTime<Utc>> {
    let locked_until = sqlx::query_scalar(
        "UPDATE identity.account_pins
         SET locked_until = COALESCE(locked_until, $2), updated_at = NOW()
         WHERE account_id = $1
         RETURNING locked_until",
    )
    .bind(account_id)
    .bind(until)
    .fetch_one(pool)
    .await?;
    Ok(locked_until)
}

pub async fn reset_pin_failures(pool: &PgPool, account_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE identity.account_pins
         SET failed_attempts = 0,
             locked_until = NULL,
             updated_at = NOW()
         WHERE account_id = $1",
    )
    .bind(account_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn insert_trusted_device(
    pool: &PgPool,
    account_id: Uuid,
    token_hash: &str,
    expires_at: DateTime<Utc>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO identity.trusted_devices (token_hash, account_id, expires_at)
         VALUES ($1, $2, $3)",
    )
    .bind(token_hash)
    .bind(account_id)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn is_trusted_device(
    pool: &PgPool,
    account_id: Uuid,
    token_hash: &str,
) -> AppResult<bool> {
    let known = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM identity.trusted_devices
             WHERE token_hash = $1 AND account_id = $2 AND expires_at > NOW()
         )",
    )
    .bind(token_hash)
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    Ok(known)
}

pub async fn list_user_consents(pool: &PgPool, account_id: Uuid) -> AppResult<Vec<UserConsentRow>> {
    let rows = sqlx::query_as::<_, UserConsentRow>(
        "SELECT id, kind, version, accepted_at, withdrawn_at
         FROM identity.user_consents
         WHERE account_id = $1
         ORDER BY accepted_at DESC",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn upsert_user_consent(
    pool: &PgPool,
    account_id: Uuid,
    kind: &str,
    version: &str,
) -> AppResult<UserConsentRow> {
    let row = sqlx::query_as::<_, UserConsentRow>(
        "INSERT INTO identity.user_consents (account_id, kind, version, accepted_at, withdrawn_at)
         VALUES ($1, $2, $3, NOW(), NULL)
         ON CONFLICT (account_id, kind, version) DO UPDATE
         SET accepted_at = NOW(), withdrawn_at = NULL
         RETURNING id, kind, version, accepted_at, withdrawn_at",
    )
    .bind(account_id)
    .bind(kind)
    .bind(version)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn withdraw_user_consent(pool: &PgPool, account_id: Uuid, kind: &str) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE identity.user_consents
         SET withdrawn_at = NOW()
         WHERE account_id = $1 AND kind = $2 AND withdrawn_at IS NULL",
    )
    .bind(account_id)
    .bind(kind)
    .execute(pool)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(
            "Persetujuan aktif untuk kategori ini tidak ditemukan.".to_owned(),
        ));
    }
    Ok(())
}

pub async fn upsert_device(
    pool: &PgPool,
    push_token: &str,
    account_id: Uuid,
    audience: &str,
    platform: &str,
    device_id: &str,
    integrity_verified: bool,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO identity.devices (push_token, account_id, audience, platform, device_id, integrity_verified_at)
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $6 THEN NOW() ELSE NULL END)
         ON CONFLICT (push_token) DO UPDATE
         SET account_id = EXCLUDED.account_id,
             audience = EXCLUDED.audience,
             platform = EXCLUDED.platform,
             device_id = EXCLUDED.device_id,
             integrity_verified_at = COALESCE(EXCLUDED.integrity_verified_at, identity.devices.integrity_verified_at),
             updated_at = NOW()",
    )
    .bind(push_token)
    .bind(account_id)
    .bind(audience)
    .bind(platform)
    .bind(device_id)
    .bind(integrity_verified)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_device(pool: &PgPool, account_id: Uuid, push_token: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM identity.devices WHERE push_token = $1 AND account_id = $2")
        .bind(push_token)
        .bind(account_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list_push_tokens_for_account(
    pool: &PgPool,
    account_id: Uuid,
    audience: &str,
) -> AppResult<Vec<String>> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT push_token FROM identity.devices
         WHERE account_id = $1 AND audience = $2 ORDER BY updated_at DESC",
    )
    .bind(account_id)
    .bind(audience)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Cron retensi UU PDP (`E2-4`): membersihkan tantangan OTP kedaluwarsa dan refresh token yang sudah dicabut/kedaluwarsa.
pub async fn purge_expired_otps_and_sessions(pool: &PgPool) -> AppResult<u64> {
    let r1 = sqlx::query(
        "DELETE FROM identity.otp_challenges WHERE expires_at < NOW() - INTERVAL '7 days'",
    )
    .execute(pool)
    .await?;

    let r2 = sqlx::query(
        "DELETE FROM identity.refresh_tokens
         WHERE (revoked_at IS NOT NULL AND revoked_at < NOW() - INTERVAL '30 days')
            OR expires_at < NOW() - INTERVAL '30 days'",
    )
    .execute(pool)
    .await?;

    let r3 = sqlx::query("DELETE FROM identity.trusted_devices WHERE expires_at < NOW()")
        .execute(pool)
        .await?;

    Ok(r1.rows_affected() + r2.rows_affected() + r3.rows_affected())
}

/// Fungsi publik DOMA: sidik nomor HP akun aktif, dipakai membatasi promo per nomor.
/// Tetap sama walau akun dihapus lalu didaftarkan ulang dengan nomor yang sama.
pub async fn get_account_phone_hash(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
) -> AppResult<Option<String>> {
    let phone: Option<String> = sqlx::query_scalar(
        "SELECT phone_e164 FROM identity.accounts WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    Ok(phone.as_deref().map(hash_phone))
}

/// Sidik nomor E.164, untuk mencocokkan nomor tanpa menyimpannya.
#[must_use]
pub fn hash_phone(phone_e164: &str) -> String {
    hex::encode(Sha256::digest(format!("mintol-promo:{phone_e164}")))
}

pub async fn find_account_names(pool: &PgPool, ids: &[Uuid]) -> AppResult<HashMap<Uuid, String>> {
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, name FROM identity.accounts WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().collect())
}

pub async fn find_staff_account_by_phone(
    pool: &PgPool,
    phone_e164: &str,
) -> AppResult<Option<AccountRow>> {
    let row = sqlx::query_as::<_, AccountRow>(
        "SELECT id, phone_e164, name, role, banned_at, deleted_at
         FROM identity.accounts
         WHERE phone_e164 = $1 AND role IN ('SUPERADMIN', 'FINANCE', 'OPS_MITRA', 'CS')",
    )
    .bind(phone_e164)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Menjamin nomor milik pemilik platform (`SUPERADMIN_PHONE`) berperan SUPERADMIN.
pub async fn ensure_superadmin(pool: &PgPool, raw_phone: &str) -> AppResult<()> {
    let phone_e164 = crate::phone::normalize_indonesian_phone(raw_phone)?;
    sqlx::query(
        "INSERT INTO identity.accounts (phone_e164, role) VALUES ($1, 'SUPERADMIN')
         ON CONFLICT (phone_e164) DO UPDATE SET role = 'SUPERADMIN', updated_at = NOW()",
    )
    .bind(phone_e164)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn find_account_phones(pool: &PgPool, ids: &[Uuid]) -> AppResult<HashMap<Uuid, String>> {
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, phone_e164 FROM identity.accounts WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().collect())
}
