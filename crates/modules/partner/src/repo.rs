use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, Utc};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct MitraRow {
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
    pub last_selfie_r2_key: Option<String>,
    pub terms_version: Option<String>,
    pub terms_accepted_at: Option<DateTime<Utc>>,
    pub criova_technician_id: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct BankAccountRow {
    pub id: Uuid,
    pub bank_code: String,
    pub account_number: String,
    pub holder_name: String,
    pub status: String,
    pub is_active: bool,
    pub payout_cooldown_until: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct QualificationRow {
    pub id: Uuid,
    pub category: String,
    pub level: i32,
    pub safety_passed: bool,
    pub quiz_failures: i32,
    pub quiz_locked_until: Option<DateTime<Utc>>,
    pub quiz_passed_at: Option<DateTime<Utc>>,
    pub practical_passed_at: Option<DateTime<Utc>>,
    pub certificate_no: Option<String>,
    pub certificate_expires_at: Option<DateTime<Utc>>,
    pub audit_orders_left: i32,
}

#[derive(Debug, Clone)]
pub struct KrayoImportRow {
    pub criova_technician_id: String,
    pub phone_e164: String,
    pub name: String,
    pub gender: String,
    pub district_code: String,
    pub categories: Vec<String>,
    pub services: Vec<String>,
    pub criova_profile_status: String,
}

pub async fn upsert_krayo_mitra_batch(
    pool: &PgPool,
    rows: &[KrayoImportRow],
) -> AppResult<(usize, usize)> {
    let mut tx = pool.begin().await?;
    let mut inserted = 0_usize;
    let mut updated = 0_usize;

    for row in rows {
        let was_inserted: bool = sqlx::query_scalar(
            "INSERT INTO partner.mitras (
                phone_e164, name, gender, status, categories, services,
                district_code, criova_technician_id, criova_profile_status
             )
             VALUES ($1, $2, $3, 'INVITED', $4, $5, $6, $7, $8)
             ON CONFLICT (criova_technician_id) DO UPDATE
             SET phone_e164 = EXCLUDED.phone_e164,
                 name = EXCLUDED.name,
                 gender = EXCLUDED.gender,
                 categories = EXCLUDED.categories,
                 services = EXCLUDED.services,
                 district_code = EXCLUDED.district_code,
                 criova_profile_status = EXCLUDED.criova_profile_status,
                 updated_at = NOW()
             RETURNING (xmax = 0)",
        )
        .bind(&row.phone_e164)
        .bind(&row.name)
        .bind(&row.gender)
        .bind(&row.categories)
        .bind(&row.services)
        .bind(&row.district_code)
        .bind(&row.criova_technician_id)
        .bind(&row.criova_profile_status)
        .fetch_one(&mut *tx)
        .await?;

        if was_inserted {
            inserted += 1;
        } else {
            updated += 1;
        }
    }

    tx.commit().await?;
    Ok((inserted, updated))
}

pub async fn find_mitra_by_account_id(
    pool: &PgPool,
    account_id: Uuid,
) -> AppResult<Option<MitraRow>> {
    let row = sqlx::query_as::<_, MitraRow>(
        "SELECT id, phone_e164, account_id, name, gender, status, quality_score,
                categories, services, work_days, work_start, work_end, off_from, off_until,
                is_online, district_code, last_selfie_at, last_selfie_r2_key,
                terms_version, terms_accepted_at, criova_technician_id
         FROM partner.mitras
         WHERE account_id = $1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn find_mitra_by_phone(pool: &PgPool, phone_e164: &str) -> AppResult<Option<MitraRow>> {
    let row = sqlx::query_as::<_, MitraRow>(
        "SELECT id, phone_e164, account_id, name, gender, status, quality_score,
                categories, services, work_days, work_start, work_end, off_from, off_until,
                is_online, district_code, last_selfie_at, last_selfie_r2_key,
                terms_version, terms_accepted_at, criova_technician_id
         FROM partner.mitras
         WHERE phone_e164 = $1",
    )
    .bind(phone_e164)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn link_invited_mitra_account(
    pool: &PgPool,
    mitra_id: Uuid,
    account_id: Uuid,
    terms_version: Option<&str>,
) -> AppResult<MitraRow> {
    let row = sqlx::query_as::<_, MitraRow>(
        "UPDATE partner.mitras
         SET account_id = $2,
             terms_version = COALESCE($3, terms_version),
             terms_accepted_at = CASE WHEN $3 IS NOT NULL THEN NOW() ELSE terms_accepted_at END,
             status = CASE WHEN status = 'INVITED' AND $3 IS NOT NULL THEN 'PENDING_REVIEW' ELSE status END,
             updated_at = NOW()
         WHERE id = $1
         RETURNING id, phone_e164, account_id, name, gender, status, quality_score,
                   categories, services, work_days, work_start, work_end, off_from, off_until,
                   is_online, district_code, last_selfie_at, last_selfie_r2_key,
                   terms_version, terms_accepted_at, criova_technician_id",
    )
    .bind(mitra_id)
    .bind(account_id)
    .bind(terms_version)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn upsert_new_mitra(
    pool: &PgPool,
    account_id: Uuid,
    phone_e164: &str,
    name: &str,
    gender: &str,
    district_code: &str,
    categories: &[String],
) -> AppResult<MitraRow> {
    let row = sqlx::query_as::<_, MitraRow>(
        "INSERT INTO partner.mitras (
            phone_e164, account_id, name, gender, status, district_code, categories
         )
         VALUES ($1, $2, $3, $4, 'PENDING_REVIEW', $5, $6)
         ON CONFLICT (phone_e164) DO UPDATE
         SET account_id = COALESCE(partner.mitras.account_id, EXCLUDED.account_id),
             name = EXCLUDED.name,
             gender = EXCLUDED.gender,
             district_code = EXCLUDED.district_code,
             categories = EXCLUDED.categories,
             status = CASE WHEN partner.mitras.status = 'INVITED' THEN 'PENDING_REVIEW' ELSE partner.mitras.status END,
             updated_at = NOW()
         RETURNING id, phone_e164, account_id, name, gender, status, quality_score,
                   categories, services, work_days, work_start, work_end, off_from, off_until,
                   is_online, district_code, last_selfie_at, last_selfie_r2_key,
                   terms_version, terms_accepted_at, criova_technician_id",
    )
    .bind(phone_e164)
    .bind(account_id)
    .bind(name)
    .bind(gender)
    .bind(district_code)
    .bind(categories)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn is_nik_blacklisted_or_registered(
    pool: &PgPool,
    nik_hash: &str,
    current_mitra_id: Uuid,
) -> AppResult<(bool, bool)> {
    let blacklisted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM partner.partner_blacklist WHERE nik_hash = $1)",
    )
    .bind(nik_hash)
    .fetch_one(pool)
    .await?;

    let duplicate_other_mitra: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM partner.mitra_kyc_checks
            WHERE nik_hash = $1
              AND mitra_id <> $2
              AND status IN ('PENDING', 'VERIFIED')
        )",
    )
    .bind(nik_hash)
    .bind(current_mitra_id)
    .fetch_one(pool)
    .await?;

    Ok((blacklisted, duplicate_other_mitra))
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_kyc_check(
    pool: &PgPool,
    mitra_id: Uuid,
    provider_name: &str,
    provider_ref: &str,
    nik_hash: &str,
    nik_encrypted: &str,
    ktp_r2_key: &str,
    selfie_r2_key: &str,
    status: &str,
    reject_reason: Option<&str>,
) -> AppResult<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO partner.mitra_kyc_checks (
            mitra_id, provider_name, provider_ref, nik_hash, nik_encrypted,
            ktp_r2_key, selfie_r2_key, status, reject_reason
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         RETURNING id",
    )
    .bind(mitra_id)
    .bind(provider_name)
    .bind(provider_ref)
    .bind(nik_hash)
    .bind(nik_encrypted)
    .bind(ktp_r2_key)
    .bind(selfie_r2_key)
    .bind(status)
    .bind(reject_reason)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn update_latest_kyc_skck(
    pool: &PgPool,
    mitra_id: Uuid,
    skck_r2_key: &str,
    skck_is_receipt: bool,
    skck_due_at: Option<DateTime<Utc>>,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE partner.mitra_kyc_checks
         SET skck_r2_key = $2,
             skck_is_receipt = $3,
             skck_due_at = $4,
             updated_at = NOW()
         WHERE id = (
             SELECT id FROM partner.mitra_kyc_checks
             WHERE mitra_id = $1
             ORDER BY created_at DESC
             LIMIT 1
         )",
    )
    .bind(mitra_id)
    .bind(skck_r2_key)
    .bind(skck_is_receipt)
    .bind(skck_due_at)
    .execute(pool)
    .await?;

    if res.rows_affected() == 0 {
        return Err(AppError::Validation(
            "Silakan lengkapi pendaftaran KTP dan swafoto terlebih dahulu sebelum unggah SKCK."
                .to_owned(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct WorkScheduleUpdate<'a> {
    pub work_days: &'a [i32],
    pub work_start: i32,
    pub work_end: i32,
    pub off_from: Option<NaiveDate>,
    pub off_until: Option<NaiveDate>,
    pub district_code: Option<&'a str>,
}

pub async fn update_work_schedule(
    pool: &PgPool,
    mitra_id: Uuid,
    update: &WorkScheduleUpdate<'_>,
) -> AppResult<MitraRow> {
    let row = sqlx::query_as::<_, MitraRow>(
        "UPDATE partner.mitras
         SET work_days = $2,
             work_start = $3,
             work_end = $4,
             off_from = $5,
             off_until = $6,
             district_code = COALESCE($7, district_code),
             updated_at = NOW()
         WHERE id = $1
         RETURNING id, phone_e164, account_id, name, gender, status, quality_score,
                   categories, services, work_days, work_start, work_end, off_from, off_until,
                   is_online, district_code, last_selfie_at, last_selfie_r2_key,
                   terms_version, terms_accepted_at, criova_technician_id",
    )
    .bind(mitra_id)
    .bind(update.work_days)
    .bind(update.work_start)
    .bind(update.work_end)
    .bind(update.off_from)
    .bind(update.off_until)
    .bind(update.district_code)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn replace_bank_account_with_cooldown(
    pool: &PgPool,
    mitra_id: Uuid,
    bank_code: &str,
    account_number: &str,
    holder_name: &str,
) -> AppResult<BankAccountRow> {
    let mut tx = pool.begin().await?;

    sqlx::query(
        "UPDATE partner.mitra_bank_accounts
         SET is_active = FALSE, updated_at = NOW()
         WHERE mitra_id = $1 AND is_active = TRUE",
    )
    .bind(mitra_id)
    .execute(&mut *tx)
    .await?;

    let row = sqlx::query_as::<_, BankAccountRow>(
        "INSERT INTO partner.mitra_bank_accounts (
            mitra_id, bank_code, account_number, holder_name, status, is_active, payout_cooldown_until
         )
         VALUES ($1, $2, $3, $4, 'PENDING_REVIEW', TRUE, NOW() + INTERVAL '24 hours')
         RETURNING id, bank_code, account_number, holder_name, status, is_active, payout_cooldown_until",
    )
    .bind(mitra_id)
    .bind(bank_code)
    .bind(account_number)
    .bind(holder_name)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(row)
}

pub async fn find_active_bank_account(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<Option<BankAccountRow>> {
    let row = sqlx::query_as::<_, BankAccountRow>(
        "SELECT id, bank_code, account_number, holder_name, status, is_active, payout_cooldown_until
         FROM partner.mitra_bank_accounts
         WHERE mitra_id = $1 AND is_active = TRUE
         ORDER BY created_at DESC
         LIMIT 1",
    )
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn list_qualifications(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<Vec<QualificationRow>> {
    let rows = sqlx::query_as::<_, QualificationRow>(
        "SELECT id, category, level, safety_passed, quiz_failures, quiz_locked_until,
                quiz_passed_at, practical_passed_at, certificate_no, certificate_expires_at,
                audit_orders_left
         FROM partner.mitra_qualifications
         WHERE mitra_id = $1
         ORDER BY category ASC",
    )
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn record_selfie(pool: &PgPool, mitra_id: Uuid, r2_key: &str) -> AppResult<MitraRow> {
    let row = sqlx::query_as::<_, MitraRow>(
        "UPDATE partner.mitras
         SET last_selfie_at = NOW(),
             last_selfie_r2_key = $2,
             updated_at = NOW()
         WHERE id = $1
         RETURNING id, phone_e164, account_id, name, gender, status, quality_score,
                   categories, services, work_days, work_start, work_end, off_from, off_until,
                   is_online, district_code, last_selfie_at, last_selfie_r2_key,
                   terms_version, terms_accepted_at, criova_technician_id",
    )
    .bind(mitra_id)
    .bind(r2_key)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn set_online_status(
    pool: &PgPool,
    mitra_id: Uuid,
    is_online: bool,
    lat_lng: Option<(f64, f64)>,
) -> AppResult<MitraRow> {
    let row = match lat_lng {
        Some((lat, lng)) => {
            sqlx::query_as::<_, MitraRow>(
                "UPDATE partner.mitras
                 SET is_online = $2,
                     current_location = ST_SetSRID(ST_MakePoint($3, $4), 4326)::geography,
                     updated_at = NOW()
                 WHERE id = $1
                 RETURNING id, phone_e164, account_id, name, gender, status, quality_score,
                           categories, services, work_days, work_start, work_end, off_from, off_until,
                           is_online, district_code, last_selfie_at, last_selfie_r2_key,
                           terms_version, terms_accepted_at, criova_technician_id",
            )
            .bind(mitra_id)
            .bind(is_online)
            .bind(lng)
            .bind(lat)
            .fetch_one(pool)
            .await?
        }
        None => {
            sqlx::query_as::<_, MitraRow>(
                "UPDATE partner.mitras
                 SET is_online = $2,
                     updated_at = NOW()
                 WHERE id = $1
                 RETURNING id, phone_e164, account_id, name, gender, status, quality_score,
                           categories, services, work_days, work_start, work_end, off_from, off_until,
                           is_online, district_code, last_selfie_at, last_selfie_r2_key,
                           terms_version, terms_accepted_at, criova_technician_id",
            )
            .bind(mitra_id)
            .bind(is_online)
            .fetch_one(pool)
            .await?
        }
    };
    Ok(row)
}

pub async fn approve_mitra_status(pool: &PgPool, mitra_id: Uuid) -> AppResult<MitraRow> {
    let row = sqlx::query_as::<_, MitraRow>(
        "UPDATE partner.mitras
         SET status = 'ACTIVE', updated_at = NOW()
         WHERE id = $1
         RETURNING id, phone_e164, account_id, name, gender, status, quality_score,
                   categories, services, work_days, work_start, work_end, off_from, off_until,
                   is_online, district_code, last_selfie_at, last_selfie_r2_key,
                   terms_version, terms_accepted_at, criova_technician_id",
    )
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Data mitra tidak ditemukan.".to_owned()))?;
    Ok(row)
}

#[derive(Debug, Clone, FromRow)]
pub struct MatchedCandidateRow {
    pub mitra_id: Uuid,
    pub account_id: Option<Uuid>,
    pub name: String,
    pub quality_score: i32,
    pub distance_meters: f64,
}

/// Pencocokan kandidat mitra 4 tahap (kualifikasi + status + PostGIS 15 km + ranking skor mutu).
pub async fn find_matching_candidates(
    pool: &PgPool,
    category: &str,
    district_code: &str,
    lat: f64,
    lng: f64,
    required_gender: Option<&str>,
    limit: i64,
) -> AppResult<Vec<MatchedCandidateRow>> {
    let rows = sqlx::query_as::<_, MatchedCandidateRow>(
        "SELECT id AS mitra_id,
                account_id,
                name,
                quality_score,
                COALESCE(
                    ST_Distance(
                        current_location,
                        ST_SetSRID(ST_MakePoint($2, $3), 4326)::geography
                    ),
                    0.0
                ) AS distance_meters
         FROM partner.mitras
         WHERE status = 'ACTIVE'
           AND is_online = TRUE
           AND $1 = ANY(categories)
           AND ($4::text IS NULL OR gender = $4)
           AND (
               current_location IS NULL
               OR ST_DWithin(
                   current_location,
                   ST_SetSRID(ST_MakePoint($2, $3), 4326)::geography,
                   15000
               )
           )
         ORDER BY
           (district_code = $5) DESC,
           quality_score DESC,
           distance_meters ASC
         LIMIT $6",
    )
    .bind(category)
    .bind(lng)
    .bind(lat)
    .bind(required_gender)
    .bind(district_code)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn adjust_quality_score(pool: &PgPool, mitra_id: Uuid, delta: i32) -> AppResult<()> {
    sqlx::query(
        "UPDATE partner.mitras
         SET quality_score = GREATEST(0, LEAST(100, quality_score + $2)),
             updated_at = NOW()
         WHERE id = $1",
    )
    .bind(mitra_id)
    .bind(delta)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn find_mitra_by_id(pool: &PgPool, mitra_id: Uuid) -> AppResult<Option<MitraRow>> {
    let row = sqlx::query_as::<_, MitraRow>(
        "SELECT id, phone_e164, account_id, name, gender, status, quality_score,
                categories, services, work_days, work_start, work_end, off_from, off_until,
                is_online, district_code, last_selfie_at, last_selfie_r2_key,
                terms_version, terms_accepted_at, criova_technician_id
         FROM partner.mitras
         WHERE id = $1",
    )
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn set_active_bank_status(
    pool: &PgPool,
    mitra_id: Uuid,
    account_number: &str,
    status: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE partner.mitra_bank_accounts
         SET status = $3, updated_at = NOW()
         WHERE mitra_id = $1 AND account_number = $2 AND is_active = TRUE",
    )
    .bind(mitra_id)
    .bind(account_number)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(())
}

/// Fungsi publik DOMA: kategori yang punya mitra aktif. Kategori tanpa mitra tidak bisa dipesan.
pub async fn list_active_categories(pool: &PgPool) -> AppResult<HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT unnest(categories) FROM partner.mitras WHERE status = 'ACTIVE'",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}
