use std::sync::LazyLock;

use axum::{Json, extract::State};
use orders_dispatch::customer::list_popular_services;
use partner::count_district_partners;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};

use super::{AppApi, AppQuery, Customer, orders::DistrictQuery};

/// Artikel pendek di beranda. Tanpa klaim medis: arahkan ke dokter hewan bila ragu.
#[derive(Clone, Serialize, Deserialize)]
struct HomeTip {
    id: String,
    title: String,
    body: String,
    category: String,
    /// Jasa untuk tombol pesan; kosong = artikel saja.
    service: Option<String>,
}

static TIPS: LazyLock<Result<Vec<HomeTip>, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("home_tips.json")).map_err(|err| err.to_string())
});

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeFeed {
    active_partners: Option<i64>,
    popular: Vec<String>,
    tips: &'static [HomeTip],
}

pub async fn feed(
    State(state): State<AppApi>,
    _: Customer,
    AppQuery(query): AppQuery<DistrictQuery>,
) -> AppResult<Json<HomeFeed>> {
    let tips = TIPS
        .as_ref()
        .map_err(|err| AppError::Internal(format!("Artikel beranda rusak: {err}")))?;
    let (active_partners, popular) = match query.district_code.filter(|c| !c.trim().is_empty()) {
        Some(code) => {
            super::require_district(&code)?;
            let (online, _) = count_district_partners(state.pool(), &code).await?;
            (
                Some(online),
                list_popular_services(state.pool(), &code).await?,
            )
        }
        None => (None, Vec::new()),
    };
    Ok(Json(HomeFeed {
        active_partners,
        popular,
        tips,
    }))
}
