//! Sertifikat internal per keahlian, bisa dicek siapa saja lewat nomornya.

use chrono::{DateTime, Utc};
use rand::RngCore;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    onboarding::find_registration, repo::MitraRow, service_quality::require_mitra,
    shift::has_accepted_terms, skill_catalog::find_skill, skills::SkillStanding,
};

pub const CERTIFICATE_DAYS: i32 = 365;

/// Mis. `MTL-BH1-202701-9F3A2C`.
pub(crate) fn new_certificate_no(menu_code: &str) -> String {
    let mut suffix = [0_u8; 3];
    rand::rngs::OsRng.fill_bytes(&mut suffix);
    let suffix = hex::encode_upper(suffix);
    format!("MTL-{menu_code}1-{}-{suffix}", Utc::now().format("%Y%m"))
}

#[derive(FromRow)]
struct CertificateRow {
    id: Uuid,
    mitra_id: Uuid,
    category: String,
    certificate_no: String,
    certificate_issued_at: Option<DateTime<Utc>>,
    certificate_expires_at: Option<DateTime<Utc>>,
    practical_passed_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Certificate {
    pub id: Uuid,
    pub category: String,
    pub certificate_no: String,
    pub level: i32,
    pub title: String,
    /// Kosong bila belum semua jasanya terbukti.
    pub summary: String,
    pub services: Vec<String>,
    pub partner_name: String,
    pub district_code: String,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub inactive_reason: Option<&'static str>,
}

const CERTIFICATE_SQL: &str = "SELECT id, mitra_id, category, certificate_no,
        certificate_issued_at, certificate_expires_at, practical_passed_at
    FROM partner.mitra_qualifications
    WHERE practical_passed_at IS NOT NULL AND certificate_no IS NOT NULL";

pub async fn list_certificates(pool: &PgPool, mitra: MitraRow) -> AppResult<Vec<Certificate>> {
    let rows: Vec<CertificateRow> = sqlx::query_as(&format!(
        "{CERTIFICATE_SQL} AND mitra_id = $1 ORDER BY practical_passed_at DESC"
    ))
    .bind(mitra.id)
    .fetch_all(pool)
    .await?;
    let inactive = mitra_problem(pool, &mitra).await?;
    let standing = SkillStanding::of(pool, mitra).await?;
    // Keahlian yang sudah tidak ada di daftar tidak lagi disertifikasi.
    Ok(rows
        .into_iter()
        .filter_map(|row| describe(row, &standing, inactive).ok())
        .collect())
}

pub async fn find_certificate(pool: &PgPool, number: &str) -> AppResult<Certificate> {
    let not_found = || AppError::NotFound("Sertifikat tidak ditemukan.".to_owned());
    let row: CertificateRow = sqlx::query_as(&format!("{CERTIFICATE_SQL} AND certificate_no = $1"))
        .bind(number.trim().to_uppercase())
        .fetch_optional(pool)
        .await?
        .ok_or_else(not_found)?;
    let mitra = require_mitra(pool, row.mitra_id).await?;
    let inactive = mitra_problem(pool, &mitra).await?;
    let standing = SkillStanding::of(pool, mitra).await?;
    describe(row, &standing, inactive)
}

async fn mitra_problem(pool: &PgPool, mitra: &MitraRow) -> AppResult<Option<&'static str>> {
    let now = Utc::now();
    if mitra.status != "ACTIVE" {
        return Ok(Some("Akun partner belum/tidak aktif."));
    }
    let files = find_registration(pool, mitra.id).await?;
    if files.skck_is_receipt && files.skck_due_at.is_some_and(|due| due <= now) {
        return Ok(Some("Masa tenggang SKCK 14 hari terlewati."));
    }
    if !has_accepted_terms(mitra.terms_version.as_deref(), now)? {
        return Ok(Some("Menunggu persetujuan pembaruan S&K Mitra."));
    }
    Ok(None)
}

fn describe(
    row: CertificateRow,
    standing: &SkillStanding,
    mitra_problem: Option<&'static str>,
) -> AppResult<Certificate> {
    let (menu, tier) = find_skill(&row.category)?;
    let services = standing.proven(menu);
    let is_complete = tier.services.iter().all(|s| services.contains(s));
    let issued_at = row.certificate_issued_at.unwrap_or(row.practical_passed_at);
    let expires_at = row
        .certificate_expires_at
        .unwrap_or(issued_at + chrono::Duration::days(i64::from(CERTIFICATE_DAYS)));
    let is_expired = expires_at <= Utc::now();
    Ok(Certificate {
        id: row.id,
        category: row.category,
        certificate_no: row.certificate_no,
        level: tier.level,
        title: tier.label.clone(),
        summary: if is_complete {
            tier.summary.clone()
        } else {
            String::new()
        },
        services,
        partner_name: standing.mitra.name.clone(),
        district_code: standing.mitra.district_code.clone(),
        issued_at,
        expires_at,
        inactive_reason: mitra_problem
            .or_else(|| is_expired.then_some("Masa berlaku sertifikat habis.")),
    })
}
