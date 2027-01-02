//! Promo, voucher, poin, ajak teman, dan status Mintol Plus.

use axum::{Json, extract::State, http::StatusCode};
use catalog_pricing::{
    CartLine,
    promos::{self, PromoView},
    rewards::{
        self, EXCHANGE_POINTS, Exchanged, POINTS_MAX_PER_ORDER, PointsHistory, Referral,
        RewardsSummary,
    },
};
use chrono::Utc;
use orders_dispatch::{
    VisitSlot,
    discounts::{load_promo_account, promo_draft},
    placement::quote_visit,
};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

use super::{AppApi, AppJson, AppQuery, Customer, orders::parse_extras};

const EXCHANGE_VALUE_RP: i64 = 10_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoQuery {
    service: Option<String>,
    ac_type: Option<String>,
    units: Option<i32>,
    slot: Option<String>,
    district_code: Option<String>,
    extra: Option<String>,
}

#[derive(Serialize)]
struct ExchangeRate {
    points: i64,
    value: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoList {
    best_id: Option<Uuid>,
    items: Vec<PromoView>,
    floor: i64,
    points_max_per_order: i64,
    exchange: ExchangeRate,
}

pub async fn list_promos(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppQuery(query): AppQuery<PromoQuery>,
) -> AppResult<Json<PromoList>> {
    let pool = state.pool();
    let account = load_promo_account(pool, account_id).await?;
    let mut draft = None;
    if let (Some(service), Some(variant), Some(units)) = (query.service, query.ac_type, query.units)
    {
        let main = CartLine {
            service,
            variant,
            units,
        };
        let extras = parse_extras(query.extra.as_deref().unwrap_or_default())?;
        let (quote, services) = quote_visit(pool, &main, &extras).await?;
        let service = services
            .get(&quote.main.service)
            .ok_or_else(|| AppError::Internal("Layanan hilang setelah dihitung.".to_owned()))?;
        let slot = match query.slot {
            Some(slot) => VisitSlot::parse(&slot)?,
            None => VisitSlot::Asap,
        };
        let district = query.district_code.as_deref();
        draft = Some(promo_draft(pool, &quote, service, slot, district, false).await?);
    }
    let items = promos::list_promos(pool, &account, draft.as_ref(), Utc::now()).await?;
    Ok(Json(PromoList {
        best_id: promos::best_of(&items),
        items,
        floor: 0,
        points_max_per_order: POINTS_MAX_PER_ORDER,
        exchange: ExchangeRate {
            points: EXCHANGE_POINTS,
            value: EXCHANGE_VALUE_RP,
        },
    }))
}

#[derive(Deserialize)]
pub struct CodeBody {
    code: String,
}

pub async fn claim_promo(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<CodeBody>,
) -> AppResult<Json<PromoView>> {
    let promo = promos::claim_promo(state.pool(), account_id, &body.code).await?;
    Ok(Json(promo))
}

pub async fn summary(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<RewardsSummary>> {
    let summary = rewards::summary(state.pool(), account_id, Utc::now()).await?;
    Ok(Json(summary))
}

pub async fn check_in(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<RewardsSummary>> {
    let summary = rewards::check_in(state.pool(), account_id, Utc::now()).await?;
    Ok(Json(summary))
}

pub async fn history(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<PointsHistory>> {
    Ok(Json(rewards::history(state.pool(), account_id).await?))
}

pub async fn exchange(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<Exchanged>> {
    let exchanged = rewards::exchange(state.pool(), account_id, Utc::now()).await?;
    Ok(Json(exchanged))
}

pub async fn referral(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<Referral>> {
    Ok(Json(rewards::referral(state.pool(), account_id).await?))
}

pub async fn claim_referral(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<CodeBody>,
) -> AppResult<Json<Referral>> {
    let referral = rewards::claim_referral(state.pool(), account_id, &body.code).await?;
    Ok(Json(referral))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlusView {
    enabled: bool,
    active: bool,
    active_until: Option<String>,
    price: i64,
    fee_discount: i64,
    min_subtotal: i64,
    monthly_cap: i64,
    used_discounts: i64,
    remaining_discounts: i64,
    benefits: [&'static str; 3],
    can_renew: bool,
}

/// Belum dijual; aplikasi menyembunyikan tombolnya saat `enabled` bernilai `false`.
pub async fn plus(_: Customer) -> Json<PlusView> {
    Json(PlusView {
        enabled: false,
        active: false,
        active_until: None,
        price: 14_900,
        fee_discount: 10_000,
        min_subtotal: 100_000,
        monthly_cap: 2,
        used_discounts: 0,
        remaining_discounts: 2,
        benefits: [
            "Potongan Rp10.000 hingga 2× pesanan/30 hari untuk jasa mulai Rp100.000",
            "Pesanan ditawarkan lebih dulu ke partner bermutu tinggi",
            "Berlaku 30 hari, perpanjang sendiri tanpa tagihan otomatis",
        ],
        can_renew: true,
    })
}

pub async fn subscribe_plus(_: Customer) -> AppError {
    AppError::Coded {
        status: StatusCode::CONFLICT,
        code: "PLUS_UNAVAILABLE",
        message: "Mintol Plus belum bisa dibayar dari DOKU Wallet.".to_owned(),
    }
}
