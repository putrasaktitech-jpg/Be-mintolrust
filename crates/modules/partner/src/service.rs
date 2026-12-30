use std::sync::Arc;

use adapters::{EkycProvider, EkycVerifyInput, ObjectStorage, normalize_bank_code};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use identity::{phone::normalize_indonesian_phone, verify_account_pin};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    kyc_crypto::{encrypt_nik_aes256_gcm, hash_nik, validate_nik_format},
    repo::{self, KrayoImportRow, MitraRow, WorkScheduleUpdate},
};

pub const SELFIE_FRESH_HOURS: i64 = 12;
pub const SKCK_RECEIPT_DUE_DAYS: i64 = 30;

#[derive(Clone)]
pub struct PartnerService {
    pub pool: PgPool,
    pub ekyc: Arc<dyn EkycProvider>,
    pub storage: Arc<dyn ObjectStorage>,
    pub kyc_bucket: String,
    pub nik_encryption_secret: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct KrayoTechnicianImportItem {
    pub criova_technician_id: String,
    pub phone: String,
    pub name: String,
    pub gender: Option<String>,
    pub district_code: String,
    pub categories: Vec<String>,
    pub services: Vec<String>,
    pub criova_profile_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KrayoImportSummaryDto {
    pub inserted: usize,
    pub updated: usize,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MitraProfileDto {
    pub id: Uuid,
    pub phone_e164: String,
    pub account_id: Option<Uuid>,
    pub name: String,
    pub gender: String,
    pub status: String,
    pub quality_score: i32,
    pub categories: Vec<String>,
    pub services: Vec<String>,
    pub work_days: Vec<i32>,
    pub work_start: i32,
    pub work_end: i32,
    pub off_from: Option<NaiveDate>,
    pub off_until: Option<NaiveDate>,
    pub is_online: bool,
    pub district_code: String,
    pub last_selfie_at: Option<DateTime<Utc>>,
    pub terms_version: Option<String>,
    pub criova_technician_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct MitraRegistrationInput {
    pub phone: String,
    pub name: String,
    pub gender: String,
    pub district_code: String,
    pub categories: Vec<String>,
    pub nik: String,
    pub ktp_r2_key: String,
    pub selfie_r2_key: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BankAccountDto {
    pub id: Uuid,
    pub bank_code: String,
    pub account_number_masked: String,
    pub holder_name: String,
    pub status: String,
    pub payout_cooldown_until: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct QualificationDto {
    pub id: Uuid,
    pub category: String,
    pub level: i32,
    pub safety_passed: bool,
    pub certificate_no: Option<String>,
    pub certificate_expires_at: Option<DateTime<Utc>>,
    pub audit_orders_left: i32,
}

impl PartnerService {
    pub async fn import_krayo_technicians(
        &self,
        items: &[KrayoTechnicianImportItem],
    ) -> AppResult<KrayoImportSummaryDto> {
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let cid = item.criova_technician_id.trim();
            let name = item.name.trim();
            if cid.is_empty() || name.is_empty() {
                return Err(AppError::Validation(
                    "criova_technician_id dan nama teknisi wajib diisi.".to_owned(),
                ));
            }
            let phone_e164 = normalize_indonesian_phone(&item.phone)?;
            let gender = normalize_gender(item.gender.as_deref().unwrap_or("UNKNOWN"))?;

            rows.push(KrayoImportRow {
                criova_technician_id: cid.to_owned(),
                phone_e164,
                name: name.to_owned(),
                gender: gender.to_owned(),
                district_code: item.district_code.trim().to_owned(),
                categories: item.categories.clone(),
                services: item.services.clone(),
                criova_profile_status: item
                    .criova_profile_status
                    .clone()
                    .unwrap_or_else(|| "IMPORTED".to_owned()),
            });
        }

        let (inserted, updated) = repo::upsert_krayo_mitra_batch(&self.pool, &rows).await?;
        Ok(KrayoImportSummaryDto { inserted, updated })
    }

    pub async fn get_registration(&self, account_id: Uuid) -> AppResult<MitraProfileDto> {
        let mitra = repo::find_mitra_by_account_id(&self.pool, account_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Profil mitra belum terdaftar.".to_owned()))?;
        Ok(to_mitra_dto(mitra))
    }

    pub async fn submit_registration_with_ekyc(
        &self,
        account_id: Uuid,
        input: &MitraRegistrationInput,
    ) -> AppResult<MitraProfileDto> {
        let phone_e164 = normalize_indonesian_phone(&input.phone)?;
        let name = input.name.trim();
        if name.is_empty() || name.len() > 100 {
            return Err(AppError::Validation(
                "Nama lengkap mitra harus 1 sampai 100 karakter.".to_owned(),
            ));
        }
        let gender = normalize_gender(&input.gender)?;

        // 1. Pre-check format NIK lokal gratis sebelum hit API e-KYC berbayar!
        let nik = validate_nik_format(&input.nik)?;
        let nik_hash = hash_nik(&self.nik_encryption_secret, &nik);
        let nik_encrypted = encrypt_nik_aes256_gcm(&self.nik_encryption_secret, &nik)?;

        let ktp_key = input.ktp_r2_key.trim();
        let selfie_key = input.selfie_r2_key.trim();
        if ktp_key.is_empty() || selfie_key.is_empty() {
            return Err(AppError::Validation(
                "Foto KTP dan swafoto wajib diunggah terlebih dahulu.".to_owned(),
            ));
        }

        let mitra = repo::upsert_new_mitra(
            &self.pool,
            account_id,
            &phone_e164,
            name,
            gender,
            input.district_code.trim(),
            &input.categories,
        )
        .await?;

        // 2. Deduplikasi & cek blacklist nik_hash sebelum memanggil `api.co.id` (hemat Rp4.000/hit)
        let (blacklisted, duplicate) =
            repo::is_nik_blacklisted_or_registered(&self.pool, &nik_hash, mitra.id).await?;
        if blacklisted {
            return Err(AppError::Forbidden);
        }
        if duplicate {
            return Err(AppError::Conflict(
                "NIK ini sudah terdaftar pada akun mitra lain.".to_owned(),
            ));
        }

        // 3. Buat signed URL sementara agar provider e-KYC eksternal dapat membaca gambar dari R2 privat
        let ktp_url = self.storage.presign_get(&self.kyc_bucket, ktp_key, 300)?;
        let selfie_url = self
            .storage
            .presign_get(&self.kyc_bucket, selfie_key, 300)?;

        let result = self
            .ekyc
            .verify_identity(EkycVerifyInput {
                nik,
                full_name: name.to_owned(),
                ktp_image_url: ktp_url,
                selfie_image_url: selfie_url,
            })
            .await?;

        let status = if result.verified {
            "VERIFIED"
        } else {
            "REJECTED"
        };

        repo::insert_kyc_check(
            &self.pool,
            mitra.id,
            self.ekyc.provider_name(),
            &result.provider_ref,
            &nik_hash,
            &nik_encrypted,
            ktp_key,
            selfie_key,
            status,
            result.reject_reason.as_deref(),
        )
        .await?;

        if !result.verified {
            return Err(AppError::Validation(
                result
                    .reject_reason
                    .unwrap_or_else(|| "Verifikasi e-KYC belum berhasil.".to_owned()),
            ));
        }

        Ok(to_mitra_dto(mitra))
    }

    pub async fn submit_skck(
        &self,
        account_id: Uuid,
        skck_r2_key: &str,
        is_receipt: bool,
    ) -> AppResult<()> {
        let key = skck_r2_key.trim();
        if key.is_empty() {
            return Err(AppError::Validation(
                "Berkas SKCK atau resi pengurusan SKCK wajib diunggah.".to_owned(),
            ));
        }
        let mitra = require_mitra_by_account(&self.pool, account_id).await?;
        let due_at = if is_receipt {
            Some(Utc::now() + Duration::days(SKCK_RECEIPT_DUE_DAYS))
        } else {
            None
        };
        repo::update_latest_kyc_skck(&self.pool, mitra.id, key, is_receipt, due_at).await
    }

    pub async fn accept_terms_and_link_by_phone(
        &self,
        account_id: Uuid,
        raw_phone: &str,
        terms_version: &str,
    ) -> AppResult<MitraProfileDto> {
        let version = terms_version.trim();
        if version.is_empty() {
            return Err(AppError::Validation(
                "Versi syarat & ketentuan wajib diisi.".to_owned(),
            ));
        }

        let mitra = if let Some(m) = repo::find_mitra_by_account_id(&self.pool, account_id).await? {
            m
        } else {
            let phone_e164 = normalize_indonesian_phone(raw_phone)?;
            repo::find_mitra_by_phone(&self.pool, &phone_e164)
                .await?
                .ok_or_else(|| {
                    AppError::NotFound(
                        "Nomor HP belum terdaftar di basis mitra maupun pendaftaran baru."
                            .to_owned(),
                    )
                })?
        };

        if let Some(existing_acc) = mitra.account_id
            && existing_acc != account_id
        {
            return Err(AppError::Conflict(
                "Data mitra ini sudah tertaut ke akun lain.".to_owned(),
            ));
        }

        let updated =
            repo::link_invited_mitra_account(&self.pool, mitra.id, account_id, Some(version))
                .await?;
        Ok(to_mitra_dto(updated))
    }

    pub async fn get_work(&self, account_id: Uuid) -> AppResult<MitraProfileDto> {
        let mitra = require_mitra_by_account(&self.pool, account_id).await?;
        Ok(to_mitra_dto(mitra))
    }

    pub async fn update_work(
        &self,
        account_id: Uuid,
        input: &WorkScheduleUpdate<'_>,
    ) -> AppResult<MitraProfileDto> {
        if input.work_days.is_empty() || input.work_days.iter().any(|d| !(1..=7).contains(d)) {
            return Err(AppError::Validation(
                "Hari kerja harus berisi angka 1 (Senin) sampai 7 (Minggu).".to_owned(),
            ));
        }
        if !(0..=23).contains(&input.work_start)
            || !(1..=24).contains(&input.work_end)
            || input.work_start >= input.work_end
        {
            return Err(AppError::Validation(
                "Jam kerja mulai dan selesai tidak valid.".to_owned(),
            ));
        }
        if let (Some(f), Some(u)) = (input.off_from, input.off_until)
            && f > u
        {
            return Err(AppError::Validation(
                "Tanggal libur mulai tidak boleh melewati tanggal selesai.".to_owned(),
            ));
        }

        let mitra = require_mitra_by_account(&self.pool, account_id).await?;
        let trimmed_district = input.district_code.map(str::trim).filter(|s| !s.is_empty());
        let updated = repo::update_work_schedule(
            &self.pool,
            mitra.id,
            &WorkScheduleUpdate {
                work_days: input.work_days,
                work_start: input.work_start,
                work_end: input.work_end,
                off_from: input.off_from,
                off_until: input.off_until,
                district_code: trimmed_district,
            },
        )
        .await?;
        Ok(to_mitra_dto(updated))
    }

    pub async fn update_payout_account(
        &self,
        account_id: Uuid,
        pin: &str,
        bank_code: &str,
        account_number: &str,
        holder_name: &str,
    ) -> AppResult<BankAccountDto> {
        // 1. Wajib verifikasi PIN Argon2id lewat fungsi publik DOMA `identity`
        verify_account_pin(&self.pool, account_id, pin).await?;

        let mitra = require_mitra_by_account(&self.pool, account_id).await?;
        let bank = bank_code.trim().to_ascii_uppercase();
        let acc_num: String = account_number
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        let holder = holder_name.trim();

        if bank.is_empty() || acc_num.len() < 6 || holder.is_empty() {
            return Err(AppError::Validation(
                "Kode bank, nomor rekening (min. 6 digit), dan nama pemilik wajib valid."
                    .to_owned(),
            ));
        }

        // Disimpan sebagai kode BI 3 digit karena itulah yang diminta DOKU saat transfer.
        let bank = normalize_bank_code(&bank).ok_or_else(|| {
            AppError::Validation("Bank tersebut belum didukung untuk pencairan.".to_owned())
        })?;

        let saved =
            repo::replace_bank_account_with_cooldown(&self.pool, mitra.id, bank, &acc_num, holder)
                .await?;

        Ok(BankAccountDto {
            id: saved.id,
            bank_code: saved.bank_code,
            account_number_masked: mask_account_number(&saved.account_number),
            holder_name: saved.holder_name,
            status: saved.status,
            payout_cooldown_until: saved.payout_cooldown_until,
        })
    }

    pub async fn list_qualifications(&self, account_id: Uuid) -> AppResult<Vec<QualificationDto>> {
        let mitra = require_mitra_by_account(&self.pool, account_id).await?;
        let rows = repo::list_qualifications(&self.pool, mitra.id).await?;
        Ok(rows
            .into_iter()
            .map(|r| QualificationDto {
                id: r.id,
                category: r.category,
                level: r.level,
                safety_passed: r.safety_passed,
                certificate_no: r.certificate_no,
                certificate_expires_at: r.certificate_expires_at,
                audit_orders_left: r.audit_orders_left,
            })
            .collect())
    }

    pub async fn record_selfie(
        &self,
        account_id: Uuid,
        selfie_r2_key: &str,
    ) -> AppResult<MitraProfileDto> {
        let key = selfie_r2_key.trim();
        if key.is_empty() {
            return Err(AppError::Validation(
                "Key foto selfie wajib diisi.".to_owned(),
            ));
        }
        let mitra = require_mitra_by_account(&self.pool, account_id).await?;
        let updated = repo::record_selfie(&self.pool, mitra.id, key).await?;
        Ok(to_mitra_dto(updated))
    }

    pub async fn set_online(
        &self,
        account_id: Uuid,
        is_online: bool,
        lat_lng: Option<(f64, f64)>,
    ) -> AppResult<MitraProfileDto> {
        let mitra = require_mitra_by_account(&self.pool, account_id).await?;

        if is_online {
            if mitra.status != "ACTIVE" {
                return Err(AppError::Forbidden);
            }
            let fresh_cutoff = Utc::now() - Duration::hours(SELFIE_FRESH_HOURS);
            let selfie_fresh = mitra.last_selfie_at.is_some_and(|ts| ts >= fresh_cutoff);
            if !selfie_fresh {
                return Err(AppError::Conflict(
                    "Silakan ambil swafoto kehadiran terbaru (<12 jam) sebelum online.".to_owned(),
                ));
            }
        }

        let updated = repo::set_online_status(&self.pool, mitra.id, is_online, lat_lng).await?;
        Ok(to_mitra_dto(updated))
    }

    pub async fn admin_approve_mitra(&self, mitra_id: Uuid) -> AppResult<MitraProfileDto> {
        let updated = repo::approve_mitra_status(&self.pool, mitra_id).await?;
        Ok(to_mitra_dto(updated))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifiedPayoutBankDto {
    pub bank_code: String,
    pub account_number: String,
    pub account_number_masked: String,
    pub holder_name: String,
    pub phone_e164: String,
    pub account_id: Option<Uuid>,
}

/// Fungsi publik lintas-modul (Aturan DOMA) untuk `ledger_payments`:
/// memastikan mitra memiliki rekening aktif dan tidak sedang dalam masa `cooldown 24 jam`.
pub async fn can_receive_payout(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    let _ = get_verified_payout_bank(pool, mitra_id).await?;
    Ok(())
}

/// Mengambil detail rekening pencairan mitra yang sudah lolos cek `cooldown 24 jam`.
pub async fn get_verified_payout_bank(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<VerifiedPayoutBankDto> {
    let mitra = repo::find_mitra_by_id(pool, mitra_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Mitra tidak ditemukan.".to_owned()))?;
    if matches!(mitra.status.as_str(), "SUSPENDED" | "BANNED") {
        return Err(AppError::Conflict(
            "Pencairan ditahan karena akun mitra sedang ditangguhkan.".to_owned(),
        ));
    }
    let bank = repo::find_active_bank_account(pool, mitra_id)
        .await?
        .ok_or_else(|| {
            AppError::Conflict("Mitra belum memiliki rekening pencairan aktif.".to_owned())
        })?;

    if bank.payout_cooldown_until > Utc::now() {
        return Err(AppError::Conflict(
            "Pencairan ditahan selama masa pengamanan 24 jam setelah perubahan rekening."
                .to_owned(),
        ));
    }

    if bank.status == "REJECTED" {
        return Err(AppError::Conflict(
            "Rekening pencairan ditolak bank. Mitra perlu memperbarui data rekening.".to_owned(),
        ));
    }

    let masked = mask_account_number(&bank.account_number);
    Ok(VerifiedPayoutBankDto {
        bank_code: bank.bank_code,
        account_number: bank.account_number,
        account_number_masked: masked,
        holder_name: bank.holder_name,
        phone_e164: mitra.phone_e164,
        account_id: mitra.account_id,
    })
}

/// Fungsi publik DOMA untuk `ledger_payments`: menyimpan hasil cek nama rekening dari bank.
pub async fn record_payout_bank_verdict(
    pool: &PgPool,
    mitra_id: Uuid,
    account_number: &str,
    verified: bool,
) -> AppResult<()> {
    let status = if verified { "VERIFIED" } else { "REJECTED" };
    repo::set_active_bank_status(pool, mitra_id, account_number, status).await
}

/// Fungsi publik DOMA untuk `orders_dispatch` mengambil ID mitra dari `account_id` yang login.
pub async fn get_mitra_id_for_account(pool: &PgPool, account_id: Uuid) -> AppResult<Uuid> {
    let m = require_mitra_by_account(pool, account_id).await?;
    Ok(m.id)
}

/// Fungsi publik DOMA untuk `orders_dispatch` mencari kandidat mitra terbaik.
pub async fn match_candidates_for_order(
    pool: &PgPool,
    category: &str,
    district_code: &str,
    lat: f64,
    lng: f64,
    required_gender: Option<&str>,
    limit: i64,
) -> AppResult<Vec<repo::MatchedCandidateRow>> {
    repo::find_matching_candidates(
        pool,
        category,
        district_code,
        lat,
        lng,
        required_gender,
        limit,
    )
    .await
}

/// Fungsi publik DOMA untuk `orders_dispatch` menyesuaikan skor mutu mitra (mis. saat release order).
pub async fn penalize_mitra_quality(pool: &PgPool, mitra_id: Uuid, delta: i32) -> AppResult<()> {
    repo::adjust_quality_score(pool, mitra_id, delta).await
}

async fn require_mitra_by_account(pool: &PgPool, account_id: Uuid) -> AppResult<MitraRow> {
    repo::find_mitra_by_account_id(pool, account_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Profil mitra tidak ditemukan.".to_owned()))
}

fn normalize_gender(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "L" | "MALE" | "PRIA" => Ok("L"),
        "P" | "FEMALE" | "WANITA" => Ok("P"),
        "UNKNOWN" => Ok("UNKNOWN"),
        _ => Err(AppError::Validation(
            "Jenis kelamin harus bernilai L atau P.".to_owned(),
        )),
    }
}

fn mask_account_number(raw: &str) -> String {
    let len = raw.len();
    if len <= 4 {
        return raw.to_owned();
    }
    let tail = &raw[len - 4..];
    format!("{}{tail}", "*".repeat(len - 4))
}

fn to_mitra_dto(m: MitraRow) -> MitraProfileDto {
    MitraProfileDto {
        id: m.id,
        phone_e164: m.phone_e164,
        account_id: m.account_id,
        name: m.name,
        gender: m.gender,
        status: m.status,
        quality_score: m.quality_score,
        categories: m.categories,
        services: m.services,
        work_days: m.work_days,
        work_start: m.work_start,
        work_end: m.work_end,
        off_from: m.off_from,
        off_until: m.off_until,
        is_online: m.is_online,
        district_code: m.district_code,
        last_selfie_at: m.last_selfie_at,
        terms_version: m.terms_version,
        criova_technician_id: m.criova_technician_id,
    }
}
