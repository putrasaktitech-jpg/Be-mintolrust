//! Setelah pekerjaan: garansi, laporan kerusakan, dan laporan "yang datang orang lain".

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, NaiveDate, Utc};
use orders_dispatch::{
    VisitSlot, damage,
    details::WarrantyClaimRow,
    find_order_by_id, impostor,
    repo::find_orders,
    warranty::{self, NewClaim},
};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

use super::{
    AppApi, AppJson, Customer, Mitra,
    addresses::text,
    order_view::{ClaimView, DamageView, FileView, OrderBook, claim_view, damage_view, file_view},
    orders::required,
};

const REASON_MAX: usize = 300;
const REASON_HINT: &str = "Tulis alasannya, 5–300 karakter.";

async fn show_claim(state: &AppApi, claim: &WarrantyClaimRow) -> AppResult<Json<ClaimView>> {
    let order = find_order_by_id(state.pool(), claim.order_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Pesanan tidak ditemukan.".to_owned()))?;
    Ok(Json(claim_view(claim, &order.district_code)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimBody {
    description: String,
    #[serde(default)]
    photo_upload_ids: Vec<Uuid>,
    #[serde(default)]
    preferred_slots: Vec<String>,
}

pub async fn claim(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ClaimBody>,
) -> AppResult<(StatusCode, Json<ClaimView>)> {
    let preferred_slots = body
        .preferred_slots
        .iter()
        .map(|slot| VisitSlot::parse(slot))
        .collect::<AppResult<_>>()?;
    let input = NewClaim {
        description: body.description,
        photo_ids: body.photo_upload_ids,
        preferred_slots,
    };
    let claim = warranty::submit_claim(state.pool(), account_id, id, &input).await?;
    Ok((StatusCode::CREATED, show_claim(&state, &claim).await?))
}

pub async fn confirm(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ClaimView>> {
    let claim = warranty::confirm_claim(state.pool(), account_id, id).await?;
    show_claim(&state, &claim).await
}

#[derive(Deserialize)]
pub struct ReasonBody {
    reason: String,
}

pub async fn escalate(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ReasonBody>,
) -> AppResult<Json<ClaimView>> {
    let reason = required(body.reason, 5, REASON_MAX, REASON_HINT)?;
    let claim = warranty::escalate_as_customer(state.pool(), account_id, id, &reason).await?;
    show_claim(&state, &claim).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaimOrder {
    id: Uuid,
    code: String,
    service_name: String,
    units: i32,
    contact_name: String,
    customer_phone: Option<String>,
    address_line: String,
    address_note: Option<String>,
    area_label: String,
    paid_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct MitraClaimView {
    #[serde(flatten)]
    claim: ClaimView,
    photos: Vec<FileView>,
    order: ClaimOrder,
}

pub async fn mitra_claims(
    State(state): State<AppApi>,
    mitra: Mitra,
) -> AppResult<Json<Vec<MitraClaimView>>> {
    let mitra_id = mitra.id(&state).await?;
    let claims = warranty::list_partner_claims(state.pool(), mitra_id).await?;
    let ids: Vec<Uuid> = claims.iter().map(|c| c.order_id).collect();
    let orders = find_orders(state.pool(), &ids).await?;
    let book = OrderBook::load(&state, orders.clone()).await?;
    let orders: HashMap<Uuid, _> = orders.into_iter().map(|o| (o.id, o)).collect();
    let views = claims.iter().filter_map(|claim| {
        let order = orders.get(&claim.order_id)?;
        Some(MitraClaimView {
            claim: claim_view(claim, &order.district_code),
            photos: claim
                .photo_media_ids
                .iter()
                .map(|id| file_view(&state, *id))
                .collect(),
            order: ClaimOrder {
                id: order.id,
                code: order.code.clone(),
                service_name: book.service_name(&order.service_code),
                units: order.units,
                contact_name: order.contact_name.clone(),
                customer_phone: book.customer_phone(order),
                address_line: order.address_line.clone(),
                address_note: order.address_note.clone(),
                area_label: order.area_label.clone(),
                paid_at: order.paid_at,
            },
        })
    });
    Ok(Json(views.collect()))
}

#[derive(Deserialize)]
pub struct VisitBody {
    date: NaiveDate,
    slot: String,
}

pub async fn schedule(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<VisitBody>,
) -> AppResult<Json<ClaimView>> {
    let mitra_id = mitra.id(&state).await?;
    let slot = VisitSlot::parse(&body.slot)?;
    let claim = warranty::schedule_claim(state.pool(), mitra_id, id, body.date, slot).await?;
    show_claim(&state, &claim).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveBody {
    note: String,
    photo_upload_ids: Vec<Uuid>,
}

pub async fn resolve(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ResolveBody>,
) -> AppResult<Json<ClaimView>> {
    let hint = "Tulis yang kamu perbaiki, 3–300 karakter.";
    let note = required(body.note, 3, REASON_MAX, hint)?;
    let mitra_id = mitra.id(&state).await?;
    let photos = &body.photo_upload_ids;
    let claim = warranty::resolve_claim(state.pool(), mitra.0, mitra_id, id, &note, photos).await?;
    show_claim(&state, &claim).await
}

pub async fn mitra_escalate(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ReasonBody>,
) -> AppResult<Json<ClaimView>> {
    let reason = required(body.reason, 5, REASON_MAX, REASON_HINT)?;
    let mitra_id = mitra.id(&state).await?;
    let claim = warranty::escalate_as_partner(state.pool(), mitra_id, id, &reason).await?;
    show_claim(&state, &claim).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DamageBody {
    description: String,
    photo_upload_ids: Vec<Uuid>,
}

pub async fn report(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<DamageBody>,
) -> AppResult<(StatusCode, Json<DamageView>)> {
    let hint = "Ceritakan kerusakannya (10–500 karakter).";
    let description = required(body.description, 10, 500, hint)?;
    let photos = &body.photo_upload_ids;
    let report = damage::report_damage(state.pool(), account_id, id, &description, photos).await?;
    Ok((StatusCode::CREATED, Json(damage_view(&state, &report))))
}

pub async fn close_report(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<DamageView>> {
    let report = damage::close_damage(state.pool(), account_id, id).await?;
    Ok(Json(damage_view(&state, &report)))
}

#[derive(Deserialize)]
pub struct NoteBody {
    note: Option<String>,
}

const NOTE_HINT: &str = "Catatan maksimal 300 karakter.";

impl NoteBody {
    fn text(self) -> AppResult<Option<String>> {
        Ok(text(self.note, 0, REASON_MAX, NOTE_HINT)?.filter(|note| !note.is_empty()))
    }
}

pub async fn escalate_report(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<NoteBody>,
) -> AppResult<Json<DamageView>> {
    let note = body.text()?;
    let report = damage::escalate_damage(state.pool(), account_id, id, note.as_deref()).await?;
    Ok(Json(damage_view(&state, &report)))
}

#[derive(Deserialize)]
pub struct RespondBody {
    accept: bool,
    text: String,
}

pub async fn respond(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<RespondBody>,
) -> AppResult<Json<DamageView>> {
    let hint = "Tulis rencana atau alasan kamu (5–300 karakter).";
    let answer = required(body.text, 5, REASON_MAX, hint)?;
    let mitra_id = mitra.id(&state).await?;
    let report =
        damage::respond_to_damage(state.pool(), mitra_id, id, body.accept, &answer).await?;
    Ok(Json(damage_view(&state, &report)))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpostorView {
    order_id: Uuid,
    cancelled: bool,
    customer_fee: i64,
    payout_frozen: bool,
}

pub async fn report_impostor(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<NoteBody>,
) -> AppResult<Json<ImpostorView>> {
    let note = body.text()?;
    impostor::report_impostor(state.pool(), account_id, id, note.as_deref()).await?;
    Ok(Json(ImpostorView {
        order_id: id,
        cancelled: true,
        customer_fee: 0,
        payout_frozen: true,
    }))
}
