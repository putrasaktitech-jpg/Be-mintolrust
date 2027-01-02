//! Data kerja mitra aktif: wilayah, layanan, jadwal, perkenalan, dan rekening.

use std::collections::BTreeSet;

use adapters::normalize_bank_code;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::repo::{self, BankAccountRow, MitraRow};

const MAX_OFF_DAYS: i64 = 60;
const BIO_MAX: usize = 160;

#[derive(Debug, Clone, FromRow)]
pub struct MitraDetails {
    pub bio: Option<String>,
    pub ac_types: Vec<String>,
    /// Saat admin menyetujui berkasnya.
    pub reviewed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub async fn find_details(pool: &PgPool, mitra_id: Uuid) -> AppResult<MitraDetails> {
    Ok(sqlx::query_as(
        "SELECT bio, ac_types, reviewed_at, created_at FROM partner.mitras WHERE id = $1",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?)
}

/// Layanan yang boleh diaktifkan mitra, urut seperti `offered` (semua layanan di keahliannya).
pub async fn allowed_services(
    pool: &PgPool,
    mitra: &MitraRow,
    offered: &[String],
) -> AppResult<Vec<String>> {
    if mitra.services.is_empty() {
        return Ok(offered.to_vec());
    }
    let proven: Vec<String> = sqlx::query_scalar(
        "SELECT service_code FROM partner.mitra_services
         WHERE mitra_id = $1 AND status IN ('ACTIVE', 'PAUSED')",
    )
    .bind(mitra.id)
    .fetch_all(pool)
    .await?;
    let allowed: BTreeSet<&String> = mitra.services.iter().chain(&proven).collect();
    Ok(offered
        .iter()
        .filter(|code| allowed.contains(code))
        .cloned()
        .collect())
}

/// Yang `None` tidak diubah.
#[derive(Debug, Clone, Default)]
pub struct WorkChange {
    pub district_code: Option<String>,
    pub ac_types: Option<Vec<String>>,
    pub services: Option<Vec<String>>,
    pub bio: Option<String>,
    /// `L` atau `P`.
    pub gender: Option<String>,
    /// 1 = Senin sampai 7 = Minggu.
    pub work_days: Option<Vec<i32>>,
    pub work_start: Option<i32>,
    pub work_end: Option<i32>,
    /// `Some(None)` menghapus masa libur.
    pub off: Option<Option<(NaiveDate, NaiveDate)>>,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::Validation(message.into())
}

pub async fn change_work(
    pool: &PgPool,
    mitra: &MitraRow,
    change: &WorkChange,
    offered: &[String],
) -> AppResult<()> {
    if matches!(
        mitra.status.as_str(),
        "INVITED" | "REGISTERING" | "PENDING_SKCK" | "PENDING_REVIEW"
    ) {
        return Err(AppError::Conflict(
            "Lengkapi pendaftaran dulu; data kerja bisa diubah setelah disetujui.".to_owned(),
        ));
    }
    let days = change.work_days.as_ref().unwrap_or(&mitra.work_days);
    let days: BTreeSet<i32> = days.iter().copied().collect();
    if days.is_empty() || days.iter().any(|d| !(1..=7).contains(d)) {
        return Err(invalid("Pilih minimal satu hari kerja."));
    }
    let start = change.work_start.unwrap_or(mitra.work_start);
    let end = change.work_end.unwrap_or(mitra.work_end);
    if !(0..=23).contains(&start) || !(1..=24).contains(&end) || end <= start {
        return Err(invalid("Jam selesai harus setelah jam mulai."));
    }
    let off = match change.off {
        Some(off) => off,
        None => mitra.off_from.zip(mitra.off_until),
    };
    if let (Some(Some(_)), Some((from, until))) = (change.off, off) {
        if until < from {
            return Err(invalid("Tanggal akhir libur sebelum tanggal mulai."));
        }
        if until - from > Duration::days(MAX_OFF_DAYS) {
            return Err(invalid(format!("Libur paling lama {MAX_OFF_DAYS} hari.")));
        }
    }
    if change
        .bio
        .as_ref()
        .is_some_and(|b| b.chars().count() > BIO_MAX)
    {
        return Err(invalid(format!("Perkenalan maksimal {BIO_MAX} karakter.")));
    }
    let is_ac = mitra.categories.iter().any(|c| c == "ac");
    if is_ac && change.ac_types.as_ref().is_some_and(Vec::is_empty) {
        return Err(invalid("Pilih minimal satu tipe AC."));
    }

    let allowed = allowed_services(pool, mitra, offered).await?;
    let services = match &change.services {
        None => None,
        Some(chosen) if chosen.is_empty() => {
            return Err(invalid("Pilih minimal satu layanan."));
        }
        Some(chosen) if chosen.iter().any(|code| !allowed.contains(code)) => {
            return Err(invalid(
                "Layanan itu di luar keahlianmu. Tambah keahlian dulu.",
            ));
        }
        // Kosong berarti semua layanan di keahliannya, termasuk yang baru dijual nanti.
        Some(chosen) if allowed.len() == offered.len() && chosen.len() == offered.len() => {
            Some(Vec::new())
        }
        Some(chosen) => Some(chosen.clone()),
    };

    let mut tx = pool.begin().await?;
    if services.is_some() {
        // Diingat supaya layanan yang dimatikan bisa dinyalakan lagi tanpa uji ulang.
        sqlx::query(
            "INSERT INTO partner.mitra_services (mitra_id, service_code)
             SELECT $1, UNNEST($2::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(mitra.id)
        .bind(&allowed)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE partner.mitras
         SET district_code = COALESCE($2, district_code), ac_types = COALESCE($3, ac_types),
             services = COALESCE($4, services),
             bio = CASE WHEN $5::text IS NULL THEN bio ELSE NULLIF($5, '') END,
             gender = COALESCE($6, gender), work_days = $7, work_start = $8, work_end = $9,
             off_from = $10, off_until = $11, updated_at = NOW()
         WHERE id = $1",
    )
    .bind(mitra.id)
    .bind(&change.district_code)
    .bind(&change.ac_types)
    .bind(services)
    .bind(&change.bio)
    .bind(&change.gender)
    .bind(days.into_iter().collect::<Vec<i32>>())
    .bind(start)
    .bind(end)
    .bind(off.map(|(from, _)| from))
    .bind(off.map(|(_, until)| until))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Kode bank yang bisa menerima Kirim DOKU.
pub fn supported_bank(code: &str) -> AppResult<&'static str> {
    normalize_bank_code(code)
        .ok_or_else(|| invalid("Bank itu belum didukung untuk tarik saldo. Pilih bank lain, ya."))
}

/// Rekening yang dipakai sekarang dan rekening baru yang masih dalam masa pengamanan.
#[derive(Debug, Clone, Default)]
pub struct BankAccounts {
    pub current: Option<BankAccountRow>,
    /// Berikut waktu pengajuannya.
    pub waiting: Option<(BankAccountRow, DateTime<Utc>)>,
}

#[derive(FromRow)]
struct DatedBankRow {
    #[sqlx(flatten)]
    bank: BankAccountRow,
    created_at: DateTime<Utc>,
}

const BANK_SQL: &str = "SELECT id, bank_code, account_number, holder_name, status, is_active,
                               payout_cooldown_until, created_at
                        FROM partner.mitra_bank_accounts WHERE mitra_id = $1";

pub async fn bank_accounts(
    pool: &PgPool,
    mitra_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<BankAccounts> {
    let rows: Vec<DatedBankRow> = sqlx::query_as(&format!(
        "{BANK_SQL} ORDER BY is_active DESC, created_at DESC LIMIT 2"
    ))
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    let mut rows = rows.into_iter();
    let Some(active) = rows.next().filter(|r| r.bank.is_active) else {
        return Ok(BankAccounts::default());
    };
    let previous = rows.next().map(|r| r.bank);
    if active.bank.payout_cooldown_until <= now || previous.is_none() {
        return Ok(BankAccounts {
            current: Some(active.bank),
            waiting: None,
        });
    }
    Ok(BankAccounts {
        current: previous,
        waiting: Some((active.bank, active.created_at)),
    })
}

pub async fn change_bank_account(
    pool: &PgPool,
    mitra: &MitraRow,
    bank_code: &str,
    account_number: &str,
    holder_name: &str,
) -> AppResult<()> {
    if !matches!(mitra.status.as_str(), "ACTIVE" | "SUSPENDED") {
        return Err(AppError::Conflict(
            "Rekening diisi lewat formulir pendaftaran sebelum disetujui.".to_owned(),
        ));
    }
    let bank = supported_bank(bank_code)?;
    repo::replace_bank_account_with_cooldown(pool, mitra.id, bank, account_number, holder_name)
        .await?;
    Ok(())
}

/// Kembali ke rekening sebelumnya selama yang baru masih dalam masa pengamanan.
pub async fn cancel_bank_change(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    let accounts = bank_accounts(pool, mitra_id, Utc::now()).await?;
    let (Some(previous), Some((waiting, _))) = (accounts.current, accounts.waiting) else {
        return Ok(());
    };
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM partner.mitra_bank_accounts WHERE id = $1")
        .bind(waiting.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE partner.mitra_bank_accounts SET is_active = TRUE, updated_at = NOW() WHERE id = $1",
    )
    .bind(previous.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
