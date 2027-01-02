use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Utc};
use identity::{AuthUser, extract_client_ip, legal};
use ledger_payments::account::{ensure_partner_paid_out, forget_partner_bank};
use orders_dispatch::retention::{clear_customer_orders, ensure_partner_may_leave};
use partner::MitraRow;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

use super::{AppApi, AppJson};

#[derive(Deserialize)]
pub struct OtpRequestBody {
    phone: String,
    audience: Audience,
}

#[derive(Deserialize)]
pub struct OtpVerifyBody {
    phone: String,
    audience: Audience,
    code: String,
}

/// Aplikasi tidak pernah masuk sebagai admin; panel admin memakai `/v1`.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Audience {
    Customer,
    Mitra,
}

impl Audience {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Customer => "customer",
            Self::Mitra => "mitra",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtpSent {
    resend_after_seconds: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    access_token: String,
    refresh_token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedIn {
    #[serde(flatten)]
    tokens: Tokens,
    user: AppUser,
    device_token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUser {
    id: Uuid,
    name: Option<String>,
    phone_number: String,
    role: &'static str,
    terms_accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    mitra_status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_online: Option<bool>,
}

pub async fn request_otp(
    State(state): State<AppApi>,
    headers: HeaderMap,
    AppJson(body): AppJson<OtpRequestBody>,
) -> AppResult<Json<OtpSent>> {
    let audience = body.audience.as_str();
    // Selama jeda, kode yang tadi masih berlaku: aplikasi cukup melanjutkan hitung mundurnya.
    let waiting = state
        .identity
        .otp_resend_wait(&body.phone, audience)
        .await?;
    if waiting == 0 {
        state
            .identity
            .request_otp(
                &body.phone,
                audience,
                &extract_client_ip(&headers),
                None,
                None,
            )
            .await?;
    }
    let resend_after_seconds = match waiting {
        0 => {
            state
                .identity
                .otp_resend_wait(&body.phone, audience)
                .await?
        }
        left => left,
    };
    Ok(Json(OtpSent {
        resend_after_seconds,
    }))
}

pub async fn verify_otp(
    State(state): State<AppApi>,
    AppJson(body): AppJson<OtpVerifyBody>,
) -> AppResult<Json<SignedIn>> {
    let session = state
        .identity
        .verify_otp(&body.phone, body.audience.as_str(), &body.code)
        .await?;
    let user = state
        .identity
        .jwt
        .verify_access_token(&session.access_token)?;
    Ok(Json(SignedIn {
        device_token: state.identity.trust_device(user.account_id).await?,
        user: load_user(&state, &user).await?,
        tokens: Tokens {
            access_token: session.access_token,
            refresh_token: session.refresh_token,
        },
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshBody {
    refresh_token: String,
}

pub async fn refresh(
    State(state): State<AppApi>,
    AppJson(body): AppJson<RefreshBody>,
) -> AppResult<Json<Tokens>> {
    let session = state.identity.refresh_session(&body.refresh_token).await?;
    Ok(Json(Tokens {
        access_token: session.access_token,
        refresh_token: session.refresh_token,
    }))
}

/// Tanpa access token: HP yang tokennya sudah habis tetap harus bisa keluar.
pub async fn logout(
    State(state): State<AppApi>,
    AppJson(body): AppJson<RefreshBody>,
) -> AppResult<StatusCode> {
    state.identity.logout(&body.refresh_token).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn me(State(state): State<AppApi>, user: AuthUser) -> AppResult<Json<AppUser>> {
    load_user(&state, &user).await.map(Json)
}

#[derive(Deserialize)]
pub struct RenameBody {
    name: String,
}

pub async fn rename(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<RenameBody>,
) -> AppResult<Json<AppUser>> {
    if user.audience == Audience::Mitra.as_str() {
        return Err(AppError::Validation(
            "Nama partner mengikuti KTP dan tidak bisa diubah di sini.".to_owned(),
        ));
    }
    let name = body.name.split_whitespace().collect::<Vec<_>>().join(" ");
    if !(2..=60).contains(&name.chars().count()) {
        return Err(AppError::Validation("Nama 2–60 karakter.".to_owned()));
    }
    state.identity.update_me(user.account_id, &name).await?;
    load_user(&state, &user).await.map(Json)
}

/// Menghapus akun hanya bila tidak ada pesanan atau uang yang masih berjalan.
pub async fn delete_account(State(state): State<AppApi>, user: AuthUser) -> AppResult<StatusCode> {
    let pool = state.pool();
    let account_id = user.account_id;
    let mitra = partner::find_mitra_by_account_id(pool, account_id).await?;
    if let Some(mitra) = &mitra {
        ensure_partner_may_leave(pool, mitra.id).await?;
        ensure_partner_paid_out(&state.ledger, mitra.id).await?;
    }
    if orders_dispatch::has_running_order(pool, account_id).await? {
        return Err(AppError::Conflict(
            "Masih ada pesanan aktif. Selesaikan atau batalkan dulu, lalu hapus akun.".to_owned(),
        ));
    }
    let order_ids = orders_dispatch::list_customer_order_ids(pool, account_id).await?;
    ledger_payments::ensure_no_money_left(pool, account_id, &order_ids).await?;

    // Akunnya dihapus paling akhir: bila satu langkah gagal, pengguna masih bisa mengulang.
    let evidence = match &mitra {
        Some(mitra) => partner::retention::list_pledge_videos(pool, mitra.id).await?,
        None => Vec::new(),
    };
    trust_ops::retention::remove_account_data(pool, account_id, &evidence).await?;
    realtime_comms::retention::remove_account_data(pool, account_id, &order_ids).await?;
    catalog_pricing::diagnosis::forget_account(pool, account_id).await?;
    clear_customer_orders(pool, account_id).await?;
    partner::favorites::forget_customer(pool, account_id).await?;
    if let Some(mitra) = &mitra {
        forget_partner_bank(pool, mitra.id).await?;
        partner::retention::close_mitra(pool, mitra.id).await?;
    }
    state.identity.delete_me_anonymize(account_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn load_user(state: &AppApi, user: &AuthUser) -> AppResult<AppUser> {
    let account = state.identity.get_me(user.account_id).await?;
    let consents = legal::consent_state(state.pool(), user.account_id, Utc::now()).await?;
    let is_mitra = user.audience == Audience::Mitra.as_str();
    let mitra = if is_mitra {
        find_mitra(state, user.account_id, &account.phone_e164).await?
    } else {
        None
    };
    Ok(AppUser {
        id: account.id,
        name: mitra
            .as_ref()
            .map_or(Some(account.name), |m| Some(m.name.clone()))
            .filter(|name| !name.is_empty()),
        phone_number: account.phone_e164.trim_start_matches('+').to_owned(),
        role: if is_mitra { "MITRA" } else { "CUSTOMER" },
        terms_accepted: consents.terms_accepted,
        mitra_status: is_mitra.then(|| mitra_status(mitra.as_ref())),
        is_online: is_mitra.then(|| mitra.as_ref().is_some_and(|m| m.is_online)),
    })
}

/// Mitra undangan belum punya akun, jadi dikenali dari nomor HP yang sudah diverifikasi OTP.
async fn find_mitra(
    state: &AppApi,
    account_id: Uuid,
    phone_e164: &str,
) -> AppResult<Option<MitraRow>> {
    let linked = partner::find_mitra_by_account_id(state.pool(), account_id).await?;
    if linked.is_some() {
        return Ok(linked);
    }
    partner::find_mitra_by_phone(state.pool(), phone_e164).await
}

pub(super) fn mitra_status(mitra: Option<&MitraRow>) -> &'static str {
    match mitra.map(|m| m.status.as_str()) {
        None | Some("REGISTERING") => "REGISTERING",
        Some("INVITED") => "INVITED",
        Some("PENDING_SKCK") => "PENDING_SKCK",
        Some("ACTIVE") => "ACTIVE",
        Some("SUSPENDED" | "BANNED") => "SUSPENDED",
        Some(_) => "PENDING_REVIEW",
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinStatus {
    set: bool,
    locked_until: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct PinSaved {
    set: bool,
}

pub async fn pin_status(State(state): State<AppApi>, user: AuthUser) -> AppResult<Json<PinStatus>> {
    let pin = state.identity.get_pin_status(user.account_id).await?;
    Ok(Json(PinStatus {
        set: pin.is_set,
        locked_until: pin.locked_until,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPinBody {
    pin: String,
    current_pin: Option<String>,
}

pub async fn set_pin(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<SetPinBody>,
) -> AppResult<Json<PinSaved>> {
    state
        .identity
        .set_pin(user.account_id, &body.pin, body.current_pin.as_deref())
        .await?;
    Ok(Json(PinSaved { set: true }))
}

#[derive(Deserialize)]
pub struct ResetPinBody {
    code: String,
    pin: String,
}

pub async fn reset_pin(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<ResetPinBody>,
) -> AppResult<Json<PinSaved>> {
    state
        .identity
        .reset_pin(user.account_id, &user.audience, &body.code, &body.pin)
        .await?;
    Ok(Json(PinSaved { set: true }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinPhoneBody {
    phone: String,
    device_token: Option<String>,
}

#[derive(Serialize)]
pub struct PinAvailable {
    pin: bool,
}

pub async fn pin_available(
    State(state): State<AppApi>,
    AppJson(body): AppJson<PinPhoneBody>,
) -> AppResult<Json<PinAvailable>> {
    let pin = state
        .identity
        .can_login_with_pin(&body.phone, body.device_token.as_deref())
        .await?;
    Ok(Json(PinAvailable { pin }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinLoginBody {
    phone: String,
    pin: String,
    audience: Audience,
    device_token: Option<String>,
}

pub async fn pin_login(
    State(state): State<AppApi>,
    AppJson(body): AppJson<PinLoginBody>,
) -> AppResult<Json<Tokens>> {
    let session = state
        .identity
        .login_with_pin(
            &body.phone,
            &body.pin,
            body.audience.as_str(),
            body.device_token.as_deref(),
        )
        .await?;
    Ok(Json(Tokens {
        access_token: session.access_token,
        refresh_token: session.refresh_token,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Consents {
    version: &'static str,
    terms_accepted: bool,
    upcoming: Option<UpcomingTerms>,
    accepted: BTreeMap<String, String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpcomingTerms {
    version: &'static str,
    effective_at: DateTime<Utc>,
    changes: &'static str,
}

#[derive(Deserialize)]
pub struct ConsentBody {
    kinds: Vec<String>,
    version: String,
}

pub async fn consents(State(state): State<AppApi>, user: AuthUser) -> AppResult<Json<Consents>> {
    load_consents(&state, user.account_id).await
}

pub async fn give_consents(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<ConsentBody>,
) -> AppResult<Json<Consents>> {
    legal::give_consents(state.pool(), user.account_id, &body.kinds, &body.version).await?;
    load_consents(&state, user.account_id).await
}

pub async fn withdraw_consent(
    State(state): State<AppApi>,
    user: AuthUser,
    Path(kind): Path<String>,
) -> AppResult<Json<Consents>> {
    legal::withdraw_consent(state.pool(), user.account_id, &kind).await?;
    load_consents(&state, user.account_id).await
}

async fn load_consents(state: &AppApi, account_id: Uuid) -> AppResult<Json<Consents>> {
    let now = legal::consent_state(state.pool(), account_id, Utc::now()).await?;
    Ok(Json(Consents {
        version: legal::LEGAL_VERSION,
        terms_accepted: now.terms_accepted,
        upcoming: now.upcoming_at.map(|effective_at| UpcomingTerms {
            version: legal::LEGAL_VERSION,
            effective_at,
            changes: legal::LEGAL_CHANGES,
        }),
        accepted: now.accepted,
    }))
}

#[derive(Deserialize)]
pub struct DeviceBody {
    token: String,
    platform: String,
}

#[derive(Deserialize)]
pub struct RemoveDeviceBody {
    token: String,
}

pub async fn register_device(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<DeviceBody>,
) -> AppResult<StatusCode> {
    // Aplikasi hanya mengenal token notifikasi, jadi token itu juga menjadi tanda pengenal HP.
    state
        .identity
        .register_device(
            user.account_id,
            &user.audience,
            &body.token,
            &body.platform,
            &body.token,
            false,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_device(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<RemoveDeviceBody>,
) -> AppResult<StatusCode> {
    state
        .identity
        .delete_device(user.account_id, &body.token)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
