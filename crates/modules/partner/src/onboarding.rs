//! Pendaftaran mitra dari aplikasi: berkas identitas, SKCK, rekening, lalu diperiksa admin.

use adapters::EkycVerifyInput;
use chrono::{DateTime, Duration, Utc};
use identity::{find_account_by_id, legal::require_consent};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use trust_ops::{
    AccountNotice, insert_account_notice_tx, insert_admin_audit_log_tx, repo::MediaObjectRow,
};
use uuid::Uuid;

use crate::{
    kyc_crypto::{age_from_nik, encrypt_nik_aes256_gcm, hash_nik, validate_nik_format},
    repo::{self, MitraRow},
    service::PartnerService,
    shift::MITRA_TERMS_VERSION,
    skills::requires_original_skck,
    work::supported_bank,
};

/// KUHPerdata Pasal 330 memakai 21 tahun; batas ini aman di semua pandangan hukum.
pub const PARTNER_MIN_AGE: i32 = 21;
/// Resi SKCK berlaku sementara sekian hari sampai SKCK aslinya diunggah.
pub const SKCK_GRACE_DAYS: i64 = 14;
const AC_CATEGORY: &str = "ac";

/// Berkas pendaftaran yang terakhir dikirim.
#[derive(Debug, Clone, FromRow)]
pub struct Registration {
    pub submitted_at: Option<DateTime<Utc>>,
    pub rejection_reason: Option<String>,
    pub ac_types: Vec<String>,
    pub is_nik_saved: bool,
    pub ktp_media_id: Option<Uuid>,
    pub selfie_media_id: Option<Uuid>,
    pub skck_media_id: Option<Uuid>,
    pub is_skck_saved: bool,
    pub skck_is_receipt: bool,
    pub skck_due_at: Option<DateTime<Utc>>,
    pub skck_verified_at: Option<DateTime<Utc>>,
    pub video_consent_media_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct NewRegistration<'a> {
    pub name: &'a str,
    /// `L` atau `P`.
    pub gender: Option<&'a str>,
    /// Boleh kosong bila NIK sudah tersimpan dari kiriman sebelumnya.
    pub nik: Option<&'a str>,
    pub district_code: &'a str,
    pub ac_types: &'a [String],
    pub bank_code: &'a str,
    pub account_number: &'a str,
    pub holder_name: &'a str,
    pub ktp: Option<&'a MediaObjectRow>,
    pub selfie: Option<&'a MediaObjectRow>,
    pub skck: Option<&'a MediaObjectRow>,
    pub skck_is_receipt: Option<bool>,
    pub video_consent: Option<&'a MediaObjectRow>,
}

/// Berkas lama yang tetap dipakai bila tidak dikirim ulang.
#[derive(Debug, Clone, FromRow)]
struct SavedCheck {
    nik_hash: String,
    nik_encrypted: String,
    ktp_r2_key: String,
    ktp_media_id: Option<Uuid>,
    selfie_r2_key: String,
    selfie_media_id: Option<Uuid>,
    skck_r2_key: Option<String>,
    skck_media_id: Option<Uuid>,
    skck_is_receipt: bool,
    skck_due_at: Option<DateTime<Utc>>,
    skck_verified_at: Option<DateTime<Utc>>,
    video_consent_media_id: Option<Uuid>,
}

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.to_owned())
}

/// Data mitra milik akun ini. Login pertama menautkan mitra undangan lewat nomor HP yang sudah
/// terbukti dengan OTP; yang belum dikenal mulai mendaftar.
pub async fn ensure_mitra(pool: &PgPool, account_id: Uuid) -> AppResult<MitraRow> {
    if let Some(mitra) = repo::find_mitra_by_account_id(pool, account_id).await? {
        return Ok(mitra);
    }
    let account = find_account_by_id(pool, account_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Akun tidak ditemukan.".to_owned()))?;
    sqlx::query(
        "INSERT INTO partner.mitras (phone_e164, account_id, name, status)
         VALUES ($1, $2, $3, 'REGISTERING')
         ON CONFLICT (phone_e164) DO UPDATE
         SET account_id = EXCLUDED.account_id, updated_at = NOW()
         WHERE partner.mitras.account_id IS NULL",
    )
    .bind(&account.phone_e164)
    .bind(account_id)
    .bind(&account.name)
    .execute(pool)
    .await?;
    repo::find_mitra_by_account_id(pool, account_id)
        .await?
        .ok_or_else(|| {
            AppError::Conflict("Data partner ini sudah tertaut ke akun lain.".to_owned())
        })
}

pub async fn find_registration(pool: &PgPool, mitra_id: Uuid) -> AppResult<Registration> {
    let row = sqlx::query_as(
        "SELECT m.submitted_at, m.rejection_reason, m.ac_types,
                k.nik_hash IS NOT NULL AS is_nik_saved, k.ktp_media_id, k.selfie_media_id,
                k.skck_media_id, k.skck_r2_key IS NOT NULL AS is_skck_saved,
                COALESCE(k.skck_is_receipt, FALSE) AS skck_is_receipt,
                k.skck_due_at, k.skck_verified_at, k.video_consent_media_id
         FROM partner.mitras m
         LEFT JOIN LATERAL (
             SELECT * FROM partner.mitra_kyc_checks
             WHERE mitra_id = m.id ORDER BY created_at DESC LIMIT 1
         ) k ON TRUE
         WHERE m.id = $1",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

async fn last_check(pool: &PgPool, mitra_id: Uuid) -> AppResult<Option<SavedCheck>> {
    let row = sqlx::query_as(
        "SELECT nik_hash, nik_encrypted, ktp_r2_key, ktp_media_id, selfie_r2_key, selfie_media_id,
                skck_r2_key, skck_media_id, skck_is_receipt, skck_due_at, skck_verified_at,
                video_consent_media_id
         FROM partner.mitra_kyc_checks WHERE mitra_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn accept_terms(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE partner.mitras
         SET terms_version = $2, terms_accepted_at = NOW(), updated_at = NOW() WHERE id = $1",
    )
    .bind(mitra_id)
    .bind(MITRA_TERMS_VERSION)
    .execute(pool)
    .await?;
    Ok(())
}

impl PartnerService {
    /// Selalu berakhir di pemeriksaan admin; e-KYC hanya menyaring yang jelas tidak cocok.
    pub async fn register_from_app(
        &self,
        account_id: Uuid,
        input: &NewRegistration<'_>,
    ) -> AppResult<()> {
        let now = Utc::now();
        require_consent(&self.pool, account_id, "IDENTITY").await?;
        let mitra = ensure_mitra(&self.pool, account_id).await?;
        if matches!(mitra.status.as_str(), "ACTIVE" | "SUSPENDED" | "BANNED") {
            return Err(AppError::Conflict(
                "Data partner aktif tidak bisa diubah lewat formulir pendaftaran.".to_owned(),
            ));
        }
        let is_ac = mitra.categories.iter().any(|c| c == AC_CATEGORY);
        if is_ac && input.ac_types.is_empty() {
            return Err(invalid("Pilih minimal satu tipe AC."));
        }
        let bank_code = supported_bank(input.bank_code)?;

        let old = last_check(&self.pool, mitra.id).await?;
        let (nik, nik_hash, nik_encrypted) = self.checked_nik(input.nik, old.as_ref(), now)?;
        let (is_blocked, is_taken) =
            repo::is_nik_blacklisted_or_registered(&self.pool, &nik_hash, mitra.id).await?;
        if is_blocked {
            return Err(AppError::blocked(
                "Pendaftaran tidak dapat diproses. Hubungi Bantuan Mintol untuk informasi banding.",
            ));
        }
        if is_taken {
            return Err(AppError::Conflict(
                "KTP ini sudah terdaftar di akun partner lain. Masuk dengan nomor lamamu, atau hubungi Bantuan."
                    .to_owned(),
            ));
        }

        let (ktp_id, ktp_key) = match (input.ktp, &old) {
            (Some(photo), _) => (Some(photo.id), photo.r2_key.clone()),
            (None, Some(old)) => (old.ktp_media_id, old.ktp_r2_key.clone()),
            (None, None) => return Err(invalid("Unggah foto e-KTP dulu.")),
        };
        let (selfie_id, selfie_key) = match (input.selfie, &old) {
            (Some(photo), _) => (Some(photo.id), photo.r2_key.clone()),
            (None, Some(old)) => (old.selfie_media_id, old.selfie_r2_key.clone()),
            (None, None) => return Err(invalid("Ambil swafoto dulu.")),
        };
        let skck = next_skck(input, old.as_ref(), now);
        if skck.is_receipt {
            self.ensure_receipt_allowed(mitra.id).await?;
        }

        let rejection = match nik {
            Some(nik) => {
                self.ekyc_rejection(nik, input.name, &ktp_key, &selfie_key)
                    .await?
            }
            None => None,
        };
        let status = if mitra.categories.is_empty() || rejection.is_some() {
            "REGISTERING"
        } else if skck.is_original() {
            "PENDING_REVIEW"
        } else {
            "PENDING_SKCK"
        };

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO partner.mitra_kyc_checks (
                 mitra_id, provider_name, nik_hash, nik_encrypted, ktp_r2_key, ktp_media_id,
                 selfie_r2_key, selfie_media_id, skck_r2_key, skck_media_id, skck_is_receipt,
                 skck_due_at, skck_verified_at, video_consent_media_id, status, reject_reason)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(mitra.id)
        .bind(self.ekyc.provider_name())
        .bind(&nik_hash)
        .bind(&nik_encrypted)
        .bind(&ktp_key)
        .bind(ktp_id)
        .bind(&selfie_key)
        .bind(selfie_id)
        .bind(&skck.r2_key)
        .bind(skck.media_id)
        .bind(skck.is_receipt)
        .bind(skck.due_at)
        .bind(skck.verified_at)
        .bind(
            input
                .video_consent
                .map(|v| v.id)
                .or_else(|| old.as_ref().and_then(|o| o.video_consent_media_id)),
        )
        .bind(if rejection.is_some() {
            "REJECTED"
        } else {
            "PENDING"
        })
        .bind(&rejection)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE partner.mitras
             SET name = $2, gender = COALESCE($3, gender), district_code = $4, ac_types = $5,
                 status = $6, rejection_reason = $7, submitted_at = NOW(), terms_version = $8,
                 terms_accepted_at = NOW(), updated_at = NOW()
             WHERE id = $1",
        )
        .bind(mitra.id)
        .bind(input.name)
        .bind(input.gender)
        .bind(input.district_code)
        .bind(if is_ac { input.ac_types } else { &[] })
        .bind(status)
        .bind(&rejection)
        .bind(MITRA_TERMS_VERSION)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let current = repo::find_active_bank_account(&self.pool, mitra.id).await?;
        let is_same_bank = current.is_some_and(|b| {
            b.bank_code == bank_code
                && b.account_number == input.account_number
                && b.holder_name == input.holder_name
        });
        if !is_same_bank {
            repo::replace_bank_account_with_cooldown(
                &self.pool,
                mitra.id,
                bank_code,
                input.account_number,
                input.holder_name,
            )
            .await?;
        }
        Ok(())
    }

    /// NIK yang baru diketik (bila ada) beserta sandi yang disimpan.
    fn checked_nik(
        &self,
        typed: Option<&str>,
        old: Option<&SavedCheck>,
        now: DateTime<Utc>,
    ) -> AppResult<(Option<String>, String, String)> {
        let Some(typed) = typed else {
            return old
                .map(|o| (None, o.nik_hash.clone(), o.nik_encrypted.clone()))
                .ok_or_else(|| invalid("Isi 16 angka NIK sesuai e-KTP."));
        };
        let nik = validate_nik_format(typed)?;
        let today = (now + Duration::hours(7)).date_naive();
        match age_from_nik(&nik, today) {
            None => return Err(invalid("NIK tidak sesuai. Periksa 16 angkanya.")),
            Some(age) if age < PARTNER_MIN_AGE => {
                return Err(AppError::blocked(format!(
                    "Partner Mintol harus berusia {PARTNER_MIN_AGE} tahun ke atas."
                )));
            }
            Some(_) => {}
        }
        let hash = hash_nik(&self.nik_encryption_secret, &nik);
        let encrypted = encrypt_nik_aes256_gcm(&self.nik_encryption_secret, &nik)?;
        Ok((Some(nik), hash, encrypted))
    }

    /// Alasan penolakan, atau `None` bila lolos maupun penyedianya sedang terganggu; yang
    /// terakhir tetap diperiksa admin.
    async fn ekyc_rejection(
        &self,
        nik: String,
        name: &str,
        ktp_key: &str,
        selfie_key: &str,
    ) -> AppResult<Option<String>> {
        let result = self
            .ekyc
            .verify_identity(EkycVerifyInput {
                nik,
                full_name: name.to_owned(),
                ktp_image_url: self.storage.presign_get(&self.kyc_bucket, ktp_key, 300)?,
                selfie_image_url: self
                    .storage
                    .presign_get(&self.kyc_bucket, selfie_key, 300)?,
            })
            .await;
        match result {
            Ok(result) if result.verified => Ok(None),
            Ok(result) => Ok(Some(result.reject_reason.unwrap_or_else(|| {
                "Data e-KTP dan swafoto belum cocok. Periksa lalu kirim ulang.".to_owned()
            }))),
            Err(err) => {
                tracing::warn!(error = %err, "e-KYC terganggu, pendaftaran diperiksa manual");
                Ok(None)
            }
        }
    }

    /// Mengganti resi dengan SKCK asli, kapan saja termasuk sesudah aktif.
    async fn ensure_receipt_allowed(&self, mitra_id: Uuid) -> AppResult<()> {
        if requires_original_skck(&self.pool, mitra_id).await? {
            return Err(invalid(
                "Keahlian yang kamu pilih mewajibkan SKCK asli yang masih berlaku (bukan resi pendaftaran).",
            ));
        }
        Ok(())
    }

    pub async fn save_skck(
        &self,
        account_id: Uuid,
        photo: &MediaObjectRow,
        is_receipt: bool,
    ) -> AppResult<Registration> {
        require_consent(&self.pool, account_id, "SKCK").await?;
        let mitra = ensure_mitra(&self.pool, account_id).await?;
        if is_receipt {
            self.ensure_receipt_allowed(mitra.id).await?;
        }
        let due_at = is_receipt.then(|| Utc::now() + Duration::days(SKCK_GRACE_DAYS));
        repo::update_latest_kyc_skck(&self.pool, mitra.id, &photo.r2_key, is_receipt, due_at)
            .await?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE partner.mitra_kyc_checks SET skck_media_id = $2, skck_verified_at = NULL
             WHERE id = (SELECT id FROM partner.mitra_kyc_checks WHERE mitra_id = $1
                         ORDER BY created_at DESC LIMIT 1)",
        )
        .bind(mitra.id)
        .bind(photo.id)
        .execute(&mut *tx)
        .await?;
        if !is_receipt {
            sqlx::query(
                "UPDATE partner.mitras SET status = 'PENDING_REVIEW', updated_at = NOW()
                 WHERE id = $1 AND status = 'PENDING_SKCK'",
            )
            .bind(mitra.id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        find_registration(&self.pool, mitra.id).await
    }

    /// Admin sudah mencocokkan KTP, swafoto, dan SKCK.
    pub async fn approve(&self, admin_id: Uuid, mitra_id: Uuid) -> AppResult<MitraRow> {
        let mitra = self.reviewable(mitra_id).await?;
        let files = find_registration(&self.pool, mitra_id).await?;
        if mitra.categories.is_empty() {
            return Err(AppError::Conflict(
                "Mitra belum lulus satu pun keahlian.".to_owned(),
            ));
        }
        if !files.is_nik_saved || !files.is_skck_saved || files.skck_is_receipt {
            return Err(AppError::Conflict(
                "Foto KTP dan SKCK asli harus ada sebelum mitra diaktifkan.".to_owned(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE partner.mitra_kyc_checks SET status = 'VERIFIED', skck_verified_at = NOW()
             WHERE id = (SELECT id FROM partner.mitra_kyc_checks WHERE mitra_id = $1
                         ORDER BY created_at DESC LIMIT 1)",
        )
        .bind(mitra_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE partner.mitras SET status = 'ACTIVE', reviewed_at = NOW(),
                    rejection_reason = NULL, updated_at = NOW() WHERE id = $1",
        )
        .bind(mitra_id)
        .execute(&mut *tx)
        .await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/mitras/{id}/approve",
            mitra_id,
            &serde_json::json!({}),
        )
        .await?;
        notify(
            &mut tx,
            &mitra,
            "Pendaftaranmu disetujui",
            "Kamu sudah bisa menerima order. Ambil selfie lalu mulai online, ya.",
        )
        .await?;
        tx.commit().await?;
        self.require(mitra_id).await
    }

    pub async fn reject(
        &self,
        admin_id: Uuid,
        mitra_id: Uuid,
        reason: &str,
    ) -> AppResult<MitraRow> {
        let reason = reason.trim();
        if !(5..=300).contains(&reason.chars().count()) {
            return Err(invalid("Tulis alasan penolakan (5–300 karakter)."));
        }
        let mitra = self.reviewable(mitra_id).await?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE partner.mitras SET status = 'REGISTERING', reviewed_at = NOW(),
                    rejection_reason = $2, updated_at = NOW() WHERE id = $1",
        )
        .bind(mitra_id)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/mitras/{id}/reject",
            mitra_id,
            &serde_json::json!({ "reason": reason }),
        )
        .await?;
        notify(
            &mut tx,
            &mitra,
            "Pendaftaran perlu diperbaiki",
            &format!("{reason} Perbaiki lalu kirim ulang, ya."),
        )
        .await?;
        tx.commit().await?;
        self.require(mitra_id).await
    }

    async fn reviewable(&self, mitra_id: Uuid) -> AppResult<MitraRow> {
        let mitra = self.require(mitra_id).await?;
        if matches!(mitra.status.as_str(), "PENDING_REVIEW" | "PENDING_SKCK") {
            Ok(mitra)
        } else {
            Err(AppError::Conflict(
                "Pendaftaran ini sedang tidak menunggu pemeriksaan.".to_owned(),
            ))
        }
    }

    async fn require(&self, mitra_id: Uuid) -> AppResult<MitraRow> {
        repo::find_mitra_by_id(&self.pool, mitra_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Mitra tidak ditemukan.".to_owned()))
    }
}

struct NextSkck {
    r2_key: Option<String>,
    media_id: Option<Uuid>,
    is_receipt: bool,
    due_at: Option<DateTime<Utc>>,
    verified_at: Option<DateTime<Utc>>,
}

impl NextSkck {
    fn is_original(&self) -> bool {
        self.r2_key.is_some() && !self.is_receipt
    }
}

fn next_skck(
    input: &NewRegistration<'_>,
    old: Option<&SavedCheck>,
    now: DateTime<Utc>,
) -> NextSkck {
    let is_receipt = input
        .skck_is_receipt
        .unwrap_or_else(|| old.is_some_and(|o| o.skck_is_receipt));
    let (r2_key, media_id) = match (input.skck, old) {
        (Some(photo), _) => (Some(photo.r2_key.clone()), Some(photo.id)),
        (None, Some(old)) => (old.skck_r2_key.clone(), old.skck_media_id),
        (None, None) => (None, None),
    };
    let is_receipt = is_receipt && r2_key.is_some();
    let is_same = media_id == old.and_then(|o| o.skck_media_id);
    NextSkck {
        // Mengirim ulang formulir tidak memperpanjang masa resi.
        due_at: is_receipt.then(|| {
            old.and_then(|o| o.skck_due_at)
                .unwrap_or_else(|| now + Duration::days(SKCK_GRACE_DAYS))
        }),
        verified_at: old
            .and_then(|o| o.skck_verified_at)
            .filter(|_| is_same && !is_receipt),
        r2_key,
        media_id,
        is_receipt,
    }
}

/// Kabar ke aplikasi mitra; yang belum pernah masuk tidak punya akun untuk dikabari.
pub(crate) async fn notify(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    mitra: &MitraRow,
    title: &str,
    body: &str,
) -> AppResult<()> {
    let Some(account_id) = mitra.account_id else {
        return Ok(());
    };
    let notice = AccountNotice {
        account_id,
        audience: "mitra".to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        kind: "ACCOUNT".to_owned(),
        data: serde_json::json!({ "type": "account" }),
    };
    insert_account_notice_tx(tx, &notice).await
}
