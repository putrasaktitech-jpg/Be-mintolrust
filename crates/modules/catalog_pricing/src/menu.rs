//! Katalog lengkap untuk aplikasi: standar kerja tiap layanan dan harga satu kunjungan yang
//! berisi jasa utama serta jasa tambahan.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult, Rupiah};
use sqlx::{FromRow, PgPool};

use crate::{
    calculator::{MIN_ORDER_SUBTOTAL_RP, QuoteBreakdown, calculate_quote_breakdown},
    service::{MAX_UNITS, ServiceVariantDto, parse_variants},
};

/// Jasa utama ditambah jasa tambahan dalam satu kunjungan.
pub const MAX_CART_LINES: usize = 6;
/// Kode varian untuk layanan yang hanya punya satu harga.
const STANDARD_VARIANT: &str = "STANDAR";

#[derive(Debug, Clone, FromRow)]
pub struct CategoryInfo {
    pub id: String,
    pub name: String,
    pub partner_name: String,
    pub needs_photos: bool,
    pub has_gender_choice: bool,
}

#[derive(Debug, Clone, FromRow)]
struct MenuRow {
    code: String,
    category: String,
    name: String,
    per_unit: bool,
    is_inspection: bool,
    supports_destination: bool,
    variants_json: Value,
    intake_schema_json: Value,
    warranty_days: i32,
    is_active: bool,
    details_json: Value,
    needs_photos: bool,
    has_gender_choice: bool,
    stop_when_json: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofPhoto {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartRange {
    pub name: String,
    pub min: i64,
    pub max: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reminder {
    pub days: i64,
    pub why: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
}

/// Isi `details_json`; kosong untuk layanan yang tidak dijual di aplikasi.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceDetails {
    pub description: String,
    pub unit_label: String,
    pub minutes: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remind: Option<Reminder>,
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
    pub photos_before: Vec<ProofPhoto>,
    pub photos_after: Vec<ProofPhoto>,
    pub warranty_covers: String,
    pub parts: Vec<PartRange>,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntakeField {
    pub id: String,
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    pub required: bool,
    /// Pilihan yang membuat jasa ini tidak boleh dikerjakan, beserta alasannya.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub stop: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub code: String,
    pub category: String,
    pub name: String,
    pub per_unit: bool,
    pub is_inspection: bool,
    pub needs_destination: bool,
    pub variants: Vec<ServiceVariantDto>,
    pub intake: Vec<IntakeField>,
    pub warranty_days: i32,
    pub is_active: bool,
    pub details: ServiceDetails,
    /// `false` untuk jasa yang menyangkut orang: pekerjaannya tidak difoto.
    pub needs_photos: bool,
    pub has_gender_choice: bool,
    pub stop_when: Vec<String>,
}

impl ServiceInfo {
    fn from_row(row: MenuRow) -> AppResult<Self> {
        let broken = |err: serde_json::Error| {
            AppError::Internal(format!("Katalog {} rusak: {err}", row.code))
        };
        Ok(Self {
            variants: parse_variants(&row.variants_json)?,
            details: serde_json::from_value(row.details_json.clone()).map_err(broken)?,
            // Layanan contoh masa awal memakai bentuk pertanyaan lain dan tidak dijual di aplikasi.
            intake: if row.details_json.get("unitLabel").is_some() {
                serde_json::from_value(row.intake_schema_json.clone()).map_err(broken)?
            } else {
                Vec::new()
            },
            stop_when: serde_json::from_value(row.stop_when_json.clone()).map_err(broken)?,
            code: row.code,
            category: row.category,
            name: row.name,
            per_unit: row.per_unit,
            is_inspection: row.is_inspection,
            needs_destination: row.supports_destination,
            warranty_days: row.warranty_days,
            is_active: row.is_active,
            needs_photos: row.needs_photos,
            has_gender_choice: row.has_gender_choice,
        })
    }

    #[must_use]
    pub fn unit_label(&self) -> &str {
        match self.details.unit_label.as_str() {
            "" => "unit",
            label => label,
        }
    }

    /// Kosong bila layanannya hanya punya satu pilihan standar.
    #[must_use]
    pub fn variant_label<'a>(&'a self, code: &'a str) -> &'a str {
        if code == STANDARD_VARIANT && self.variants.len() <= 1 {
            return "";
        }
        self.variants
            .iter()
            .find(|v| v.code == code)
            .map_or(code, |v| v.label.as_str())
    }

    /// "2 × Cuci AC · Split Wall 1 PK" atau "Sopir harian · 2 hari".
    #[must_use]
    pub fn summary(&self, variant: &str, units: i32) -> String {
        let quantity = if self.unit_label() == "unit" {
            format!("{units} × {}", self.name)
        } else if !self.per_unit || units == 1 {
            self.name.clone()
        } else {
            format!("{} · {units} {}", self.name, self.unit_label())
        };
        match self.variant_label(variant) {
            "" => quantity,
            label => format!("{quantity} · {label}"),
        }
    }

    #[must_use]
    pub fn estimated_minutes(&self, units: i32) -> i64 {
        if self.per_unit {
            self.details.minutes * i64::from(units)
        } else {
            self.details.minutes
        }
    }
}

const MENU_SQL: &str = "
    SELECT s.code, s.category, s.name, s.per_unit, s.is_inspection, s.supports_destination,
           s.variants_json, s.intake_schema_json, s.warranty_days, s.is_active, s.details_json,
           COALESCE(c.needs_photos, TRUE) AS needs_photos,
           COALESCE(c.has_gender_choice, FALSE) AS has_gender_choice,
           COALESCE(c.stop_when_json, '[]'::jsonb) AS stop_when_json
    FROM catalog_pricing.services s
    LEFT JOIN catalog_pricing.service_categories c ON c.id = s.category";

/// Layanan yang dijual di aplikasi saat ini, menurut urutan tampilnya.
pub async fn list_open_services(pool: &PgPool) -> AppResult<Vec<ServiceInfo>> {
    let rows = sqlx::query_as::<_, MenuRow>(&format!(
        "{MENU_SQL} WHERE s.is_active AND c.id IS NOT NULL ORDER BY s.sort_order"
    ))
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(ServiceInfo::from_row).collect()
}

/// Layanan menurut kodenya, termasuk yang sudah tidak dijual supaya pesanan lama tetap terbaca.
pub async fn find_services(
    pool: &PgPool,
    codes: &[String],
) -> AppResult<HashMap<String, ServiceInfo>> {
    let rows = sqlx::query_as::<_, MenuRow>(&format!("{MENU_SQL} WHERE s.code = ANY($1)"))
        .bind(codes)
        .fetch_all(pool)
        .await?;
    rows.into_iter()
        .map(|row| ServiceInfo::from_row(row).map(|info| (info.code.clone(), info)))
        .collect()
}

pub async fn list_service_categories(pool: &PgPool) -> AppResult<Vec<CategoryInfo>> {
    let rows = sqlx::query_as::<_, CategoryInfo>(
        "SELECT id, name, partner_name, needs_photos, has_gender_choice
         FROM catalog_pricing.service_categories ORDER BY sort_order",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone)]
pub struct CartLine {
    pub service: String,
    pub variant: String,
    pub units: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PricedLine {
    pub service: String,
    #[serde(rename = "acType")]
    pub variant: String,
    pub units: i32,
    pub price_per_unit: i64,
    pub subtotal: i64,
}

#[derive(Debug, Clone)]
pub struct CartQuote {
    pub main: PricedLine,
    pub items: Vec<PricedLine>,
    pub breakdown: QuoteBreakdown,
    pub has_warranty: bool,
}

fn price_line(service: &ServiceInfo, line: &CartLine) -> AppResult<PricedLine> {
    if !(1..=MAX_UNITS).contains(&line.units) {
        return Err(AppError::Validation(
            "Jumlah minimal 1, maksimal 20.".to_owned(),
        ));
    }
    let variant = service
        .variants
        .iter()
        .find(|v| v.code == line.variant)
        .ok_or_else(|| {
            AppError::Validation("Pilihan ini tidak tersedia untuk layanan itu.".to_owned())
        })?;
    // Layanan per kunjungan tetap satu harga, berapa pun jumlah yang dikirim.
    let units = if service.per_unit { line.units } else { 1 };
    Ok(PricedLine {
        service: service.code.clone(),
        variant: variant.code.clone(),
        units,
        price_per_unit: variant.price_rp,
        subtotal: variant
            .price_rp
            .checked_mul(i64::from(units))
            .ok_or(AppError::ArithmeticOverflow)?,
    })
}

/// Harga satu kunjungan. Jasa tambahan harus sekategori dengan jasa utama (dikerjakan mitra yang
/// sama) dan bukan jasa cek, karena harga cek bukan harga pekerjaan.
pub fn quote_cart(
    services: &HashMap<String, ServiceInfo>,
    main: &CartLine,
    extras: &[CartLine],
) -> AppResult<CartQuote> {
    let find = |code: &str| {
        services
            .get(code)
            .filter(|s| s.is_active)
            .ok_or_else(|| AppError::Validation("Layanan ini belum dibuka.".to_owned()))
    };
    if extras.len() + 1 > MAX_CART_LINES {
        return Err(AppError::Validation(format!(
            "Maksimal {MAX_CART_LINES} jasa dalam satu kunjungan."
        )));
    }
    let main_service = find(&main.service)?;
    let priced_main = price_line(main_service, main)?;
    let mut subtotal = Rupiah(priced_main.subtotal);
    let mut items: Vec<PricedLine> = Vec::with_capacity(extras.len());
    for line in extras {
        let service = find(&line.service)?;
        if service.category != main_service.category || service.is_inspection {
            return Err(AppError::Validation(
                "Jasa tambahan harus satu kategori dengan jasa utama.".to_owned(),
            ));
        }
        if service.code == main_service.code || items.iter().any(|i| i.service == service.code) {
            return Err(AppError::Validation(
                "Jasa yang sama cukup ditambah jumlahnya.".to_owned(),
            ));
        }
        let priced = price_line(service, line)?;
        subtotal = subtotal.checked_add(Rupiah(priced.subtotal))?;
        items.push(priced);
    }
    if subtotal < Rupiah(MIN_ORDER_SUBTOTAL_RP) {
        return Err(AppError::Validation(
            "Pesanan minimal Rp50.000 per kunjungan. Tambah jumlah atau pilih paket lain."
                .to_owned(),
        ));
    }
    Ok(CartQuote {
        main: priced_main,
        items,
        breakdown: calculate_quote_breakdown(subtotal, Rupiah::ZERO)?,
        has_warranty: main_service.warranty_days > 0,
    })
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FeePart {
    pub key: &'static str,
    pub label: &'static str,
    pub note: &'static str,
    pub amount: i64,
}

const TRANSACTION_FEE_RP: i64 = 4_500;
const PROTECTION_FEE_RP: i64 = 15_000;

/// Rincian biaya layanan untuk ditampilkan; jumlahnya selalu sama dengan biaya layanan.
#[must_use]
pub fn fee_breakdown(app_fee_rp: i64, has_warranty: bool) -> Vec<FeePart> {
    let transaction = TRANSACTION_FEE_RP.min(app_fee_rp);
    let protection = PROTECTION_FEE_RP.min(app_fee_rp - transaction);
    [
        FeePart {
            key: "platform",
            label: "Pemesanan & pencarian partner",
            note: "Aplikasi, pencocokan partner terdekat, chat, dan layanan pelanggan.",
            amount: app_fee_rp - transaction - protection,
        },
        FeePart {
            key: "perlindungan",
            label: "Perlindungan pesanan",
            note: if has_warranty {
                "Garansi pekerjaan, partner terverifikasi KTP dan selfie, tombol darurat."
            } else {
                "Partner terverifikasi KTP dan selfie, dan tombol darurat."
            },
            amount: protection,
        },
        FeePart {
            key: "transaksi",
            label: "Biaya pembayaran",
            note: "Biaya bank, QRIS, atau GoPay/OVO untuk memproses pembayaran.",
            amount: transaction,
        },
    ]
    .into_iter()
    .filter(|part| part.amount > 0)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(code: &str, price_rp: i64) -> ServiceInfo {
        ServiceInfo {
            code: code.to_owned(),
            category: "ac".to_owned(),
            name: "Cuci AC".to_owned(),
            per_unit: true,
            is_inspection: false,
            needs_destination: false,
            variants: vec![ServiceVariantDto {
                code: "SPLIT_1".to_owned(),
                label: "Split Wall 1 PK".to_owned(),
                price_rp,
            }],
            intake: vec![],
            warranty_days: 7,
            is_active: true,
            details: ServiceDetails::default(),
            needs_photos: true,
            has_gender_choice: false,
            stop_when: vec![],
        }
    }

    fn line(service: &str, units: i32) -> CartLine {
        CartLine {
            service: service.to_owned(),
            variant: "SPLIT_1".to_owned(),
            units,
        }
    }

    #[test]
    fn cart_prices_every_line_and_rejects_bad_combinations() {
        let mut menu = HashMap::from([
            ("cuci".to_owned(), service("cuci", 75_000)),
            ("freon".to_owned(), service("freon", 250_000)),
            ("cek".to_owned(), service("cek", 60_000)),
            ("murah".to_owned(), service("murah", 20_000)),
        ]);
        menu.get_mut("cek").unwrap().is_inspection = true;

        let quote = quote_cart(&menu, &line("cuci", 2), &[line("freon", 1)]).unwrap();
        assert_eq!(quote.breakdown.subtotal, Rupiah(400_000));
        assert_eq!(quote.breakdown.app_fee, Rupiah(40_000));
        assert_eq!(quote.items[0].subtotal, 250_000);
        let parts = fee_breakdown(40_000, true);
        assert_eq!(parts.iter().map(|p| p.amount).sum::<i64>(), 40_000);

        for (main, extras) in [
            (line("cuci", 21), vec![]),
            (line("murah", 1), vec![]),
            (line("cuci", 1), vec![line("cuci", 1)]),
            (line("cuci", 1), vec![line("cek", 1)]),
            (line("tidak-ada", 1), vec![]),
        ] {
            assert!(quote_cart(&menu, &main, &extras).is_err());
        }
    }

    #[test]
    fn summary_names_the_unit_only_when_needed() {
        let mut item = service("cuci", 75_000);
        assert_eq!(item.summary("SPLIT_1", 2), "2 × Cuci AC · Split Wall 1 PK");
        item.details.unit_label = "jam".to_owned();
        item.variants[0].code = STANDARD_VARIANT.to_owned();
        assert_eq!(item.summary(STANDARD_VARIANT, 2), "Cuci AC · 2 jam");
        assert_eq!(item.summary(STANDARD_VARIANT, 1), "Cuci AC");
    }
}
