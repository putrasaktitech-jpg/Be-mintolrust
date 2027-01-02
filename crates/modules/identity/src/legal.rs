//! Versi perjanjian dan persetujuan pengguna. Isinya harus sama dengan dokumen yang tampil di aplikasi.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use shared::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::repo;

/// Naikkan setiap isi dokumen berubah: semua pengguna diminta menyetujui ulang di aplikasi.
pub const LEGAL_VERSION: &str = "2027-01-07";
/// Tetap berlaku sampai `LEGAL_VERSION` mulai: perjanjian menjanjikan pemberitahuan 7 hari.
pub const PREVIOUS_LEGAL_VERSION: &str = "2026-12-27";
pub const LEGAL_CHANGES: &str = "Kebijakan Privasi kini menyebut catatan jumlah AC di rumahmu, yang dipakai untuk mengingatkan waktu cuci.";

pub const CONSENT_KINDS: [&str; 7] = [
    "TERMS",
    "MARKETING",
    "IDENTITY",
    "SKCK",
    "LOCATION",
    "AI",
    "GUARDIAN",
];
/// Persetujuan yang boleh ditarik tanpa menghapus akun.
const WITHDRAWABLE: [&str; 3] = ["MARKETING", "LOCATION", "AI"];

#[derive(Debug, Clone)]
pub struct ConsentState {
    /// Jenis persetujuan yang masih berlaku beserta versi terakhirnya.
    pub accepted: BTreeMap<String, String>,
    pub terms_accepted: bool,
    /// Tanggal mulai versi baru, bila pengguna ini masih memakai versi sebelumnya.
    pub upcoming_at: Option<DateTime<Utc>>,
}

pub async fn consent_state(
    pool: &PgPool,
    account_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<ConsentState> {
    let mut accepted = BTreeMap::new();
    // Baris terbaru lebih dulu, jadi versi pertama yang ditemui adalah yang terakhir disetujui.
    for row in repo::list_user_consents(pool, account_id).await? {
        if row.withdrawn_at.is_none() && CONSENT_KINDS.contains(&row.kind.as_str()) {
            accepted.entry(row.kind).or_insert(row.version);
        }
    }
    let starts_at = effective_at(LEGAL_VERSION)?;
    let terms = accepted.get("TERMS").map(String::as_str);
    let on_previous = terms == Some(PREVIOUS_LEGAL_VERSION) && now < starts_at;
    Ok(ConsentState {
        terms_accepted: terms == Some(LEGAL_VERSION) || on_previous,
        upcoming_at: on_previous.then_some(starts_at),
        accepted,
    })
}

/// Menolak bila pengguna belum menyetujui pemakaian data jenis ini.
pub async fn require_consent(pool: &PgPool, account_id: Uuid, kind: &str) -> AppResult<()> {
    let state = consent_state(pool, account_id, Utc::now()).await?;
    if state.accepted.contains_key(kind) {
        Ok(())
    } else {
        Err(AppError::blocked(
            "Setujui pemakaian data untuk langkah ini dulu. Perbarui aplikasi bila kotak persetujuan belum muncul.",
        ))
    }
}

pub async fn give_consents(
    pool: &PgPool,
    account_id: Uuid,
    kinds: &[String],
    version: &str,
) -> AppResult<()> {
    if version != LEGAL_VERSION {
        return Err(AppError::Validation(
            "Versi ketentuan sudah berubah. Muat ulang lalu setujui versi terbaru.".to_owned(),
        ));
    }
    let known: Vec<&String> = kinds
        .iter()
        .filter(|k| CONSENT_KINDS.contains(&k.as_str()))
        .collect();
    if known.is_empty() {
        return Err(AppError::Validation(
            "Jenis persetujuan tidak dikenal.".to_owned(),
        ));
    }
    for kind in known {
        repo::upsert_user_consent(pool, account_id, kind, version).await?;
    }
    Ok(())
}

pub async fn withdraw_consent(pool: &PgPool, account_id: Uuid, kind: &str) -> AppResult<()> {
    if !WITHDRAWABLE.contains(&kind) {
        return Err(AppError::Validation(
            "Persetujuan ini tidak bisa ditarik terpisah. Hapus akun bila tidak ingin lagi memakai Mintol."
                .to_owned(),
        ));
    }
    match repo::withdraw_user_consent(pool, account_id, kind).await {
        // Sudah ditarik sebelumnya: keadaannya sudah seperti yang diminta.
        Err(AppError::NotFound(_)) => Ok(()),
        other => other,
    }
}

/// Versi berlaku mulai pukul 00.00 WIB pada tanggal yang menjadi namanya.
fn effective_at(version: &str) -> AppResult<DateTime<Utc>> {
    let date = NaiveDate::parse_from_str(version, "%Y-%m-%d")
        .map_err(|_| AppError::Internal(format!("Versi perjanjian '{version}' bukan tanggal.")))?;
    Ok(date.and_time(NaiveTime::MIN).and_utc() - chrono::Duration::hours(7))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_starts_at_midnight_wib() {
        assert_eq!(
            effective_at("2027-01-07").unwrap().to_rfc3339(),
            "2027-01-06T17:00:00+00:00"
        );
    }
}
