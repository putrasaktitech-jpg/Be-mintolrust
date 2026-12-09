use chrono::{DateTime, Utc};
use serde_json::Value;
use shared::AppResult;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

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
    pub bps_code: String,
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
                "SELECT bps_code, province, regency, district, normalized_aliases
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
                "SELECT bps_code, province, regency, district, normalized_aliases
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
            "SELECT bps_code, province, regency, district, normalized_aliases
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
        "SELECT bps_code, province, regency, district, normalized_aliases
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

pub async fn find_promo_by_code(pool: &PgPool, code: &str) -> AppResult<Option<PromoRow>> {
    let row = sqlx::query_as::<_, PromoRow>(
        "SELECT id, code, kind, value, max_discount_rp, monthly_budget_rp, budget_used_rp,
                min_net_margin_rp, max_discount_per_phone_monthly_rp, quota_per_phone,
                is_active, starts_at, ends_at
         FROM catalog_pricing.promos
         WHERE UPPER(code) = UPPER($1)",
    )
    .bind(code.trim())
    .fetch_optional(pool)
    .await?;
    Ok(row)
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
