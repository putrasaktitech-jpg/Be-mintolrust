//! Memesan dan mengurus pesanan dari aplikasi pelanggan.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use catalog_pricing::{
    CartLine, FeePart, PricedLine, fee_breakdown, find_services,
    promos::{PromoChoice, claim_promo},
    rewards::reward_rating,
};
use chrono::{DateTime, NaiveDate, Utc};
use identity::addresses::{LocationChange, NewAddress, remember_address};
use orders_dispatch::{
    VisitSlot,
    customer::{self, OrderGroup, find_customer_order},
    discounts::DiscountChoice,
    dispatch::{category_of, need_of},
    intake::IntakeAnswer,
    placement::{
        PlaceOrder, PlacedDestination, PlacedLine, ensure_visit_available, place_order, quote_visit,
    },
    pool::{VisitOptions, list_visit_options},
    repo::OrderRow,
    state_machine::preview_cancel_fee,
};
use partner::PartnerNeed;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult, LatLng};
use uuid::Uuid;

use super::{
    AppApi, AppJson, AppQuery, Customer,
    addresses::{ADDRESS_LABELS, note, text},
    order_view::{CancellationView, CustomerOrderView, OrderBook},
};

const NOTES_MAX: usize = 300;
const RATING_TAGS: [&str; 6] = [
    "Rapi dan bersih",
    "Tepat waktu",
    "Ramah",
    "Jelaskan masalah",
    "Harga jujur",
    "Bawa alat lengkap",
];
const PAYMENT_METHODS: [&str; 3] = ["WALLET", "CARD", "QRIS"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteQuery {
    service: String,
    ac_type: String,
    units: i32,
    /// `jasa:VARIAN:jumlah,...`
    extra: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteView {
    service: String,
    ac_type: String,
    units: i32,
    price_per_unit: i64,
    subtotal: i64,
    app_fee: i64,
    fee_breakdown: Vec<FeePart>,
    plus_discount: i64,
    partner_commission: i64,
    total: i64,
    items: Vec<PricedLine>,
}

pub async fn quote(
    State(state): State<AppApi>,
    _: Customer,
    AppQuery(query): AppQuery<QuoteQuery>,
) -> AppResult<Json<QuoteView>> {
    let main = CartLine {
        service: query.service,
        variant: query.ac_type,
        units: query.units,
    };
    let extras = parse_extras(query.extra.as_deref().unwrap_or_default())?;
    let (quote, _) = quote_visit(state.pool(), &main, &extras).await?;
    let money = &quote.breakdown;
    Ok(Json(QuoteView {
        fee_breakdown: fee_breakdown(money.app_fee.as_i64(), quote.has_warranty),
        subtotal: money.subtotal.as_i64(),
        app_fee: money.app_fee.as_i64(),
        plus_discount: 0,
        partner_commission: money.partner_commission.as_i64(),
        total: money.locked_total.as_i64(),
        service: quote.main.service,
        ac_type: quote.main.variant,
        units: quote.main.units,
        price_per_unit: quote.main.price_per_unit,
        items: quote.items,
    }))
}

pub(super) fn parse_extras(raw: &str) -> AppResult<Vec<CartLine>> {
    raw.split(',')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut fields = part.split(':');
            match (fields.next(), fields.next(), fields.next(), fields.next()) {
                (Some(service), Some(variant), Some(units), None) => units
                    .parse()
                    .map(|units| CartLine {
                        service: service.to_owned(),
                        variant: variant.to_owned(),
                        units,
                    })
                    .map_err(|_| invalid("Jasa tambahan tidak valid.")),
                _ => Err(invalid("Jasa tambahan tidak valid.")),
            }
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisitOptionsQuery {
    service: String,
    ac_type: String,
    district_code: String,
    lat: Option<f64>,
    lng: Option<f64>,
    partner_gender: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AsapView {
    eta_minutes: i64,
}

#[derive(Serialize)]
struct SlotView {
    slot: &'static str,
    window: String,
    available: bool,
}

#[derive(Serialize)]
struct DayView {
    date: NaiveDate,
    slots: Vec<SlotView>,
}

#[derive(Serialize)]
pub struct VisitOptionsView {
    asap: Option<AsapView>,
    days: Vec<DayView>,
}

impl From<VisitOptions> for VisitOptionsView {
    fn from(options: VisitOptions) -> Self {
        Self {
            asap: options
                .asap_eta_minutes
                .map(|eta_minutes| AsapView { eta_minutes }),
            days: options
                .days
                .into_iter()
                .map(|day| DayView {
                    date: day.date,
                    slots: day
                        .slots
                        .into_iter()
                        .map(|s| SlotView {
                            slot: s.slot.as_str(),
                            window: s.slot.window(),
                            available: s.is_available,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

pub async fn visit_options(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppQuery(query): AppQuery<VisitOptionsQuery>,
) -> AppResult<Json<VisitOptionsView>> {
    super::require_district(&query.district_code)?;
    let category = category_of(state.pool(), &query.service).await?;
    let gender = parse_gender(query.partner_gender.as_deref())?;
    let need = PartnerNeed {
        category: &category,
        service: &query.service,
        variant: &query.ac_type,
        district_code: &query.district_code,
        location: query
            .lat
            .zip(query.lng)
            .map(|(lat, lng)| LatLng { lat, lng }),
        gender: gender.as_deref(),
        customer_id: account_id,
    };
    let options = list_visit_options(state.pool(), &need, None, Utc::now()).await?;
    Ok(Json(options.into()))
}

pub async fn order_visit_options(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<VisitOptionsView>> {
    let order = find_customer_order(state.pool(), account_id, id).await?;
    let category = category_of(state.pool(), &order.service_code).await?;
    let need = need_of(&order, &category);
    let options = list_visit_options(state.pool(), &need, Some(id), Utc::now()).await?;
    Ok(Json(options.into()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DistrictQuery {
    pub district_code: Option<String>,
}

#[derive(Serialize)]
struct SlotHintView {
    slot: &'static str,
    level: &'static str,
    quiet: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotHintsView {
    active_mitra: i64,
    slots: Vec<SlotHintView>,
}

pub async fn slot_hints(
    State(state): State<AppApi>,
    _: Customer,
    AppQuery(query): AppQuery<DistrictQuery>,
) -> AppResult<Json<SlotHintsView>> {
    let code = query.district_code.unwrap_or_default();
    super::require_district(&code)?;
    let (_, active) = partner::count_district_partners(state.pool(), &code).await?;
    let assigned = customer::count_assigned_by_slot(state.pool(), &code).await?;
    Ok(Json(SlotHintsView {
        active_mitra: active,
        slots: customer::slot_hints(active, &assigned)
            .into_iter()
            .map(|h| SlotHintView {
                slot: h.slot.as_str(),
                level: h.level,
                quiet: h.is_quiet,
            })
            .collect(),
    }))
}

#[derive(Deserialize)]
struct VisitBody {
    date: NaiveDate,
    slot: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LineBody {
    service: String,
    ac_type: String,
    units: i32,
    #[serde(default)]
    intake: Vec<IntakeAnswer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DestinationBody {
    address_line: String,
    address_note: Option<String>,
    district_code: String,
    location: Option<LatLng>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewOrderBody {
    #[serde(flatten)]
    main: LineBody,
    #[serde(default)]
    items: Vec<LineBody>,
    address_label: Option<String>,
    contact_name: String,
    address_line: String,
    address_note: Option<String>,
    access_note: Option<String>,
    district_code: String,
    location: Option<LatLng>,
    notes: Option<String>,
    visit: Option<VisitBody>,
    preferred_mitra_id: Option<Uuid>,
    partner_gender: Option<String>,
    destination: Option<DestinationBody>,
    payment_method: Option<String>,
    pay_with_wallet: Option<bool>,
    promo_id: Option<Uuid>,
    promo_code: Option<String>,
    promo_auto: Option<bool>,
    group_code: Option<String>,
    use_points: Option<bool>,
}

impl NewOrderBody {
    fn into_order(self) -> AppResult<PlaceOrder> {
        // Ditolak, bukan diabaikan: harga yang ditagih harus sama dengan yang dilihat pelanggan.
        if self.group_code.is_some() {
            return Err(AppError::Conflict(
                "Servis bareng belum dibuka. Pesan seperti biasa dulu, ya.".to_owned(),
            ));
        }
        if let Some(method) = &self.payment_method
            && !PAYMENT_METHODS.contains(&method.as_str())
        {
            return Err(invalid("Cara bayar tidak dikenal."));
        }
        let destination = self
            .destination
            .map(|d| {
                Ok::<_, AppError>(PlacedDestination {
                    address_line: address_text(d.address_line)?,
                    address_note: optional_note(d.address_note)?,
                    district_code: d.district_code,
                    location: d.location,
                })
            })
            .transpose()?;
        Ok(PlaceOrder {
            main: placed_line(self.main),
            items: self.items.into_iter().map(placed_line).collect(),
            contact_name: required(self.contact_name, 2, 60, "Nama penerima 2–60 karakter.")?,
            address_line: address_text(self.address_line)?,
            address_note: optional_note(self.address_note)?,
            access_note: optional_note(self.access_note)?,
            district_code: self.district_code,
            location: self.location,
            notes: text(self.notes, 0, NOTES_MAX, "Catatan maksimal 300 karakter.")?
                .filter(|v| !v.is_empty()),
            visit: self.visit.map(|v| parse_visit(&v)).transpose()?,
            preferred_mitra_id: self.preferred_mitra_id,
            partner_gender: parse_gender(self.partner_gender.as_deref())?,
            destination,
            payment_method: self.payment_method,
            from_plan: false,
            discount: DiscountChoice {
                promo: PromoChoice {
                    promo_id: self.promo_id,
                    is_auto: self.promo_auto == Some(true),
                },
                use_points: self.use_points == Some(true),
            },
        })
    }
}

fn placed_line(body: LineBody) -> PlacedLine {
    PlacedLine {
        line: CartLine {
            service: body.service,
            variant: body.ac_type,
            units: body.units,
        },
        intake: body.intake,
    }
}

fn parse_visit(visit: &VisitBody) -> AppResult<(NaiveDate, VisitSlot)> {
    match VisitSlot::parse(&visit.slot)? {
        VisitSlot::Asap => Err(invalid("Jam kunjungan tidak dikenal.")),
        slot => Ok((visit.date, slot)),
    }
}

pub fn parse_gender(gender: Option<&str>) -> AppResult<Option<String>> {
    match gender {
        None => Ok(None),
        Some("LAKI_LAKI") => Ok(Some("L".to_owned())),
        Some("PEREMPUAN") => Ok(Some("P".to_owned())),
        Some(_) => Err(invalid("Pilihan partner tidak dikenal.")),
    }
}

fn address_text(value: String) -> AppResult<String> {
    required(value, 5, 200, "Alamat 5–200 karakter.")
}

fn optional_note(value: Option<String>) -> AppResult<Option<String>> {
    Ok(note(Some(value))?.filter(|v| !v.is_empty()))
}

pub fn required(value: String, min: usize, max: usize, message: &str) -> AppResult<String> {
    text(Some(value), min, max, message)?.ok_or_else(|| invalid(message))
}

pub async fn create(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<NewOrderBody>,
) -> AppResult<(StatusCode, Json<CustomerOrderView>)> {
    let wants_wallet = body.pay_with_wallet == Some(true);
    let label = body
        .address_label
        .clone()
        .unwrap_or_else(|| "Rumah".to_owned());
    if !ADDRESS_LABELS.contains(&label.as_str()) {
        return Err(invalid("Label alamat tidak dikenal."));
    }
    let promo_code = body.promo_code.clone();
    let mut input = body.into_order()?;
    if let Some(code) = promo_code {
        let claimed = claim_promo(state.pool(), account_id, &code).await?;
        input.discount.promo.promo_id = Some(claimed.id);
    }
    if wants_wallet {
        // Diperiksa sebelum memesan, supaya saldo kurang tidak meninggalkan pesanan.
        let lines: Vec<CartLine> = input.items.iter().map(|i| i.line.clone()).collect();
        let (quote, _) = quote_visit(state.pool(), &input.main.line, &lines).await?;
        state
            .wallet()?
            .ensure_balance(account_id, quote.breakdown.locked_total.as_i64())
            .await?;
    }
    let order = place_order(state.pool(), account_id, &input).await?;

    // Pesanan sudah jadi. Yang di bawah ini pelengkap, jadi kegagalannya tidak boleh membuat
    // pelanggan mengira pesanannya gagal lalu memesan lagi.
    if wants_wallet
        && let Err(err) = state
            .wallet()?
            .choose_for_order(account_id, order.id, true)
            .await
    {
        tracing::warn!(order_id = %order.id, error = %err, "pilihan DOKU Wallet gagal disimpan");
    }
    if let Err(err) = remember_customer(&state, account_id, label, &input).await {
        tracing::warn!(order_id = %order.id, error = %err, "alamat pesanan gagal disimpan");
    }
    let Json(view) = show(&state, account_id, order.id).await?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn remember_customer(
    state: &AppApi,
    account_id: Uuid,
    label: String,
    order: &PlaceOrder,
) -> AppResult<()> {
    remember_address(
        state.pool(),
        account_id,
        &NewAddress {
            label,
            contact_name: order.contact_name.clone(),
            address_line: order.address_line.clone(),
            address_note: order.address_note.clone().unwrap_or_default(),
            access_note: order.access_note.clone().unwrap_or_default(),
            district_code: order.district_code.clone(),
            location: order
                .location
                .map_or(LocationChange::Keep, LocationChange::Set),
            is_default: false,
        },
    )
    .await?;
    if state.identity.get_me(account_id).await?.name.is_empty() {
        state
            .identity
            .update_me(account_id, &order.contact_name)
            .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct ListQuery {
    group: Option<String>,
    before: Option<DateTime<Utc>>,
}

pub async fn list(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppQuery(query): AppQuery<ListQuery>,
) -> AppResult<Json<Vec<CustomerOrderView>>> {
    let group = match query.group.as_deref() {
        None => None,
        Some("aktif") => Some(OrderGroup::Active),
        Some("selesai") => Some(OrderGroup::Completed),
        Some("batal") => Some(OrderGroup::Cancelled),
        Some(_) => return Err(invalid("Kelompok pesanan tidak dikenal.")),
    };
    let rows = customer::list_orders(state.pool(), account_id, group, query.before).await?;
    let book = OrderBook::load(&state, rows).await?;
    Ok(Json(
        book.orders
            .iter()
            .map(|details| book.customer_view(&state, details))
            .collect(),
    ))
}

pub async fn get(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<CustomerOrderView>> {
    show(&state, account_id, id).await
}

/// Pesanan lengkap milik pelanggan; dibalas juga setelah setiap perubahan.
pub async fn show(
    state: &AppApi,
    account_id: Uuid,
    order_id: Uuid,
) -> AppResult<Json<CustomerOrderView>> {
    let order = find_customer_order(state.pool(), account_id, order_id).await?;
    let has_waiver = customer::is_cancel_waiver_available(state.pool(), account_id).await?;
    let cancellation =
        preview_cancel_fee(&order, has_waiver, Utc::now())?.map(|fee| CancellationView {
            amount: fee.amount_rp,
            reason: fee.reason,
        });
    let book = OrderBook::load(state, vec![order]).await?;
    let details = book
        .orders
        .first()
        .ok_or_else(|| AppError::Internal("Pesanan hilang saat disusun.".to_owned()))?;
    let mut view = book.customer_view(state, details);
    view.cancellation = cancellation;
    Ok(Json(view))
}

#[derive(Deserialize)]
pub struct ReasonBody {
    reason: String,
}

pub async fn cancel(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ReasonBody>,
) -> AppResult<Json<CustomerOrderView>> {
    let reason = required(
        body.reason,
        3,
        NOTES_MAX,
        "Tulis alasannya, 3–300 karakter.",
    )?;
    find_customer_order(state.pool(), account_id, id).await?;
    state
        .orders
        .cancel_customer_order(account_id, id, Some(&reason))
        .await?;
    show(&state, account_id, id).await
}

pub async fn confirm_done(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<CustomerOrderView>> {
    customer::confirm_done(state.pool(), account_id, id).await?;
    show(&state, account_id, id).await
}

pub async fn approve_extra(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path((id, extra_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<CustomerOrderView>> {
    find_customer_order(state.pool(), account_id, id).await?;
    state
        .orders
        .approve_customer_extra(account_id, id, extra_id)
        .await?;
    show(&state, account_id, id).await
}

pub async fn decline_extra(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path((id, extra_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<CustomerOrderView>> {
    find_customer_order(state.pool(), account_id, id).await?;
    state
        .orders
        .decline_customer_extra(account_id, id, extra_id)
        .await?;
    show(&state, account_id, id).await
}

#[derive(Deserialize)]
pub struct RescheduleBody {
    #[serde(flatten)]
    visit: VisitBody,
}

pub async fn reschedule(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<RescheduleBody>,
) -> AppResult<Json<CustomerOrderView>> {
    let (date, slot) = parse_visit(&body.visit)?;
    let order = find_customer_order(state.pool(), account_id, id).await?;
    ensure_new_slot_free(&state, &order, date, slot).await?;
    orders_dispatch::service::move_visit(state.pool(), &order, date, slot).await?;
    show(&state, account_id, id).await
}

async fn ensure_new_slot_free(
    state: &AppApi,
    order: &OrderRow,
    date: NaiveDate,
    slot: VisitSlot,
) -> AppResult<()> {
    // Jadwal yang memang tidak bisa diubah ditolak `move_visit` dengan alasan yang lebih tepat.
    if !matches!(order.status.as_str(), "SEARCHING" | "ASSIGNED") || order.rescheduled_at.is_some()
    {
        return Ok(());
    }
    orders_dispatch::schedule::ensure_visit_bookable(date, slot, &order.district_code, Utc::now())?;
    let category = category_of(state.pool(), &order.service_code).await?;
    let need = need_of(order, &category);
    ensure_visit_available(state.pool(), &need, Some(order.id), date, slot).await
}

#[derive(Default, Deserialize)]
struct RatingCategories {
    kebersihan: Option<i32>,
    ketepatan: Option<i32>,
    komunikasi: Option<i32>,
    harga: Option<i32>,
}

#[derive(Deserialize)]
pub struct RatingBody {
    stars: i32,
    #[serde(default)]
    categories: RatingCategories,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    tip: i64,
    comment: Option<String>,
}

pub async fn rate(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<RatingBody>,
) -> AppResult<Json<CustomerOrderView>> {
    find_customer_order(state.pool(), account_id, id).await?;
    if body.tags.iter().any(|t| !RATING_TAGS.contains(&t.as_str())) {
        return Err(invalid("Pilihan penilaian tidak dikenal."));
    }
    let comment = text(
        body.comment,
        0,
        NOTES_MAX,
        "Komentar maksimal 300 karakter.",
    )?;
    if body.tip > 0 {
        return Err(AppError::Coded {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "TIP_UNAVAILABLE",
            message: "Tip di aplikasi belum tersedia. Kirim penilaian tanpa tip.".to_owned(),
        });
    }
    let mut tags = body.tags;
    tags.sort();
    tags.dedup();
    let score = |value: Option<i32>| value.unwrap_or(body.stars);
    state
        .orders
        .submit_rating(
            account_id,
            id,
            body.stars,
            score(body.categories.kebersihan),
            score(body.categories.ketepatan),
            score(body.categories.komunikasi),
            score(body.categories.harga),
            &tags,
            comment.as_deref().unwrap_or_default(),
        )
        .await?;
    reward_rating(state.pool(), account_id, id, Utc::now()).await?;
    show(&state, account_id, id).await
}

#[derive(Deserialize)]
struct Answer {
    id: String,
    yes: bool,
}

#[derive(Deserialize)]
pub struct ResultCheckBody {
    answers: Vec<Answer>,
}

pub async fn result_check(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ResultCheckBody>,
) -> AppResult<Json<CustomerOrderView>> {
    let order = find_customer_order(state.pool(), account_id, id).await?;
    let is_about_people = find_services(state.pool(), std::slice::from_ref(&order.service_code))
        .await?
        .get(&order.service_code)
        .is_some_and(|s| !s.needs_photos);
    let answers: HashMap<String, bool> = body.answers.into_iter().map(|a| (a.id, a.yes)).collect();
    customer::submit_result_check(state.pool(), account_id, id, is_about_people, &answers).await?;
    show(&state, account_id, id).await
}

pub fn invalid(message: &str) -> AppError {
    AppError::Validation(message.to_owned())
}
