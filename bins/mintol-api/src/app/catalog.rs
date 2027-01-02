use std::collections::HashSet;

use adapters::normalize_bank_code;
use axum::{Json, extract::State};
use catalog_pricing::{
    IntakeField, ServiceDetails, ServiceInfo, list_open_services, list_service_categories,
};
use partner::list_active_categories;
use serde::Serialize;
use shared::AppResult;

use super::{AppApi, Customer};

#[derive(Serialize)]
struct Variant {
    code: String,
    label: String,
    price: i64,
}

/// Layanan seperti tampil di aplikasi: harga, isi pekerjaan, dan pertanyaan sebelum pesan.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerService {
    id: String,
    category: String,
    name: String,
    per_unit: bool,
    variants: Vec<Variant>,
    intake: Vec<IntakeField>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    inspection: bool,
    warranty_days: i32,
    gender_choice: bool,
    #[serde(flatten)]
    details: ServiceDetails,
}

impl From<ServiceInfo> for CustomerService {
    fn from(s: ServiceInfo) -> Self {
        Self {
            id: s.code,
            category: s.category,
            name: s.name,
            per_unit: s.per_unit,
            variants: s
                .variants
                .into_iter()
                .map(|v| Variant {
                    code: v.code,
                    label: v.label,
                    price: v.price_rp,
                })
                .collect(),
            intake: s.intake,
            inspection: s.is_inspection,
            warranty_days: s.warranty_days,
            gender_choice: s.has_gender_choice,
            details: s.details,
        }
    }
}

pub async fn customer_services(
    State(state): State<AppApi>,
) -> AppResult<Json<Vec<CustomerService>>> {
    let services = list_open_services(state.pool()).await?;
    Ok(Json(services.into_iter().map(Into::into).collect()))
}

pub async fn signed_in_services(
    State(state): State<AppApi>,
    _: Customer,
) -> AppResult<Json<Vec<CustomerService>>> {
    customer_services(State(state)).await
}

#[derive(Serialize)]
pub struct ServiceChoice {
    id: String,
    name: String,
    category: String,
}

/// Pilihan "layanan yang dikerjakan" untuk mitra.
pub async fn services(State(state): State<AppApi>) -> AppResult<Json<Vec<ServiceChoice>>> {
    let services = list_open_services(state.pool()).await?;
    Ok(Json(
        services
            .into_iter()
            .map(|s| ServiceChoice {
                id: s.code,
                name: s.name,
                category: s.category,
            })
            .collect(),
    ))
}

#[derive(Serialize)]
pub struct Category {
    id: String,
    name: String,
    /// Ada jasa yang dijual dan ada mitra aktif yang mengerjakannya.
    open: bool,
}

/// Kategori yang punya jasa dijual dan mitra aktif.
pub async fn open_categories(state: &AppApi) -> AppResult<HashSet<String>> {
    let staffed = list_active_categories(state.pool()).await?;
    Ok(list_open_services(state.pool())
        .await?
        .into_iter()
        .map(|s| s.category)
        .filter(|category| staffed.contains(category))
        .collect())
}

pub async fn categories(State(state): State<AppApi>) -> AppResult<Json<Vec<Category>>> {
    let open = open_categories(&state).await?;
    let categories = list_service_categories(state.pool()).await?;
    Ok(Json(
        categories
            .into_iter()
            .map(|c| Category {
                open: open.contains(&c.id),
                id: c.id,
                name: c.name,
            })
            .collect(),
    ))
}

#[derive(Serialize)]
pub struct PayoutChannel {
    pub code: &'static str,
    pub name: &'static str,
    pub category: &'static str,
}

const fn channel(code: &'static str, name: &'static str, category: &'static str) -> PayoutChannel {
    PayoutChannel {
        code,
        name,
        category,
    }
}

/// Hanya bank: Kirim DOKU ke e-wallet belum didukung.
pub const PAYOUT_CHANNELS: [PayoutChannel; 22] = [
    channel("ID_BNC", "Bank Neo Commerce", "BANK"),
    channel("ID_BCA", "BCA", "BANK"),
    channel("ID_BJB", "BJB", "BANK"),
    channel("ID_BNI", "BNI", "BANK"),
    channel("ID_BRI", "BRI", "BANK"),
    channel("ID_BSI", "BSI", "BANK"),
    channel("ID_BTN", "BTN", "BANK"),
    channel("ID_BTPN", "BTPN", "BANK"),
    channel("ID_CIMB", "CIMB Niaga", "BANK"),
    channel("ID_DANAMON", "Danamon", "BANK"),
    channel("ID_DBS", "DBS", "BANK"),
    channel("ID_JAGO", "Jago", "BANK"),
    channel("ID_MANDIRI", "Mandiri", "BANK"),
    channel("ID_MAYBANK", "Maybank", "BANK"),
    channel("ID_MEGA", "Mega", "BANK"),
    channel("ID_MUAMALAT", "Muamalat", "BANK"),
    channel("ID_OCBC", "OCBC NISP", "BANK"),
    channel("ID_PANIN", "Panin", "BANK"),
    channel("ID_PERMATA", "Permata", "BANK"),
    channel("ID_SEABANK", "SeaBank", "BANK"),
    channel("ID_SINARMAS", "Sinarmas", "BANK"),
    channel("ID_UOB", "UOB", "BANK"),
];

/// Kode dari aplikasi (`ID_BCA`), data lama (`BCA`), atau kode bank setelah dikirim (`014`).
fn find_payout_channel(code: &str) -> Option<&'static PayoutChannel> {
    let bank = normalize_bank_code(code);
    PAYOUT_CHANNELS
        .iter()
        .find(|c| c.code == code || (bank.is_some() && normalize_bank_code(c.code) == bank))
}

pub fn payout_channel_name(code: &str) -> String {
    find_payout_channel(code)
        .map_or(code, |c| c.name)
        .to_owned()
}

pub fn payout_channel_code(code: &str) -> String {
    find_payout_channel(code)
        .map_or(code, |c| c.code)
        .to_owned()
}

pub async fn payout_channels() -> Json<&'static [PayoutChannel]> {
    Json(&PAYOUT_CHANNELS)
}
