use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use identity::{AuthUser, JwtKeys};
use serde::Deserialize;
use shared::{AppError, AppResult, ErrorResponse};
use utoipa::OpenApi;
use uuid::Uuid;

use crate::wallet::{
    ChooseWalletRequest, ConfirmWalletLinkRequest, CustomerWalletDto, OrderWalletDto,
    StartWalletLinkRequest, UnlinkWalletRequest, WalletOtpRequest, WalletPaymentDto, WalletService,
    WalletStepDto,
};

#[derive(Clone)]
pub struct WalletRouterState {
    /// `None` = fitur belum dinyalakan.
    pub service: Option<Arc<WalletService>>,
    pub jwt: JwtKeys,
}

impl FromRef<WalletRouterState> for JwtKeys {
    fn from_ref(state: &WalletRouterState) -> Self {
        state.jwt.clone()
    }
}

impl WalletRouterState {
    fn wallet(&self) -> AppResult<&WalletService> {
        self.service
            .as_deref()
            .ok_or_else(|| AppError::Conflict("DOKU Wallet belum dibuka.".to_owned()))
    }
}

/// Isi alamat kembali dari halaman DOKU.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ReturnQuery {
    status: String,
    partner_reference_no: String,
    account_id: String,
    auth_code: String,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        get_wallet,
        start_link,
        verify_otp,
        confirm_link,
        unlink,
        choose_for_order,
        doku_return
    ),
    components(schemas(
        StartWalletLinkRequest,
        WalletOtpRequest,
        ConfirmWalletLinkRequest,
        UnlinkWalletRequest,
        ChooseWalletRequest,
        WalletStepDto,
        CustomerWalletDto,
        WalletPaymentDto,
        OrderWalletDto,
        ErrorResponse
    ))
)]
pub struct WalletApiDoc;

pub fn wallet_router(service: Option<Arc<WalletService>>, jwt: JwtKeys) -> Router {
    Router::new()
        .route("/customer/doku-wallet", get(get_wallet))
        .route("/customer/doku-wallet/link/start", post(start_link))
        .route("/customer/doku-wallet/link/otp", post(verify_otp))
        .route("/customer/doku-wallet/link/confirm", post(confirm_link))
        .route("/customer/doku-wallet/unlink", post(unlink))
        .route("/customer/orders/{id}/doku-wallet", post(choose_for_order))
        .route("/webhooks/doku/wallet-return", get(doku_return))
        .with_state(WalletRouterState { service, jwt })
}

#[utoipa::path(
    get,
    path = "/v1/customer/doku-wallet",
    tag = "doku_wallet",
    responses((status = 200, description = "Sambungan, saldo, dan riwayat DOKU Wallet", body = CustomerWalletDto))
)]
async fn get_wallet(
    State(state): State<WalletRouterState>,
    user: AuthUser,
) -> AppResult<Json<CustomerWalletDto>> {
    Ok(Json(state.wallet()?.summary(user.account_id).await?))
}

#[utoipa::path(
    post,
    path = "/v1/customer/doku-wallet/link/start",
    tag = "doku_wallet",
    request_body = StartWalletLinkRequest,
    responses((status = 200, description = "Langkah berikutnya: OTP atau halaman DOKU", body = WalletStepDto))
)]
async fn start_link(
    State(state): State<WalletRouterState>,
    user: AuthUser,
    Json(req): Json<StartWalletLinkRequest>,
) -> AppResult<Json<WalletStepDto>> {
    let step = state.wallet()?.start_link(user.account_id, &req).await?;
    Ok(Json(step))
}

#[utoipa::path(
    post,
    path = "/v1/customer/doku-wallet/link/otp",
    tag = "doku_wallet",
    request_body = WalletOtpRequest,
    responses((status = 200, description = "OTP diterima; dipakai juga untuk memutus sambungan", body = WalletStepDto))
)]
async fn verify_otp(
    State(state): State<WalletRouterState>,
    user: AuthUser,
    Json(req): Json<WalletOtpRequest>,
) -> AppResult<Json<WalletStepDto>> {
    let step = state
        .wallet()?
        .verify_otp(user.account_id, &req.otp)
        .await?;
    Ok(Json(step))
}

#[utoipa::path(
    post,
    path = "/v1/customer/doku-wallet/link/confirm",
    tag = "doku_wallet",
    request_body = ConfirmWalletLinkRequest,
    responses((status = 200, description = "DOKU Wallet terhubung", body = CustomerWalletDto))
)]
async fn confirm_link(
    State(state): State<WalletRouterState>,
    user: AuthUser,
    Json(req): Json<ConfirmWalletLinkRequest>,
) -> AppResult<Json<CustomerWalletDto>> {
    let wallet = state
        .wallet()?
        .confirm_link(user.account_id, &req.code)
        .await?;
    Ok(Json(wallet))
}

#[utoipa::path(
    post,
    path = "/v1/customer/doku-wallet/unlink",
    tag = "doku_wallet",
    request_body = UnlinkWalletRequest,
    responses((status = 200, description = "PIN benar, DOKU mengirim OTP", body = WalletStepDto))
)]
async fn unlink(
    State(state): State<WalletRouterState>,
    user: AuthUser,
    Json(req): Json<UnlinkWalletRequest>,
) -> AppResult<Json<WalletStepDto>> {
    let step = state
        .wallet()?
        .start_unlink(user.account_id, &req.pin)
        .await?;
    Ok(Json(step))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/doku-wallet",
    tag = "doku_wallet",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = ChooseWalletRequest,
    responses(
        (status = 200, description = "Cara bayar pesanan tersimpan", body = OrderWalletDto),
        (status = 409, description = "`DOKU_BELUM_TERHUBUNG` atau `SALDO_KURANG`", body = ErrorResponse)
    )
)]
async fn choose_for_order(
    State(state): State<WalletRouterState>,
    user: AuthUser,
    Path(order_id): Path<Uuid>,
    Json(req): Json<ChooseWalletRequest>,
) -> AppResult<Json<OrderWalletDto>> {
    let dto = state
        .wallet()?
        .choose_for_order(user.account_id, order_id, req.enabled)
        .await?;
    Ok(Json(dto))
}

#[utoipa::path(
    get,
    path = "/v1/webhooks/doku/wallet-return",
    tag = "doku_wallet",
    responses((status = 302, description = "Browser pelanggan diarahkan ke halaman DOKU berikutnya atau kembali ke aplikasi"))
)]
async fn doku_return(
    State(state): State<WalletRouterState>,
    Query(query): Query<ReturnQuery>,
) -> AppResult<Response> {
    let url = state
        .wallet()?
        .handle_return(
            query.status.trim(),
            query.partner_reference_no.trim(),
            query.account_id.trim(),
            query.auth_code.trim(),
        )
        .await;
    Ok((StatusCode::FOUND, [(header::LOCATION, url)]).into_response())
}
