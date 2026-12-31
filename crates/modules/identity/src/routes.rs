use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use shared::{AppResult, ErrorResponse};
use utoipa::{OpenApi, ToSchema};

use crate::{
    jwt::{AuthUser, JwtKeys},
    service::{AccountProfileDto, AuthTokensDto, ConsentDto, IdentityService},
};

#[derive(Clone)]
pub struct IdentityRouterState {
    pub service: Arc<IdentityService>,
    pub jwt: JwtKeys,
}

impl FromRef<IdentityRouterState> for JwtKeys {
    fn from_ref(state: &IdentityRouterState) -> Self {
        state.jwt.clone()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OtpRequestBody {
    pub phone: String,
    pub audience: String,
    pub device_id: String,
    pub integrity_token: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OtpVerifyBody {
    pub phone: String,
    pub audience: String,
    pub code: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RefreshBody {
    pub refresh_token: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMeBody {
    pub name: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PinBody {
    pub pin: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetPinBody {
    pub pin: String,
    /// Wajib bila mengganti PIN yang sudah ada.
    pub current_pin: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PinStatusDto {
    pub has_pin: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ConsentBody {
    pub kind: String,
    pub version: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DeviceBody {
    pub push_token: String,
    pub platform: String,
    pub device_id: String,
    pub integrity_token: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OkMessageDto {
    pub message: String,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        otp_request,
        otp_verify,
        refresh_token,
        logout,
        get_me,
        update_me,
        get_pin_status,
        set_pin,
        pin_login,
        list_consents,
        accept_consent,
        withdraw_consent,
        register_device,
        delete_device
    ),
    components(schemas(
        OtpRequestBody,
        OtpVerifyBody,
        RefreshBody,
        UpdateMeBody,
        PinBody,
        SetPinBody,
        PinStatusDto,
        ConsentBody,
        DeviceBody,
        OkMessageDto,
        AuthTokensDto,
        AccountProfileDto,
        ConsentDto,
        ErrorResponse
    ))
)]
pub struct IdentityApiDoc;

pub fn router(service: Arc<IdentityService>) -> Router {
    let state = IdentityRouterState {
        jwt: service.jwt.clone(),
        service,
    };

    Router::new()
        .route("/auth/otp/request", post(otp_request))
        .route("/auth/otp/verify", post(otp_verify))
        .route("/auth/refresh", post(refresh_token))
        .route("/auth/logout", post(logout))
        .route("/me", get(get_me).patch(update_me))
        .route("/pin", get(get_pin_status).post(set_pin))
        .route("/pin/login", post(pin_login))
        .route("/consents", get(list_consents).post(accept_consent))
        .route("/consents/{kind}", delete(withdraw_consent))
        .route("/devices", post(register_device))
        .route("/devices/{push_token}", delete(delete_device))
        .with_state(state)
}

#[utoipa::path(
    post,
    path = "/v1/auth/otp/request",
    tag = "identity",
    request_body = OtpRequestBody,
    responses(
        (status = 200, description = "Kode OTP dikirim", body = OkMessageDto),
        (status = 400, description = "Input tidak valid", body = ErrorResponse),
        (status = 429, description = "Terlalu banyak permintaan OTP", body = ErrorResponse)
    )
)]
async fn otp_request(
    State(state): State<IdentityRouterState>,
    headers: HeaderMap,
    Json(body): Json<OtpRequestBody>,
) -> AppResult<Json<OkMessageDto>> {
    let client_ip = extract_client_ip(&headers);
    let integrity = body.integrity_token.as_deref().or_else(|| {
        headers
            .get("x-device-integrity")
            .and_then(|v| v.to_str().ok())
    });

    state
        .service
        .request_otp(
            &body.phone,
            &body.audience,
            &client_ip,
            Some(&body.device_id),
            integrity,
        )
        .await?;

    Ok(Json(OkMessageDto {
        message: "Kode OTP sudah dikirim. Cek pesan masukmu, ya.".to_owned(),
    }))
}

#[utoipa::path(
    post,
    path = "/v1/auth/otp/verify",
    tag = "identity",
    request_body = OtpVerifyBody,
    responses(
        (status = 200, description = "Verifikasi OTP berhasil", body = AuthTokensDto),
        (status = 400, description = "Kode OTP salah atau kedaluwarsa", body = ErrorResponse)
    )
)]
async fn otp_verify(
    State(state): State<IdentityRouterState>,
    Json(body): Json<OtpVerifyBody>,
) -> AppResult<Json<AuthTokensDto>> {
    let tokens = state
        .service
        .verify_otp(&body.phone, &body.audience, &body.code)
        .await?;
    Ok(Json(tokens))
}

#[utoipa::path(
    post,
    path = "/v1/auth/refresh",
    tag = "identity",
    request_body = RefreshBody,
    responses(
        (status = 200, description = "Token berhasil diperbarui", body = AuthTokensDto),
        (status = 401, description = "Refresh token tidak valid atau dipakai ulang", body = ErrorResponse)
    )
)]
async fn refresh_token(
    State(state): State<IdentityRouterState>,
    Json(body): Json<RefreshBody>,
) -> AppResult<Json<AuthTokensDto>> {
    let tokens = state.service.refresh_session(&body.refresh_token).await?;
    Ok(Json(tokens))
}

#[utoipa::path(
    post,
    path = "/v1/auth/logout",
    tag = "identity",
    request_body = RefreshBody,
    responses(
        (status = 204, description = "Sesi dicabut")
    )
)]
async fn logout(
    State(state): State<IdentityRouterState>,
    _user: AuthUser,
    Json(body): Json<RefreshBody>,
) -> AppResult<StatusCode> {
    state.service.logout(&body.refresh_token).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/v1/me",
    tag = "identity",
    responses(
        (status = 200, description = "Profil pengguna aktif", body = AccountProfileDto),
        (status = 401, description = "Belum login", body = ErrorResponse)
    )
)]
async fn get_me(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
) -> AppResult<Json<AccountProfileDto>> {
    let profile = state.service.get_me(user.account_id).await?;
    Ok(Json(profile))
}

#[utoipa::path(
    patch,
    path = "/v1/me",
    tag = "identity",
    request_body = UpdateMeBody,
    responses(
        (status = 200, description = "Profil diperbarui", body = AccountProfileDto)
    )
)]
async fn update_me(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
    Json(body): Json<UpdateMeBody>,
) -> AppResult<Json<AccountProfileDto>> {
    let profile = state.service.update_me(user.account_id, &body.name).await?;
    Ok(Json(profile))
}

#[utoipa::path(
    get,
    path = "/v1/pin",
    tag = "identity",
    responses(
        (status = 200, description = "Status PIN keamanan akun", body = PinStatusDto)
    )
)]
async fn get_pin_status(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
) -> AppResult<Json<PinStatusDto>> {
    let has_pin = state.service.get_pin_status(user.account_id).await?.is_set;
    Ok(Json(PinStatusDto { has_pin }))
}

#[utoipa::path(
    post,
    path = "/v1/pin",
    tag = "identity",
    request_body = SetPinBody,
    responses(
        (status = 200, description = "PIN keamanan tersimpan", body = OkMessageDto),
        (status = 409, description = "PIN sudah ada dan current_pin tidak dikirim", body = ErrorResponse)
    )
)]
async fn set_pin(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
    Json(body): Json<SetPinBody>,
) -> AppResult<Json<OkMessageDto>> {
    state
        .service
        .set_pin(user.account_id, &body.pin, body.current_pin.as_deref())
        .await?;
    Ok(Json(OkMessageDto {
        message: "PIN keamanan kamu berhasil disimpan.".to_owned(),
    }))
}

#[utoipa::path(
    post,
    path = "/v1/pin/login",
    tag = "identity",
    request_body = PinBody,
    responses(
        (status = 200, description = "PIN terverifikasi", body = OkMessageDto),
        (status = 403, description = "PIN salah atau belum dibuat", body = ErrorResponse),
        (status = 423, description = "PIN terkunci sementara", body = ErrorResponse)
    )
)]
async fn pin_login(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
    Json(body): Json<PinBody>,
) -> AppResult<Json<OkMessageDto>> {
    state
        .service
        .verify_pin_login(user.account_id, &body.pin)
        .await?;
    Ok(Json(OkMessageDto {
        message: "PIN terverifikasi.".to_owned(),
    }))
}

#[utoipa::path(
    get,
    path = "/v1/consents",
    tag = "identity",
    responses(
        (status = 200, description = "Daftar persetujuan UU PDP", body = [ConsentDto])
    )
)]
async fn list_consents(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<ConsentDto>>> {
    let items = state.service.list_consents(user.account_id).await?;
    Ok(Json(items))
}

#[utoipa::path(
    post,
    path = "/v1/consents",
    tag = "identity",
    request_body = ConsentBody,
    responses(
        (status = 200, description = "Persetujuan UU PDP dicatat", body = ConsentDto)
    )
)]
async fn accept_consent(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
    Json(body): Json<ConsentBody>,
) -> AppResult<Json<ConsentDto>> {
    let consent = state
        .service
        .accept_consent(user.account_id, &body.kind, &body.version)
        .await?;
    Ok(Json(consent))
}

#[utoipa::path(
    delete,
    path = "/v1/consents/{kind}",
    tag = "identity",
    params(("kind" = String, Path, description = "Jenis persetujuan UU PDP")),
    responses(
        (status = 204, description = "Persetujuan ditarik")
    )
)]
async fn withdraw_consent(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
    Path(kind): Path<String>,
) -> AppResult<StatusCode> {
    state
        .service
        .withdraw_consent(user.account_id, &kind)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/v1/devices",
    tag = "identity",
    request_body = DeviceBody,
    responses(
        (status = 200, description = "Perangkat terdaftar", body = OkMessageDto)
    )
)]
async fn register_device(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
    Json(body): Json<DeviceBody>,
) -> AppResult<Json<OkMessageDto>> {
    let verified = body
        .integrity_token
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    state
        .service
        .register_device(
            user.account_id,
            &user.audience,
            &body.push_token,
            &body.platform,
            &body.device_id,
            verified,
        )
        .await?;
    Ok(Json(OkMessageDto {
        message: "Perangkat berhasil didaftarkan.".to_owned(),
    }))
}

#[utoipa::path(
    delete,
    path = "/v1/devices/{push_token}",
    tag = "identity",
    params(("push_token" = String, Path, description = "Push token perangkat")),
    responses(
        (status = 204, description = "Perangkat dihapus")
    )
)]
async fn delete_device(
    State(state): State<IdentityRouterState>,
    user: AuthUser,
    Path(push_token): Path<String>,
) -> AppResult<StatusCode> {
    state
        .service
        .delete_device(user.account_id, &push_token)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Alamat asal menurut proxy di depan server.
#[must_use]
pub fn extract_client_ip(headers: &HeaderMap) -> String {
    headers
        .get("cf-connecting-ip")
        .or_else(|| headers.get("x-forwarded-for"))
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("127.0.0.1")
        .to_owned()
}
