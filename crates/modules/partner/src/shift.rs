//! Mitra mulai dan berhenti menerima pesanan: siapa yang boleh online, selfie, dan posisinya.

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use shared::{AppError, AppResult, LatLng};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    pool::SELFIE_VALID_HOURS,
    repo::{self, MitraRow},
};

/// Naikkan setiap isi S&K Mitra berubah: semua mitra diminta menyetujui ulang sebelum online.
pub const MITRA_TERMS_VERSION: &str = "2027-01-05";
/// Tetap berlaku sampai `MITRA_TERMS_VERSION` mulai: perjanjian menjanjikan pemberitahuan 7 hari.
pub const PREVIOUS_MITRA_TERMS_VERSION: &str = "2026-12-27";
/// Di bawah skor ini mitra mengulang materi singkat dulu.
pub const RETRAIN_BELOW_SCORE: i32 = 60;
/// Setelah lulus materi ulang, mitra punya waktu sekian hari untuk memperbaiki skornya.
const RETRAIN_VALID_DAYS: i64 = 30;

/// Awal hari sebuah versi (WIB), sekaligus nama versinya.
pub fn terms_effective_at(version: &str) -> AppResult<DateTime<Utc>> {
    let day: NaiveDate = version
        .parse()
        .map_err(|_| AppError::Internal(format!("Versi S&K mitra {version} bukan tanggal.")))?;
    Ok(day.and_time(NaiveTime::MIN).and_utc() - Duration::hours(7))
}

pub fn has_accepted_terms(accepted: Option<&str>, now: DateTime<Utc>) -> AppResult<bool> {
    Ok(accepted == Some(MITRA_TERMS_VERSION)
        || (accepted == Some(PREVIOUS_MITRA_TERMS_VERSION)
            && now < terms_effective_at(MITRA_TERMS_VERSION)?))
}

#[must_use]
pub fn must_retrain(score: i32, retrained_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    score < RETRAIN_BELOW_SCORE
        && retrained_at.is_none_or(|at| now - at > Duration::days(RETRAIN_VALID_DAYS))
}

/// Selfie masih berlaku sampai kapan; `None` bila harus diambil lagi.
#[must_use]
pub fn selfie_valid_until(mitra: &MitraRow, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    mitra
        .last_selfie_at
        .map(|at| at + Duration::hours(SELFIE_VALID_HOURS))
        .filter(|until| *until > now)
}

pub async fn require_mitra(pool: &PgPool, account_id: Uuid) -> AppResult<MitraRow> {
    repo::find_mitra_by_account_id(pool, account_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Data partner tidak ditemukan.".to_owned()))
}

pub async fn require_active_mitra(pool: &PgPool, account_id: Uuid) -> AppResult<MitraRow> {
    let mitra = require_mitra(pool, account_id).await?;
    match mitra.status.as_str() {
        "ACTIVE" => Ok(mitra),
        "SUSPENDED" | "BANNED" => {
            let reason: Option<String> =
                sqlx::query_scalar("SELECT suspend_reason FROM partner.mitras WHERE id = $1")
                    .bind(mitra.id)
                    .fetch_one(pool)
                    .await?;
            let reason = reason.map_or_else(String::new, |r| format!(": {r}"));
            Err(AppError::blocked(format!(
                "Akun partner dinonaktifkan{reason}. Tanyakan ke tim Mintol lewat Akun → Bantuan."
            )))
        }
        _ => Err(AppError::blocked(
            "Akun partner belum aktif. Tunggu pendaftaran disetujui admin.",
        )),
    }
}

/// Mulai atau berhenti menerima pesanan. Saat berhenti, posisinya dihapus.
pub async fn set_shift(
    pool: &PgPool,
    account_id: Uuid,
    is_online: bool,
    at: Option<LatLng>,
) -> AppResult<MitraRow> {
    let now = Utc::now();
    let mitra = require_active_mitra(pool, account_id).await?;
    if !is_online {
        return repo::set_offline(pool, mitra.id).await;
    }
    if !has_accepted_terms(mitra.terms_version.as_deref(), now)? {
        return Err(AppError::blocked(
            "Setujui S&K Partner (termasuk garansi) dulu untuk menerima order.",
        ));
    }
    if is_skck_overdue(pool, mitra.id).await? {
        return Err(AppError::blocked(
            "Masa tenggang 14 hari resi SKCK sudah habis. Unggah SKCK asli untuk kembali online.",
        ));
    }
    let retrained_at: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT retrained_at FROM partner.mitras WHERE id = $1")
            .bind(mitra.id)
            .fetch_one(pool)
            .await?;
    if must_retrain(mitra.quality_score, retrained_at, now) {
        return Err(AppError::blocked(
            "Skor mutumu di bawah 60. Ulangi materi singkat di menu Skor mutu dulu.",
        ));
    }
    if selfie_valid_until(&mitra, now).is_none() {
        return Err(AppError::blocked(
            "Ambil selfie dulu sebelum menerima order (berlaku 12 jam).",
        ));
    }
    repo::set_online_status(pool, mitra.id, true, at.map(|p| (p.lat, p.lng))).await
}

/// Resi SKCK hanya berlaku sementara sampai SKCK aslinya diunggah.
async fn is_skck_overdue(pool: &PgPool, mitra_id: Uuid) -> AppResult<bool> {
    let overdue: Option<bool> = sqlx::query_scalar(
        "SELECT skck_is_receipt AND COALESCE(skck_due_at <= NOW(), FALSE)
         FROM partner.mitra_kyc_checks WHERE mitra_id = $1
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    Ok(overdue.unwrap_or(false))
}

/// Selfie dari kamera aplikasi; fotonya tampil ke pelanggan selama mitra bertugas.
pub async fn save_selfie(
    pool: &PgPool,
    mitra_id: Uuid,
    media_id: Uuid,
    r2_key: &str,
) -> AppResult<DateTime<Utc>> {
    let taken_at: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE partner.mitras
         SET last_selfie_at = NOW(), last_selfie_media_id = $2, last_selfie_r2_key = $3,
             updated_at = NOW()
         WHERE id = $1 RETURNING last_selfie_at",
    )
    .bind(mitra_id)
    .bind(media_id)
    .bind(r2_key)
    .fetch_one(pool)
    .await?;
    Ok(taken_at + Duration::hours(SELFIE_VALID_HOURS))
}

pub fn ensure_in_indonesia(at: LatLng) -> AppResult<()> {
    if at.is_in_indonesia() {
        Ok(())
    } else {
        Err(AppError::Validation(
            "Titik lokasi di luar Indonesia.".to_owned(),
        ))
    }
}

pub async fn save_position(pool: &PgPool, mitra_id: Uuid, at: LatLng) -> AppResult<()> {
    ensure_in_indonesia(at)?;
    sqlx::query(
        "UPDATE partner.mitras
         SET current_location = ST_SetSRID(ST_MakePoint($2, $3), 4326)::geography,
             located_at = NOW()
         WHERE id = $1",
    )
    .bind(mitra_id)
    .bind(at.lng)
    .bind(at.lat)
    .execute(pool)
    .await?;
    Ok(())
}

/// Posisi terakhir mitra, bila belum lebih tua dari `max_age_hours`.
pub async fn last_position(
    pool: &PgPool,
    mitra_id: Uuid,
    max_age_hours: i32,
) -> AppResult<Option<LatLng>> {
    let at: Option<(f64, f64)> = sqlx::query_as(
        "SELECT ST_Y(current_location::geometry), ST_X(current_location::geometry)
         FROM partner.mitras
         WHERE id = $1 AND current_location IS NOT NULL
           AND located_at > NOW() - make_interval(hours => $2)",
    )
    .bind(mitra_id)
    .bind(max_age_hours)
    .fetch_optional(pool)
    .await?;
    Ok(at.map(|(lat, lng)| LatLng { lat, lng }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_terms_hold_until_the_new_version_starts() {
        let before: DateTime<Utc> = "2027-01-04T16:59:59Z".parse().unwrap();
        let after: DateTime<Utc> = "2027-01-04T17:00:00Z".parse().unwrap();
        let old = Some(PREVIOUS_MITRA_TERMS_VERSION);
        assert!(has_accepted_terms(old, before).unwrap());
        assert!(!has_accepted_terms(old, after).unwrap());
        assert!(has_accepted_terms(Some(MITRA_TERMS_VERSION), before).unwrap());
        assert!(!has_accepted_terms(None, before).unwrap());
    }
}
