//! Mitra menerima tawaran dan mengerjakan pesanan dari aplikasinya.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use orders_dispatch::{
    groups::list_joint_stops,
    partner_jobs::{self, AbsenceProof, Advance, NewExtra, NewPhoto},
    partner_quality::refresh_quality,
    repo::{self, OrderRow},
};
use partner::shift;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult, LatLng};
use trust_ops::{MediaObjectRow, UploadPurpose, require_owned_upload};
use uuid::Uuid;

use super::{
    AppApi, AppJson, AppQuery, Mitra,
    addresses::text,
    order_view::{JobPaymentView, JobQrisView, MitraJobView, OfferView, OrderBook},
    orders::invalid,
    payment::method_name,
};

/// Jarak pada tawaran dihitung dari posisi mitra yang tidak lebih tua dari ini.
const OFFER_POSITION_HOURS: i32 = 3;
const NOTE_MAX: usize = 300;

/// `lat` dan `lng` opsional: HP yang belum menangkap GPS tetap boleh mengirim sisanya.
#[derive(Default, Deserialize)]
struct Position {
    lat: Option<f64>,
    lng: Option<f64>,
    #[serde(default)]
    mocked: bool,
}

impl Position {
    fn at(&self) -> Option<LatLng> {
        self.lat.zip(self.lng).map(|(lat, lng)| LatLng { lat, lng })
    }

    fn required(&self) -> AppResult<LatLng> {
        self.at()
            .ok_or_else(|| invalid("Titik lokasi tidak terbaca."))
    }
}

#[derive(Deserialize)]
pub struct OnlineBody {
    online: bool,
}

#[derive(Serialize)]
pub struct OnlineView {
    online: bool,
}

pub async fn set_online(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<OnlineBody>,
) -> AppResult<Json<OnlineView>> {
    if body.online {
        let mitra = shift::require_mitra(state.pool(), account_id).await?;
        refresh_quality(state.pool(), mitra.id).await?;
    }
    let mitra = shift::set_shift(state.pool(), account_id, body.online, None).await?;
    Ok(Json(OnlineView {
        online: mitra.is_online,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadBody {
    upload_id: Uuid,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfieView {
    selfie_valid_until: DateTime<Utc>,
}

pub async fn save_selfie(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<UploadBody>,
) -> AppResult<Json<SelfieView>> {
    let pool = state.pool();
    let mitra = shift::require_active_mitra(pool, account_id).await?;
    let photo = require_owned_upload(
        pool,
        account_id,
        body.upload_id,
        UploadPurpose::Selfie,
        None,
    )
    .await?;
    let selfie_valid_until = shift::save_selfie(pool, mitra.id, photo.id, &photo.r2_key).await?;
    Ok(Json(SelfieView { selfie_valid_until }))
}

#[derive(Deserialize)]
pub struct LocationBody {
    #[serde(flatten)]
    position: Position,
}

#[derive(Serialize)]
pub struct SavedView {
    saved: bool,
}

pub async fn save_location(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<LocationBody>,
) -> AppResult<Json<SavedView>> {
    let mitra = shift::require_active_mitra(state.pool(), account_id).await?;
    shift::save_position(state.pool(), mitra.id, body.position.required()?).await?;
    Ok(Json(SavedView { saved: true }))
}

pub async fn offers(State(state): State<AppApi>, mitra: Mitra) -> AppResult<Json<Vec<OfferView>>> {
    let pool = state.pool();
    let mitra_id = mitra.id(&state).await?;
    let offers = repo::list_pending_offers_for_mitra(pool, mitra_id).await?;
    let ids: Vec<Uuid> = offers.iter().map(|o| o.order_id).collect();
    let at = shift::last_position(pool, mitra_id, OFFER_POSITION_HOURS).await?;
    let book = OrderBook::load(&state, repo::find_orders(pool, &ids).await?).await?;
    let orders: HashMap<Uuid, &OrderRow> =
        book.orders.iter().map(|d| (d.order.id, &d.order)).collect();
    let mut views = Vec::with_capacity(offers.len());
    for offer in &offers {
        let Some(order) = orders.get(&offer.order_id) else {
            continue;
        };
        let mut stops = list_joint_stops(pool, order, mitra_id).await?;
        stops.push(order.id);
        views.push(book.offer_view(&state, offer, order, at, &stops)?);
    }
    Ok(Json(views))
}

pub async fn accept_offer(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MitraJobView>> {
    let job = state.orders.accept_mitra_offer(account_id, id).await?;
    show(&state, account_id, job.id).await
}

#[derive(Deserialize)]
pub struct DeclineBody {
    reason: Option<String>,
}

#[derive(Serialize)]
pub struct DeclinedView {
    declined: bool,
}

pub async fn decline_offer(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<DeclineBody>,
) -> AppResult<Json<DeclinedView>> {
    let reason = text(body.reason, 3, 120, "Tulis alasannya (3–120 karakter).")?;
    let mitra_id = mitra.id(&state).await?;
    let declined = partner_jobs::decline(state.pool(), mitra_id, id, reason.as_deref()).await?;
    Ok(Json(DeclinedView { declined }))
}

#[derive(Deserialize)]
pub struct JobsQuery {
    before: Option<DateTime<Utc>>,
}

pub async fn list(
    State(state): State<AppApi>,
    mitra: Mitra,
    AppQuery(query): AppQuery<JobsQuery>,
) -> AppResult<Json<Vec<MitraJobView>>> {
    let mitra_id = mitra.id(&state).await?;
    let jobs = partner_jobs::list_jobs(state.pool(), mitra_id, query.before).await?;
    let book = OrderBook::load(&state, jobs).await?;
    let views = book
        .orders
        .iter()
        .map(|details| book.mitra_view(&state, details))
        .collect::<AppResult<_>>()?;
    Ok(Json(views))
}

pub async fn get(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MitraJobView>> {
    show(&state, account_id, id).await
}

/// Pekerjaan lengkap dengan status bayarnya, seperti di layar detail.
async fn show(state: &AppApi, account_id: Uuid, order_id: Uuid) -> AppResult<Json<MitraJobView>> {
    let mitra_id = Mitra(account_id).id(state).await?;
    let job = partner_jobs::find_job(state.pool(), mitra_id, order_id).await?;
    let is_flagged = partner_jobs::has_flagged(state.pool(), mitra_id, order_id).await?;
    let payment = payment_view(state, &job).await?;
    let book = OrderBook::load(state, vec![job]).await?;
    let details = book
        .orders
        .first()
        .ok_or_else(|| AppError::Internal("Pekerjaan hilang saat disusun.".to_owned()))?;
    let mut view = book.mitra_view(state, details)?;
    view.customer_flagged = is_flagged;
    view.payment = payment;
    Ok(Json(view))
}

/// Mitra yang menunggu di lokasi melihat status bayar dan kode QRIS, tanpa nomor VA pelanggan.
async fn payment_view(state: &AppApi, order: &OrderRow) -> AppResult<Option<JobPaymentView>> {
    let is_paid = order.status == "COMPLETED";
    if !is_paid && order.status != "AWAITING_PAYMENT" {
        return Ok(None);
    }
    let latest = state.ledger.latest_invoice(order.id).await?;
    let open = latest
        .as_ref()
        .filter(|i| i.status == "PENDING" && i.expires_at > Utc::now());
    Ok(Some(JobPaymentView {
        state: match (is_paid, open) {
            (true, _) => "paid",
            (false, Some(_)) => "va_created",
            (false, None) => "not_opened",
        },
        bank_name: latest
            .as_ref()
            .filter(|_| is_paid || open.is_some())
            .map(|i| method_name(&i.method)),
        total: order.locked_total_rp,
        nudged_at: order.payment_nudged_at,
        payment_method: order.payment_method.clone(),
        simulated: false,
        qris: open
            .filter(|i| i.method == "QRIS" && !is_paid)
            .map(|i| JobQrisView {
                qr_string: i.qr_string.clone(),
                action_url: i.checkout_url.clone(),
                expires_at: i.expires_at,
                amount: i.amount_rp,
            }),
    }))
}

#[derive(Deserialize)]
pub struct AdvanceBody {
    to: String,
    code: Option<String>,
    #[serde(flatten)]
    position: Position,
}

pub async fn advance(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<AdvanceBody>,
) -> AppResult<Json<MitraJobView>> {
    let is_code = |code: &String| code.len() == 4 && code.bytes().all(|b| b.is_ascii_digit());
    if body.code.as_ref().is_some_and(|code| !is_code(code)) {
        return Err(invalid("Kode mulai kerja 4 angka."));
    }
    let mitra_id = mitra.id(&state).await?;
    let step = Advance {
        at: body.position.at(),
        is_mocked: body.position.mocked,
        to: body.to,
        code: body.code,
    };
    let job = partner_jobs::advance(state.pool(), mitra_id, id, &step).await?;
    let pays_by_qris = job.payment_method.as_deref() == Some("QRIS");
    if job.status == "AWAITING_PAYMENT" && pays_by_qris && job.wallet_status == "NONE" {
        // Pekerjaannya tetap selesai walau DOKU sedang tidak menjawab; tombol QRIS bisa diulang.
        if let Err(err) = create_qris(&state, &job).await {
            tracing::warn!(order_id = %id, error = %err, "kode QRIS belum bisa disiapkan");
        }
    }
    show(&state, mitra.0, id).await
}

async fn create_qris(state: &AppApi, job: &OrderRow) -> AppResult<()> {
    state
        .ledger
        .create_order_checkout(job.customer_id, job.id, Some("QRIS".to_owned()))
        .await?;
    Ok(())
}

pub async fn open_qris(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MitraJobView>> {
    let mitra_id = mitra.id(&state).await?;
    let job = partner_jobs::find_job(state.pool(), mitra_id, id).await?;
    if job.status != "AWAITING_PAYMENT" {
        return Err(AppError::Conflict(
            "Kode QRIS hanya tersedia saat pesanan menunggu pembayaran.".to_owned(),
        ));
    }
    create_qris(&state, &job).await?;
    show(&state, mitra.0, id).await
}

/// Tombol simulasi di aplikasi uji. Di sini lunas hanya karena kabar dari DOKU.
pub async fn simulate_paid(_: Mitra) -> AppError {
    AppError::Conflict("Simulasi hanya tersedia di lingkungan staging.".to_owned())
}

#[derive(Serialize)]
pub struct SharedView {
    shared: bool,
}

pub async fn share_location(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<LocationBody>,
) -> AppResult<Json<SharedView>> {
    let mitra_id = mitra.id(&state).await?;
    let at = body.position.required()?;
    partner_jobs::share_position(state.pool(), mitra_id, id, at, body.position.mocked).await?;
    Ok(Json(SharedView { shared: true }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoBody {
    upload_id: Uuid,
    kind: String,
    slot: Option<String>,
}

pub async fn add_photo(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<PhotoBody>,
) -> AppResult<Json<MitraJobView>> {
    let (is_before, purpose) = match body.kind.as_str() {
        "BEFORE" => (true, UploadPurpose::JobBefore),
        "AFTER" => (false, UploadPurpose::JobAfter),
        _ => return Err(invalid("Jenis foto bukti tidak dikenal.")),
    };
    let mitra_id = mitra.id(&state).await?;
    let file =
        require_owned_upload(state.pool(), mitra.0, body.upload_id, purpose, Some(id)).await?;
    let photo = NewPhoto {
        is_before,
        slot: body.slot.as_deref(),
        r2_key: &file.r2_key,
        media_id: Some(file.id),
    };
    partner_jobs::add_photo(state.pool(), mitra_id, id, photo).await?;
    show(&state, mitra.0, id).await
}

/// Foto pendukung dari lokasi; aplikasi mengambilnya sebagai foto sebelum atau sesudah.
async fn require_job_photo(
    state: &AppApi,
    account_id: Uuid,
    upload_id: Uuid,
    order_id: Uuid,
) -> AppResult<MediaObjectRow> {
    let before = UploadPurpose::JobBefore;
    let found =
        require_owned_upload(state.pool(), account_id, upload_id, before, Some(order_id)).await;
    if found.is_ok() {
        return found;
    }
    let after = UploadPurpose::JobAfter;
    require_owned_upload(state.pool(), account_id, upload_id, after, Some(order_id)).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraBody {
    description: String,
    amount: i64,
    photo_upload_id: Option<Uuid>,
}

pub async fn propose_extra(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ExtraBody>,
) -> AppResult<Json<MitraJobView>> {
    let mitra_id = mitra.id(&state).await?;
    let photo = match body.photo_upload_id {
        Some(upload) => Some(require_job_photo(&state, mitra.0, upload, id).await?),
        None => None,
    };
    let extra = NewExtra {
        description: &body.description,
        amount_rp: body.amount,
        r2_key: photo.as_ref().map(|p| p.r2_key.as_str()),
        media_id: photo.as_ref().map(|p| p.id),
    };
    partner_jobs::propose_extra(state.pool(), mitra_id, id, extra).await?;
    show(&state, mitra.0, id).await
}

pub async fn withdraw_extra(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path((id, extra_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<MitraJobView>> {
    let mitra_id = mitra.id(&state).await?;
    partner_jobs::withdraw_extra(state.pool(), mitra_id, id, extra_id).await?;
    show(&state, mitra.0, id).await
}

#[derive(Deserialize)]
pub struct ReleaseBody {
    reason: String,
}

#[derive(Serialize)]
pub struct ReleasedView {
    released: bool,
}

pub async fn release(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<ReleaseBody>,
) -> AppResult<Json<ReleasedView>> {
    let mitra_id = mitra.id(&state).await?;
    partner_jobs::release(state.pool(), mitra_id, id, &body.reason).await?;
    Ok(Json(ReleasedView { released: true }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsentBody {
    photo_upload_id: Option<Uuid>,
    #[serde(flatten)]
    position: Position,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsentView {
    cancelled: bool,
    cancellation_fee: i64,
    /// Biaya dari DOKU Wallet diambil `mintol-worker` sesudah ini.
    cancellation_fee_paid: i64,
}

pub async fn customer_absent(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<AbsentBody>,
) -> AppResult<Json<AbsentView>> {
    let mitra_id = mitra.id(&state).await?;
    if let Some(upload) = body.photo_upload_id {
        require_job_photo(&state, mitra.0, upload, id).await?;
    }
    let proof = AbsenceProof {
        media_id: body.photo_upload_id,
        at: body.position.at(),
        is_mocked: body.position.mocked,
    };
    let order = partner_jobs::customer_absent(state.pool(), mitra_id, id, proof).await?;
    Ok(Json(AbsentView {
        cancelled: true,
        cancellation_fee: order.cancellation_fee_rp,
        cancellation_fee_paid: order.cancellation_fee_paid_rp,
    }))
}

#[derive(Deserialize)]
pub struct SafetyBody {
    reason: String,
    note: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SafetyView {
    cancelled: bool,
    compensation_fee: i64,
    compensation_pending_review: bool,
    reason: String,
    partner_penalty: bool,
}

pub async fn safety_cancel(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<SafetyBody>,
) -> AppResult<Json<SafetyView>> {
    let note = text(body.note, 1, NOTE_MAX, "Catatan maksimal 300 karakter.")?;
    let mitra_id = mitra.id(&state).await?;
    let done =
        partner_jobs::safety_cancel(state.pool(), mitra_id, id, &body.reason, note.as_deref())
            .await?;
    Ok(Json(SafetyView {
        cancelled: true,
        compensation_fee: done.compensation_rp,
        compensation_pending_review: done.needs_review,
        reason: done.reason,
        partner_penalty: false,
    }))
}

#[derive(Deserialize)]
pub struct FlagBody {
    reasons: Vec<String>,
    note: Option<String>,
}

pub async fn flag_customer(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<FlagBody>,
) -> AppResult<Json<MitraJobView>> {
    let note = text(body.note, 1, NOTE_MAX, "Catatan maksimal 300 karakter.")?;
    if body.reasons.len() > partner_jobs::FLAG_REASONS.len() {
        return Err(invalid("Alasan terlalu banyak."));
    }
    let mitra_id = mitra.id(&state).await?;
    partner_jobs::flag_customer(
        state.pool(),
        mitra.0,
        mitra_id,
        id,
        &body.reasons,
        note.as_deref(),
    )
    .await?;
    show(&state, mitra.0, id).await
}

pub async fn remind_payment(
    State(state): State<AppApi>,
    mitra: Mitra,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MitraJobView>> {
    let mitra_id = mitra.id(&state).await?;
    partner_jobs::remind_payment(state.pool(), mitra_id, id).await?;
    show(&state, mitra.0, id).await
}
