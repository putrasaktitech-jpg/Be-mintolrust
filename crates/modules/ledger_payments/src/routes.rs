use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{FromRef, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use identity::{AuthUser, JwtKeys};
use shared::{AppError, AppResult, ErrorResponse};
use utoipa::OpenApi;
use uuid::Uuid;

use crate::service::{
    CreateCheckoutRequest, CreatePayoutBatchRequest, CreateTipRequest, DokuWebhookPayload,
    LedgerService, MitraWalletDto, PaymentInvoiceDto, PayoutBatchSummaryDto, PayoutItemDto,
    ReconciliationReportDto, WebhookProcessDto,
};

#[derive(Clone)]
pub struct LedgerRouterState {
    pub service: Arc<LedgerService>,
    pub jwt: JwtKeys,
}

impl FromRef<LedgerRouterState> for JwtKeys {
    fn from_ref(state: &LedgerRouterState) -> Self {
        state.jwt.clone()
    }
}

#[derive(OpenApi)]
#[openapi(
    paths(
        pay_order,
        tip_order,
        doku_webhook,
        get_mitra_wallet,
        create_payout_batch,
        process_payout_batch,
        get_daily_reconciliation
    ),
    components(schemas(
        CreateCheckoutRequest,
        CreateTipRequest,
        DokuWebhookPayload,
        CreatePayoutBatchRequest,
        PaymentInvoiceDto,
        WebhookProcessDto,
        MitraWalletDto,
        PayoutItemDto,
        PayoutBatchSummaryDto,
        ReconciliationReportDto,
        ErrorResponse
    ))
)]
pub struct LedgerApiDoc;

pub fn router(service: Arc<LedgerService>, jwt: JwtKeys) -> Router {
    let state = LedgerRouterState { service, jwt };

    Router::new()
        .route("/customer/orders/{id}/pay", post(pay_order))
        .route("/customer/orders/{id}/tip", post(tip_order))
        .route("/webhooks/doku", post(doku_webhook))
        .route("/mitra/wallet", get(get_mitra_wallet))
        .route("/admin/payout-batches", post(create_payout_batch))
        .route(
            "/admin/payout-batches/{id}/process",
            post(process_payout_batch),
        )
        .route("/admin/reconciliation", get(get_daily_reconciliation))
        .with_state(state)
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/pay",
    tag = "payments",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = CreateCheckoutRequest,
    responses(
        (status = 201, description = "Invoice QRIS/VA dibuat (default QRIS)", body = PaymentInvoiceDto),
        (status = 403, description = "Bukan pemilik order", body = ErrorResponse)
    )
)]
async fn pay_order(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(order_id): Path<Uuid>,
    Json(req): Json<CreateCheckoutRequest>,
) -> AppResult<(StatusCode, Json<PaymentInvoiceDto>)> {
    let dto = state
        .service
        .create_order_checkout(user.account_id, order_id, req.method)
        .await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/tip",
    tag = "payments",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = CreateTipRequest,
    responses(
        (status = 201, description = "Invoice tip sukarela untuk mitra", body = PaymentInvoiceDto)
    )
)]
async fn tip_order(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(order_id): Path<Uuid>,
    Json(req): Json<CreateTipRequest>,
) -> AppResult<(StatusCode, Json<PaymentInvoiceDto>)> {
    let dto = state
        .service
        .create_tip_checkout(user.account_id, order_id, req.amount_rp, req.method)
        .await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

#[utoipa::path(
    post,
    path = "/v1/webhooks/doku",
    tag = "payments",
    request_body = DokuWebhookPayload,
    responses(
        (status = 200, description = "Webhook diproses secara idempoten", body = WebhookProcessDto),
        (status = 401, description = "Tanda tangan X-SIGNATURE tidak valid", body = ErrorResponse)
    )
)]
async fn doku_webhook(
    State(state): State<LedgerRouterState>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<WebhookProcessDto>> {
    let timestamp = headers
        .get("X-TIMESTAMP")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::Unauthorized)?;
    let signature = headers
        .get("X-SIGNATURE")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::Unauthorized)?;

    let res = state
        .service
        .handle_doku_webhook(timestamp, &body, signature)
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/v1/mitra/wallet",
    tag = "payments_mitra",
    responses(
        (status = 200, description = "Saldo dompet mitra dari Double-Entry Ledger", body = MitraWalletDto)
    )
)]
async fn get_mitra_wallet(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
) -> AppResult<Json<MitraWalletDto>> {
    if !user.role.eq_ignore_ascii_case("MITRA") {
        return Err(AppError::Forbidden);
    }
    let dto = state.service.get_mitra_wallet(user.account_id).await?;
    Ok(Json(dto))
}

#[utoipa::path(
    post,
    path = "/v1/admin/payout-batches",
    tag = "payments_admin",
    request_body = CreatePayoutBatchRequest,
    responses(
        (status = 201, description = "Batch payout BI-Fast dibuat", body = PayoutBatchSummaryDto)
    )
)]
async fn create_payout_batch(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Json(req): Json<CreatePayoutBatchRequest>,
) -> AppResult<(StatusCode, Json<PayoutBatchSummaryDto>)> {
    if !user.role.eq_ignore_ascii_case("ADMIN") {
        return Err(AppError::Forbidden);
    }
    let dto = state
        .service
        .create_weekly_payout_batch(
            user.account_id,
            req.period_start,
            req.period_end,
            req.min_payout_rp,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/payout-batches/{id}/process",
    tag = "payments_admin",
    params(("id" = Uuid, Path, description = "ID batch payout")),
    responses(
        (status = 200, description = "Batch payout dicairkan ke rekening mitra via BI-Fast", body = PayoutBatchSummaryDto)
    )
)]
async fn process_payout_batch(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<PayoutBatchSummaryDto>> {
    if !user.role.eq_ignore_ascii_case("ADMIN") {
        return Err(AppError::Forbidden);
    }
    let dto = state.service.process_payout_batch(batch_id).await?;
    Ok(Json(dto))
}

#[utoipa::path(
    get,
    path = "/v1/admin/reconciliation",
    tag = "payments_admin",
    responses(
        (status = 200, description = "Laporan audit keseimbangan Double-Entry & DOKU harian", body = ReconciliationReportDto)
    )
)]
async fn get_daily_reconciliation(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
) -> AppResult<Json<ReconciliationReportDto>> {
    if !user.role.eq_ignore_ascii_case("ADMIN") {
        return Err(AppError::Forbidden);
    }
    let dto = state.service.run_daily_reconciliation().await?;
    Ok(Json(dto))
}
