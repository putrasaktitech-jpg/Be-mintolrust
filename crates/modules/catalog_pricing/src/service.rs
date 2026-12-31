use std::collections::BTreeMap;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult, Rupiah};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    calculator::{
        MIN_ORDER_SUBTOTAL_RP, PromoKind, PromoRule, calculate_quote_breakdown,
        evaluate_promo_with_guardrail,
    },
    repo,
};

#[derive(Clone)]
pub struct CatalogService {
    pub pool: PgPool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ServiceVariantDto {
    pub code: String,
    pub label: String,
    pub price_rp: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CatalogServiceDto {
    pub code: String,
    pub pillar: String,
    pub category: String,
    pub name: String,
    pub per_unit: bool,
    pub is_inspection: bool,
    pub supports_destination: bool,
    pub requires_same_gender_safety: bool,
    pub variants: Vec<ServiceVariantDto>,
    pub intake_schema_json: Value,
    pub checklist_schema_json: Value,
    pub warranty_days: i32,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CatalogCategoryDto {
    pub id: String,
    pub pillar: String,
    pub name: String,
    pub open: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WilayahDistrictDto {
    pub code: String,
    pub province: String,
    pub regency: String,
    pub district: String,
    pub normalized_aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QuoteItemInput {
    pub variant_code: String,
    pub units: i32,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct QuoteRequestInput {
    pub service_code: String,
    pub variant_code: Option<String>,
    pub units: Option<i32>,
    pub items: Option<Vec<QuoteItemInput>>,
    pub promo_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct QuoteDto {
    pub service_code: String,
    pub subtotal_rp: i64,
    pub app_fee_rp: i64,
    pub partner_commission_rp: i64,
    pub mitra_share_rp: i64,
    pub promo_discount_rp: i64,
    pub locked_total_rp: i64,
    pub applied_promo_code: Option<String>,
}

impl CatalogService {
    pub async fn list_services(&self, active_only: bool) -> AppResult<Vec<CatalogServiceDto>> {
        let rows = repo::list_services(&self.pool, active_only).await?;
        rows.into_iter()
            .map(|r| {
                let variants = parse_variants(&r.variants_json)?;
                Ok(CatalogServiceDto {
                    code: r.code,
                    pillar: r.pillar,
                    category: r.category,
                    name: r.name,
                    per_unit: r.per_unit,
                    is_inspection: r.is_inspection,
                    supports_destination: r.supports_destination,
                    requires_same_gender_safety: r.requires_same_gender_safety,
                    variants,
                    intake_schema_json: r.intake_schema_json,
                    checklist_schema_json: r.checklist_schema_json,
                    warranty_days: r.warranty_days,
                    is_active: r.is_active,
                })
            })
            .collect()
    }

    pub async fn list_categories(&self) -> AppResult<Vec<CatalogCategoryDto>> {
        let rows = repo::list_services(&self.pool, false).await?;
        let mut by_cat: BTreeMap<String, CatalogCategoryDto> = BTreeMap::new();

        for row in rows {
            by_cat
                .entry(row.category.clone())
                .and_modify(|cat| {
                    if row.is_active {
                        cat.open = true;
                    }
                })
                .or_insert_with(|| CatalogCategoryDto {
                    id: row.category.clone(),
                    pillar: row.pillar,
                    name: humanize_category(&row.category),
                    open: row.is_active,
                });
        }

        Ok(by_cat.into_values().collect())
    }

    pub async fn list_wilayah(&self, query: Option<&str>) -> AppResult<Vec<WilayahDistrictDto>> {
        let rows = repo::search_wilayah(&self.pool, query).await?;
        Ok(rows
            .into_iter()
            .map(|r| WilayahDistrictDto {
                code: r.code,
                province: r.province,
                regency: r.regency,
                district: r.district,
                normalized_aliases: r.normalized_aliases,
            })
            .collect())
    }

    pub async fn calculate_quote(&self, req: &QuoteRequestInput) -> AppResult<QuoteDto> {
        let service = repo::find_service_by_code(&self.pool, req.service_code.trim())
            .await?
            .ok_or_else(|| AppError::NotFound("Layanan tidak ditemukan.".to_owned()))?;

        if !service.is_active {
            return Err(AppError::Conflict(
                "Layanan ini belum tersedia di wilayahmu saat ini.".to_owned(),
            ));
        }

        let variants = parse_variants(&service.variants_json)?;
        let subtotal = compute_subtotal_from_variants(&variants, req)?;
        if subtotal < Rupiah(MIN_ORDER_SUBTOTAL_RP) {
            return Err(AppError::Validation(
                "Pesanan minimal Rp50.000 per kunjungan. Tambah jumlah atau pilih paket lain."
                    .to_owned(),
            ));
        }
        let base_breakdown = calculate_quote_breakdown(subtotal, Rupiah::ZERO)?;

        let (promo_discount, applied_promo_code) = match req
            .promo_code
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            Some(code) => {
                let promo = repo::find_promo_by_code(&self.pool, code)
                    .await?
                    .ok_or_else(|| AppError::NotFound("Kode promo tidak ditemukan.".to_owned()))?;

                let now = Utc::now();
                if !promo.is_active
                    || promo.starts_at > now
                    || promo.ends_at.is_some_and(|e| e < now)
                {
                    return Err(AppError::Conflict(
                        "Kode promo sudah tidak berlaku atau kedaluwarsa.".to_owned(),
                    ));
                }

                let kind = match promo.kind.as_str() {
                    "FIXED_RP" => PromoKind::FixedRp,
                    "PERCENT_BPS" => PromoKind::PercentBps,
                    _ => {
                        return Err(AppError::Internal(
                            "Tipe promo di database tidak dikenali.".to_owned(),
                        ));
                    }
                };

                let rule = PromoRule {
                    kind,
                    value: promo.value,
                    max_discount_rp: promo.max_discount_rp,
                    monthly_budget_rp: promo.monthly_budget_rp,
                    budget_used_rp: promo.budget_used_rp,
                    min_net_margin_rp: promo.min_net_margin_rp,
                };
                let discount = evaluate_promo_with_guardrail(
                    subtotal,
                    base_breakdown.app_fee,
                    base_breakdown.partner_commission,
                    &rule,
                )?;
                (discount, Some(promo.code))
            }
            None => (Rupiah::ZERO, None),
        };

        let final_breakdown = calculate_quote_breakdown(subtotal, promo_discount)?;

        Ok(QuoteDto {
            service_code: service.code,
            subtotal_rp: final_breakdown.subtotal.as_i64(),
            app_fee_rp: final_breakdown.app_fee.as_i64(),
            partner_commission_rp: final_breakdown.partner_commission.as_i64(),
            mitra_share_rp: final_breakdown.mitra_share.as_i64(),
            promo_discount_rp: final_breakdown.promo_discount.as_i64(),
            locked_total_rp: final_breakdown.locked_total.as_i64(),
            applied_promo_code,
        })
    }

    pub async fn claim_promo(&self, account_id: Uuid, code: &str) -> AppResult<()> {
        let promo = repo::find_promo_by_code(&self.pool, code)
            .await?
            .ok_or_else(|| AppError::NotFound("Kode promo tidak ditemukan.".to_owned()))?;
        if !promo.is_active {
            return Err(AppError::Conflict(
                "Kode promo sudah tidak aktif.".to_owned(),
            ));
        }
        repo::insert_promo_claim(&self.pool, promo.id, account_id).await
    }

    pub async fn record_service_demand(
        &self,
        account_id: Uuid,
        service_code: &str,
        district_code: &str,
    ) -> AppResult<Uuid> {
        let _service = repo::find_service_by_code(&self.pool, service_code.trim())
            .await?
            .ok_or_else(|| AppError::NotFound("Layanan tidak ditemukan.".to_owned()))?;

        let district = district_code.trim();
        if district.is_empty() {
            return Err(AppError::Validation(
                "Kode kecamatan wajib diisi.".to_owned(),
            ));
        }

        repo::insert_service_demand(&self.pool, account_id, service_code.trim(), district).await
    }
}

#[derive(Debug, Clone)]
pub struct ServiceMeta {
    pub code: String,
    pub category: String,
    pub is_inspection: bool,
    pub supports_destination: bool,
    pub requires_same_gender_safety: bool,
    pub warranty_days: i32,
}

/// Fungsi publik DOMA untuk `orders_dispatch` membaca metadata layanan tanpa query SQL langsung.
pub async fn get_active_service_meta(pool: &PgPool, code: &str) -> AppResult<ServiceMeta> {
    let row = repo::find_service_by_code(pool, code.trim())
        .await?
        .ok_or_else(|| AppError::NotFound("Layanan tidak ditemukan.".to_owned()))?;
    if !row.is_active {
        return Err(AppError::Conflict(
            "Layanan ini belum tersedia saat ini.".to_owned(),
        ));
    }
    Ok(ServiceMeta {
        code: row.code,
        category: row.category,
        is_inspection: row.is_inspection,
        supports_destination: row.supports_destination,
        requires_same_gender_safety: row.requires_same_gender_safety,
        warranty_days: row.warranty_days,
    })
}

pub(crate) fn parse_variants(raw: &Value) -> AppResult<Vec<ServiceVariantDto>> {
    let arr = raw.as_array().ok_or_else(|| {
        AppError::Internal("Format variants_json layanan tidak valid.".to_owned())
    })?;

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let code = item
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::Internal("Variant layanan kehilangan field code.".to_owned()))?
            .to_owned();
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(&code)
            .to_owned();
        let price_rp = item
            .get("price_rp")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                AppError::Internal("Variant layanan kehilangan field price_rp.".to_owned())
            })?;

        out.push(ServiceVariantDto {
            code,
            label,
            price_rp,
        });
    }
    Ok(out)
}

pub(crate) const MAX_UNITS: i32 = 20;

fn compute_subtotal_from_variants(
    variants: &[ServiceVariantDto],
    req: &QuoteRequestInput,
) -> AppResult<Rupiah> {
    if let Some(items) = &req.items
        && !items.is_empty()
    {
        let mut total = Rupiah::ZERO;
        for item in items {
            if !(1..=MAX_UNITS).contains(&item.units) {
                return Err(AppError::Validation(
                    "Jumlah minimal 1, maksimal 20.".to_owned(),
                ));
            }
            let variant = variants
                .iter()
                .find(|v| v.code == item.variant_code.trim())
                .ok_or_else(|| {
                    AppError::Validation(format!("Varian '{}' tidak ditemukan.", item.variant_code))
                })?;

            let line_total = variant
                .price_rp
                .checked_mul(i64::from(item.units))
                .ok_or(AppError::ArithmeticOverflow)?;
            total = total.checked_add(Rupiah(line_total))?;
        }
        return Ok(total);
    }

    let units = req.units.unwrap_or(1);
    if !(1..=MAX_UNITS).contains(&units) {
        return Err(AppError::Validation(
            "Jumlah minimal 1, maksimal 20.".to_owned(),
        ));
    }

    let variant = match req.variant_code.as_deref().map(str::trim) {
        Some(vc) if !vc.is_empty() => variants.iter().find(|v| v.code == vc).ok_or_else(|| {
            AppError::Validation(format!("Varian '{vc}' tidak ditemukan pada layanan ini."))
        })?,
        _ => variants
            .first()
            .ok_or_else(|| AppError::Internal("Layanan belum memiliki varian harga.".to_owned()))?,
    };

    let subtotal = variant
        .price_rp
        .checked_mul(i64::from(units))
        .ok_or(AppError::ArithmeticOverflow)?;
    Ok(Rupiah(subtotal))
}

fn humanize_category(slug: &str) -> String {
    slug.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizer_strips_kecamatan_prefixes() {
        assert_eq!(
            repo::normalize_district_query("Kec. Kebayoran Baru"),
            "kebayoran baru"
        );
        assert_eq!(
            repo::normalize_district_query("  Kecamatan   Kebayoran Baru "),
            "kebayoran baru"
        );
    }
}
