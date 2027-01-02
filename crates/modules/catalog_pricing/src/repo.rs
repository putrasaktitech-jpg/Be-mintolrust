use chrono::{DateTime, Utc};
use serde_json::Value;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    promos::{MONTHLY_BUDGET_RP, lock_budget_tx},
    rewards::return_points_tx,
};

#[derive(Debug, Clone, FromRow)]
pub struct ServiceRow {
    pub code: String,
    pub pillar: String,
    pub category: String,
    pub name: String,
    pub per_unit: bool,
    pub is_inspection: bool,
    pub supports_destination: bool,
    pub requires_same_gender_safety: bool,
    pub variants_json: Value,
    pub intake_schema_json: Value,
    pub checklist_schema_json: Value,
    pub warranty_days: i32,
    pub is_active: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct DistrictRow {
    pub code: String,
    pub province: String,
    pub regency: String,
    pub district: String,
    pub normalized_aliases: Vec<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PromoRow {
    pub id: Uuid,
    pub code: String,
    pub kind: String,
    pub value: i64,
    pub max_discount_rp: i64,
    pub monthly_budget_rp: i64,
    pub budget_used_rp: i64,
    pub min_net_margin_rp: i64,
    pub max_discount_per_phone_monthly_rp: i64,
    pub quota_per_phone: i32,
    pub is_active: bool,
    pub starts_at: DateTime<Utc>,
    pub ends_at: Option<DateTime<Utc>>,
}

pub async fn list_services(pool: &PgPool, active_only: bool) -> AppResult<Vec<ServiceRow>> {
    let sql = if active_only {
        "SELECT code, pillar, category, name, per_unit, is_inspection, supports_destination,
                requires_same_gender_safety, variants_json, intake_schema_json, checklist_schema_json,
                warranty_days, is_active
         FROM catalog_pricing.services
         WHERE is_active = TRUE
         ORDER BY pillar ASC, category ASC, name ASC"
    } else {
        "SELECT code, pillar, category, name, per_unit, is_inspection, supports_destination,
                requires_same_gender_safety, variants_json, intake_schema_json, checklist_schema_json,
                warranty_days, is_active
         FROM catalog_pricing.services
         ORDER BY pillar ASC, category ASC, name ASC"
    };

    let rows = sqlx::query_as::<_, ServiceRow>(sql).fetch_all(pool).await?;
    Ok(rows)
}

pub async fn find_service_by_code(pool: &PgPool, code: &str) -> AppResult<Option<ServiceRow>> {
    let row = sqlx::query_as::<_, ServiceRow>(
        "SELECT code, pillar, category, name, per_unit, is_inspection, supports_destination,
                requires_same_gender_safety, variants_json, intake_schema_json, checklist_schema_json,
                warranty_days, is_active
         FROM catalog_pricing.services
         WHERE code = $1",
    )
    .bind(code)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn search_wilayah(pool: &PgPool, query: Option<&str>) -> AppResult<Vec<DistrictRow>> {
    let rows = match query.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let normalized = normalize_district_query(q);
            let like_pat = format!("%{q}%");
            sqlx::query_as::<_, DistrictRow>(
                "SELECT code, province, regency, district, normalized_aliases
                 FROM catalog_pricing.wilayah_districts
                 WHERE district ILIKE $1
                    OR regency ILIKE $1
                    OR $2 = ANY(normalized_aliases)
                 ORDER BY province ASC, regency ASC, district ASC
                 LIMIT 50",
            )
            .bind(like_pat)
            .bind(normalized)
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query_as::<_, DistrictRow>(
                "SELECT code, province, regency, district, normalized_aliases
                 FROM catalog_pricing.wilayah_districts
                 ORDER BY province ASC, regency ASC, district ASC
                 LIMIT 100",
            )
            .fetch_all(pool)
            .await?
        }
    };
    Ok(rows)
}

#[must_use]
pub fn normalize_district_query(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .to_ascii_lowercase()
        .replace('.', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    cleaned
        .strip_prefix("kecamatan ")
        .or_else(|| cleaned.strip_prefix("kec "))
        .unwrap_or(&cleaned)
        .trim()
        .to_owned()
}

/// Mencocokkan nama kecamatan terhadap `wilayah_districts` (`normalized_aliases`),
/// dengan fallback spasial PostGIS (`ST_DWithin` 25 km) jika nama tidak cocok.
pub async fn resolve_district(
    pool: &PgPool,
    district_name: Option<&str>,
    lat: f64,
    lng: f64,
) -> AppResult<Option<DistrictRow>> {
    if let Some(raw) = district_name.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = normalize_district_query(raw);
        let by_name = sqlx::query_as::<_, DistrictRow>(
            "SELECT code, province, regency, district, normalized_aliases
             FROM catalog_pricing.wilayah_districts
             WHERE $1 = ANY(normalized_aliases) OR LOWER(district) = $1
             LIMIT 1",
        )
        .bind(&normalized)
        .fetch_optional(pool)
        .await?;

        if by_name.is_some() {
            return Ok(by_name);
        }
    }

    let by_geo = sqlx::query_as::<_, DistrictRow>(
        "SELECT code, province, regency, district, normalized_aliases
         FROM catalog_pricing.wilayah_districts
         WHERE ST_DWithin(
             center_point,
             ST_SetSRID(ST_MakePoint($1, $2), 4326)::geography,
             25000
         )
         ORDER BY center_point <-> ST_SetSRID(ST_MakePoint($1, $2), 4326)::geography
         LIMIT 1",
    )
    .bind(lng)
    .bind(lat)
    .fetch_optional(pool)
    .await?;

    Ok(by_geo)
}

/// Awal bulan berjalan menurut WIB; anggaran promo otomatis kembali penuh setiap bulan.
pub(crate) const MONTH_START_WIB: &str =
    "(date_trunc('month', NOW() AT TIME ZONE 'Asia/Jakarta') AT TIME ZONE 'Asia/Jakarta')";

pub async fn find_promo_by_code(pool: &PgPool, code: &str) -> AppResult<Option<PromoRow>> {
    let sql = format!(
        "SELECT p.id, p.code, p.kind, p.value, p.max_discount_rp, p.monthly_budget_rp,
                (SELECT COALESCE(SUM(r.discount_rp), 0)::bigint
                 FROM catalog_pricing.promo_redemptions r
                 WHERE r.promo_id = p.id AND r.status IN ('RESERVED', 'USED')
                   AND r.created_at >= {MONTH_START_WIB}) AS budget_used_rp,
                p.min_net_margin_rp, p.max_discount_per_phone_monthly_rp, p.quota_per_phone,
                p.is_active, p.starts_at, p.ends_at
         FROM catalog_pricing.promos p
         WHERE UPPER(p.code) = UPPER($1)"
    );
    let row = sqlx::query_as::<_, PromoRow>(&sql)
        .bind(code.trim())
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub struct PromoReservationInput {
    pub code: String,
    pub phone_hash: String,
    pub account_id: Uuid,
    pub order_id: Uuid,
    pub discount_rp: i64,
}

/// Memesan jatah promo di transaksi pembuatan order. Baris promo dikunci sehingga anggaran
/// dan kuota per nomor HP tidak bisa terlampaui oleh permintaan bersamaan.
pub async fn reserve_promo_tx(
    tx: &mut Transaction<'_, Postgres>,
    input: &PromoReservationInput,
) -> AppResult<()> {
    lock_budget_tx(tx).await?;
    let promo: Option<(Uuid, i64, i64, i32)> = sqlx::query_as(
        "SELECT id, monthly_budget_rp, max_discount_per_phone_monthly_rp, quota_per_phone
         FROM catalog_pricing.promos
         WHERE UPPER(code) = UPPER($1) AND is_active = TRUE
           AND starts_at <= NOW() AND (ends_at IS NULL OR ends_at > NOW())
         FOR UPDATE",
    )
    .bind(input.code.trim())
    .fetch_optional(&mut **tx)
    .await?;
    let (promo_id, budget_rp, phone_cap_rp, quota) = promo.ok_or_else(|| {
        AppError::Conflict("Kode promo sudah tidak berlaku atau kedaluwarsa.".to_owned())
    })?;

    let all_used: i64 = sqlx::query_scalar(&format!(
        "SELECT COALESCE(SUM(discount_rp), 0)::bigint FROM catalog_pricing.promo_redemptions
         WHERE status IN ('RESERVED', 'USED') AND created_at >= {MONTH_START_WIB}"
    ))
    .fetch_one(&mut **tx)
    .await?;
    let usage_sql = format!(
        "SELECT COALESCE(SUM(discount_rp) FILTER (WHERE created_at >= {MONTH_START_WIB}), 0)::bigint,
                COALESCE(SUM(discount_rp) FILTER (WHERE phone_hash = $2 AND created_at >= {MONTH_START_WIB}), 0)::bigint,
                COUNT(*) FILTER (WHERE phone_hash = $2)
         FROM catalog_pricing.promo_redemptions
         WHERE promo_id = $1 AND status IN ('RESERVED', 'USED')"
    );
    let (month_used, phone_month_used, phone_count): (i64, i64, i64) = sqlx::query_as(&usage_sql)
        .bind(promo_id)
        .bind(&input.phone_hash)
        .fetch_one(&mut **tx)
        .await?;

    let after_month = month_used
        .checked_add(input.discount_rp)
        .ok_or(AppError::ArithmeticOverflow)?;
    let after_phone = phone_month_used
        .checked_add(input.discount_rp)
        .ok_or(AppError::ArithmeticOverflow)?;
    if after_month > budget_rp || all_used + input.discount_rp > MONTHLY_BUDGET_RP {
        return Err(AppError::Conflict(
            "Kuota anggaran promo bulan ini sudah habis.".to_owned(),
        ));
    }
    // 0 berarti tanpa batas nominal per nomor, sama seperti `max_discount_rp`.
    if phone_count >= i64::from(quota) || (phone_cap_rp > 0 && after_phone > phone_cap_rp) {
        return Err(AppError::Conflict(
            "Jatah promo untuk nomor HP ini sudah habis.".to_owned(),
        ));
    }

    sqlx::query(
        "INSERT INTO catalog_pricing.promo_redemptions
            (promo_id, phone_hash, account_id, order_id, discount_rp, status)
         VALUES ($1, $2, $3, $4, $5, 'RESERVED')",
    )
    .bind(promo_id)
    .bind(&input.phone_hash)
    .bind(input.account_id)
    .bind(input.order_id)
    .bind(input.discount_rp)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE catalog_pricing.promos SET budget_used_rp = $2 WHERE id = $1")
        .bind(promo_id)
        .bind(after_month)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Mengembalikan jatah promo dan poin saat order batal atau kedaluwarsa.
pub async fn release_discounts_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_ids: &[Uuid],
) -> AppResult<()> {
    sqlx::query(
        "UPDATE catalog_pricing.promo_redemptions
         SET status = 'RELEASED', updated_at = NOW()
         WHERE order_id = ANY($1) AND status = 'RESERVED'",
    )
    .bind(order_ids)
    .execute(&mut **tx)
    .await?;
    return_points_tx(tx, order_ids).await
}

/// Menandai promo terpakai saat order lunas, dengan diskon final (bisa lebih kecil dari reservasi).
pub async fn mark_promo_redemption_used_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    final_discount_rp: i64,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE catalog_pricing.promo_redemptions
         SET status = 'USED', discount_rp = $2, updated_at = NOW()
         WHERE order_id = $1 AND status = 'RESERVED'",
    )
    .bind(order_id)
    .bind(final_discount_rp)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn insert_promo_claim(pool: &PgPool, promo_id: Uuid, account_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO catalog_pricing.promo_claims (promo_id, account_id)
         VALUES ($1, $2)
         ON CONFLICT (promo_id, account_id) DO NOTHING",
    )
    .bind(promo_id)
    .bind(account_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn insert_service_demand(
    pool: &PgPool,
    account_id: Uuid,
    service_code: &str,
    district_code: &str,
) -> AppResult<Uuid> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO catalog_pricing.service_demands (account_id, service_code, district_code)
         VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(account_id)
    .bind(service_code)
    .bind(district_code)
    .fetch_one(pool)
    .await?;
    Ok(id)
}
