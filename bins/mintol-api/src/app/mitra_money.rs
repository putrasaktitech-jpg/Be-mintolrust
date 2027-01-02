//! Beranda, saldo, dan tarik saldo di aplikasi mitra.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use catalog_pricing::{calculator::PARTNER_COMMISSION_BPS, find_services, wilayah::find_district};
use chrono::{DateTime, Utc};
use ledger_payments::{
    payouts::PARTNER_PAYOUT_FEE_RP, repo::PayoutItemRow, service::DEFAULT_MIN_PAYOUT_RP,
};
use orders_dispatch::partner_stats::{self, DayEarning, WeeklyQuest};
use partner::shift;
use serde::{Deserialize, Serialize};
use shared::{AppResult, Rupiah};
use uuid::Uuid;

use super::{AppApi, AppJson, Mitra, catalog::payout_channel_name, payment::pin_of};

#[derive(Serialize)]
pub struct Peak {
    window: String,
    area: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryView {
    selfie_valid_until: Option<DateTime<Utc>>,
    today_earnings: i64,
    today_completed: i64,
    acceptance_rate: Option<f64>,
    completion_rate: Option<f64>,
    rating: Option<f64>,
    rating_count: i64,
    today_rating: Option<f64>,
    peak: Option<Peak>,
    weekly_quest: WeeklyQuest,
}

pub async fn summary(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<SummaryView>> {
    let pool = state.pool();
    let now = Utc::now();
    let mitra = shift::require_mitra(pool, account_id).await?;
    let (day, week, used) = tokio::try_join!(
        partner_stats::partner_day(pool, mitra.id, &mitra.district_code, now),
        partner_stats::week_progress(pool, mitra.id, now),
        state.ledger.used_free_payouts(mitra.id, now),
    )?;
    let area = find_district(&mitra.district_code)?.map(|place| place.district.name);
    Ok(Json(SummaryView {
        selfie_valid_until: shift::selfie_valid_until(&mitra, now),
        today_earnings: day.earnings_rp,
        today_completed: day.completed,
        acceptance_rate: day.acceptance_rate,
        completion_rate: day.completion_rate,
        rating: day.rating,
        rating_count: day.rating_count,
        today_rating: day.today_rating,
        peak: day
            .peak_window
            .zip(area)
            .map(|(window, area)| Peak { window, area }),
        weekly_quest: week.quest(used, Rupiah(PARTNER_PAYOUT_FEE_RP), now),
    }))
}

#[derive(Serialize)]
pub struct Earning {
    amount: i64,
    jobs: i64,
}

#[derive(Serialize)]
pub struct Week {
    total: i64,
    jobs: i64,
    days: Vec<DayEarning>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaidJob {
    order_id: Uuid,
    code: String,
    service_name: String,
    units: i32,
    customer_name: String,
    amount: i64,
    tip: i64,
    paid_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletView {
    balance: i64,
    pending_payout: i64,
    /// Tidak ada pembayaran kartu di sini, jadi tidak ada yang ditahan karenanya.
    card_hold: i64,
    damage_hold: i64,
    paid_out: i64,
    min_payout: i64,
    payout_fee: i64,
    normal_payout_fee: i64,
    free_payouts_remaining: i64,
    held: i64,
    payout_available: bool,
    app_cut_percent: i64,
    today: Earning,
    week: Week,
    history: Vec<PaidJob>,
}

pub async fn wallet(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<WalletView>> {
    let pool = state.pool();
    let now = Utc::now();
    let mitra = shift::require_mitra(pool, account_id).await?;
    let (balance, progress, used, held, days, paid) = tokio::try_join!(
        state.ledger.partner_balance(mitra.id),
        partner_stats::week_progress(pool, mitra.id, now),
        state.ledger.used_free_payouts(mitra.id, now),
        partner_stats::unpaid_wages(pool, mitra.id),
        partner_stats::last_seven_days(pool, mitra.id, now),
        partner_stats::list_paid_jobs(pool, mitra.id),
    )?;
    let codes: Vec<String> = paid.iter().map(|job| job.service_code.clone()).collect();
    let services = find_services(pool, &codes).await?;
    let free_payouts_remaining = progress.free_payouts_remaining(used);
    Ok(Json(WalletView {
        balance: balance.available_rp,
        pending_payout: balance.pending_rp,
        card_hold: 0,
        damage_hold: balance.damage_hold_rp,
        paid_out: balance.paid_out_rp,
        min_payout: DEFAULT_MIN_PAYOUT_RP,
        payout_fee: if free_payouts_remaining > 0 {
            0
        } else {
            PARTNER_PAYOUT_FEE_RP
        },
        normal_payout_fee: PARTNER_PAYOUT_FEE_RP,
        free_payouts_remaining,
        held,
        payout_available: state.ledger.payout_enabled(),
        app_cut_percent: PARTNER_COMMISSION_BPS / 100,
        today: Earning {
            amount: days.last().map_or(0, |d| d.amount),
            jobs: days.last().map_or(0, |d| d.jobs),
        },
        week: Week {
            total: days.iter().map(|d| d.amount).sum(),
            jobs: days.iter().map(|d| d.jobs).sum(),
            days,
        },
        history: paid
            .into_iter()
            .map(|job| PaidJob {
                order_id: job.id,
                code: job.code,
                service_name: services
                    .get(&job.service_code)
                    .map_or(job.service_code, |s| s.name.clone()),
                units: job.units,
                customer_name: job.contact_name,
                amount: job.amount_rp,
                tip: job.tip_rp,
                paid_at: job.paid_at,
            })
            .collect(),
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayoutView {
    id: Uuid,
    amount: i64,
    fee: i64,
    net_amount: i64,
    free_by_quest: bool,
    /// Aplikasi hanya mengenal REQUESTED, PAID, dan REJECTED.
    status: &'static str,
    sending: bool,
    channel_name: String,
    account_number: String,
    account_holder: String,
    transfer_ref: Option<String>,
    admin_note: Option<String>,
    created_at: DateTime<Utc>,
    processed_at: Option<DateTime<Utc>>,
}

fn payout_view(item: PayoutItemRow, holder: &str) -> PayoutView {
    let status = match item.status.as_str() {
        "SETTLED" => "PAID",
        "FAILED" => "REJECTED",
        _ => "REQUESTED",
    };
    PayoutView {
        id: item.id,
        amount: item.amount_rp,
        fee: item.admin_fee_rp,
        net_amount: item.net_rp(),
        free_by_quest: item.is_quest_reward,
        status,
        sending: item.status == "SENT",
        channel_name: payout_channel_name(&item.bank_code),
        account_number: item.account_number_masked,
        account_holder: holder.to_owned(),
        transfer_ref: item.doku_ref,
        // Catatan selama masih diproses ditujukan untuk tim, bukan mitra.
        admin_note: item.failure_reason.filter(|_| status == "REJECTED"),
        created_at: item.created_at,
        processed_at: (status != "REQUESTED").then_some(item.updated_at),
    }
}

/// Nama pemilik rekening yang sekarang; item pencairan hanya menyimpan nomornya.
async fn holder_name(state: &AppApi, mitra_id: Uuid) -> AppResult<String> {
    let bank = partner::repo::find_active_bank_account(state.pool(), mitra_id).await?;
    Ok(bank.map_or_else(String::new, |b| b.holder_name))
}

pub async fn payouts(
    State(state): State<AppApi>,
    mitra: Mitra,
) -> AppResult<Json<Vec<PayoutView>>> {
    let mitra_id = mitra.id(&state).await?;
    let holder = holder_name(&state, mitra_id).await?;
    let items = state.ledger.list_partner_payouts(mitra_id).await?;
    Ok(Json(
        items
            .into_iter()
            .map(|item| payout_view(item, &holder))
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct PayoutBody {
    amount: i64,
}

pub async fn request_payout(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    headers: HeaderMap,
    AppJson(body): AppJson<PayoutBody>,
) -> AppResult<(StatusCode, Json<PayoutView>)> {
    let mitra = shift::require_active_mitra(state.pool(), account_id).await?;
    state
        .identity
        .verify_pin_login(account_id, pin_of(&headers))
        .await?;
    let item = state
        .ledger
        .request_payout(mitra.id, body.amount, Utc::now())
        .await?;
    let holder = holder_name(&state, mitra.id).await?;
    Ok((StatusCode::CREATED, Json(payout_view(item, &holder))))
}

pub async fn cancel_payout(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
) -> AppResult<Json<PayoutView>> {
    let mitra_id = mitra.id(&state).await?;
    let item = state.ledger.cancel_payout(mitra_id, id).await?;
    let holder = holder_name(&state, mitra_id).await?;
    Ok(Json(payout_view(item, &holder)))
}
