use std::sync::Arc;

use adapters::NotificationHeaders;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{FromRef, Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use identity::{AuthUser, JwtKeys};
use serde::Deserialize;
use shared::{AppError, AppResult, ErrorResponse};
use utoipa::OpenApi;
use uuid::Uuid;

use crate::{
    finance_admin::{
        CompensateDamageRequest, CompleteRefundRequest, CreateRefundRequest,
        RecordSettlementRequest, RefundDto, ReviewCompensationRequest, SafetyCompensationDto,
        SettlementDto,
    },
    payouts::ResolvePayoutItemRequest,
    service::{
        CreateCheckoutRequest, CreatePayoutBatchRequest, CreateTipRequest, LedgerService,
        MitraWalletDto, PaymentInvoiceDto, PayoutBatchSummaryDto, PayoutItemDto,
        ReconciliationReportDto, WebhookProcessDto,
    },
};

/// Peran admin yang boleh menyentuh uang.
const FINANCE_ROLES: [&str; 2] = ["SUPERADMIN", "FINANCE"];

#[derive(Debug, Deserialize)]
struct RefundListQuery {
    status: Option<String>,
}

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
        get_payout_batch,
        process_payout_batch,
        resolve_payout_item,
        list_refunds,
        create_order_refund,
        compensate_damage,
        complete_refund,
        list_safety_compensations,
        review_safety_compensation,
        record_settlement,
        get_daily_reconciliation
    ),
    components(schemas(
        CreateCheckoutRequest,
        CreateTipRequest,
        CreatePayoutBatchRequest,
        ResolvePayoutItemRequest,
        CreateRefundRequest,
        CompensateDamageRequest,
        CompleteRefundRequest,
        RefundDto,
        ReviewCompensationRequest,
        SafetyCompensationDto,
        RecordSettlementRequest,
        SettlementDto,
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
        .route("/admin/payout-batches/{id}", get(get_payout_batch))
        .route(
            "/admin/payout-items/{id}/resolve",
            post(resolve_payout_item),
        )
        .route("/admin/refunds", get(list_refunds))
        .route("/admin/orders/{id}/refunds", post(create_order_refund))
        .route("/admin/refunds/{id}/complete", post(complete_refund))
        .route(
            "/admin/damage-reports/{id}/compensate",
            post(compensate_damage),
        )
        .route(
            "/admin/safety-compensations",
            get(list_safety_compensations),
        )
        .route(
            "/admin/safety-compensations/{id}/review",
            post(review_safety_compensation),
        )
        .route("/admin/settlements", post(record_settlement))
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
    request_body(content = serde_json::Value, description = "Notifikasi HTTP DOKU (non-SNAP)"),
    responses(
        (status = 200, description = "Webhook diproses secara idempoten", body = WebhookProcessDto),
        (status = 401, description = "Header Signature DOKU tidak valid", body = ErrorResponse)
    )
)]
async fn doku_webhook(
    State(state): State<LedgerRouterState>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<WebhookProcessDto>> {
    let header = |name: &str| -> AppResult<String> {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned)
            .ok_or(AppError::Unauthorized)
    };
    let notification_headers = NotificationHeaders {
        client_id: header("Client-Id")?,
        request_id: header("Request-Id")?,
        request_timestamp: header("Request-Timestamp")?,
        signature: header("Signature")?,
    };

    let res = state
        .service
        .handle_doku_webhook(&notification_headers, &body)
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
    user.require_admin_role(&FINANCE_ROLES)?;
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
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state
        .service
        .process_payout_batch(user.account_id, batch_id)
        .await?;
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
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state.service.run_daily_reconciliation().await?;
    Ok(Json(dto))
}

#[utoipa::path(
    get,
    path = "/v1/admin/payout-batches/{id}",
    tag = "payments_admin",
    params(("id" = Uuid, Path, description = "ID data")),
    responses((status = 200, description = "Status batch payout beserta alasan item gagal", body = PayoutBatchSummaryDto))
)]
async fn get_payout_batch(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<PayoutBatchSummaryDto>> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state.service.get_payout_batch(id).await?;
    Ok(Json(dto))
}

#[utoipa::path(
    post,
    path = "/v1/admin/payout-items/{id}/resolve",
    tag = "payments_admin",
    params(("id" = Uuid, Path, description = "ID data")),
    request_body = ResolvePayoutItemRequest,
    responses((status = 200, description = "Keputusan manual pencairan yang hasilnya belum pasti", body = PayoutItemDto))
)]
async fn resolve_payout_item(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<ResolvePayoutItemRequest>,
) -> AppResult<Json<PayoutItemDto>> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state
        .service
        .resolve_payout_item(user.account_id, id, &req)
        .await?;
    Ok(Json(dto))
}

#[utoipa::path(
    get,
    path = "/v1/admin/refunds",
    tag = "payments_admin",
    params(("status" = Option<String>, Query, description = "OPEN (default) atau PAID")),
    responses((status = 200, description = "Antrean uang yang harus dikembalikan ke pelanggan", body = Vec<RefundDto>))
)]
async fn list_refunds(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Query(query): Query<RefundListQuery>,
) -> AppResult<Json<Vec<RefundDto>>> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state.service.list_refunds(query.status.as_deref()).await?;
    Ok(Json(dto))
}

#[utoipa::path(
    post,
    path = "/v1/admin/orders/{id}/refunds",
    tag = "payments_admin",
    params(("id" = Uuid, Path, description = "ID data")),
    request_body = CreateRefundRequest,
    responses((status = 201, description = "Refund order dibuat", body = RefundDto))
)]
async fn create_order_refund(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<CreateRefundRequest>,
) -> AppResult<(StatusCode, Json<RefundDto>)> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state
        .service
        .create_order_refund(user.account_id, id, &req)
        .await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/damage-reports/{id}/compensate",
    tag = "payments_admin",
    params(("id" = Uuid, Path, description = "ID laporan kerusakan")),
    request_body = CompensateDamageRequest,
    responses((status = 201, description = "Laporan ditutup dan ganti ruginya masuk antrean refund", body = RefundDto))
)]
async fn compensate_damage(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<CompensateDamageRequest>,
) -> AppResult<(StatusCode, Json<RefundDto>)> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state
        .service
        .compensate_damage(user.account_id, id, &req)
        .await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/refunds/{id}/complete",
    tag = "payments_admin",
    params(("id" = Uuid, Path, description = "ID data")),
    request_body = CompleteRefundRequest,
    responses((status = 200, description = "Refund ditandai sudah ditransfer", body = RefundDto))
)]
async fn complete_refund(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<CompleteRefundRequest>,
) -> AppResult<Json<RefundDto>> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state
        .service
        .complete_refund(user.account_id, id, &req)
        .await?;
    Ok(Json(dto))
}

#[utoipa::path(
    get,
    path = "/v1/admin/safety-compensations",
    tag = "payments_admin",
    responses((status = 200, description = "Kompensasi keselamatan yang menunggu tinjauan", body = Vec<SafetyCompensationDto>))
)]
async fn list_safety_compensations(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<SafetyCompensationDto>>> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state.service.list_compensations_to_review().await?;
    Ok(Json(dto))
}

#[utoipa::path(
    post,
    path = "/v1/admin/safety-compensations/{id}/review",
    tag = "payments_admin",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = ReviewCompensationRequest,
    responses((status = 204, description = "Kompensasi disetujui atau ditolak"))
)]
async fn review_safety_compensation(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<ReviewCompensationRequest>,
) -> AppResult<StatusCode> {
    user.require_admin_role(&FINANCE_ROLES)?;
    state
        .service
        .review_compensation(user.account_id, id, req.approve)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/v1/admin/settlements",
    tag = "payments_admin",
    request_body = RecordSettlementRequest,
    responses((status = 201, description = "Settlement DOKU tercatat", body = SettlementDto))
)]
async fn record_settlement(
    State(state): State<LedgerRouterState>,
    user: AuthUser,
    Json(req): Json<RecordSettlementRequest>,
) -> AppResult<(StatusCode, Json<SettlementDto>)> {
    user.require_admin_role(&FINANCE_ROLES)?;
    let dto = state
        .service
        .record_settlement(user.account_id, &req)
        .await?;
    Ok((StatusCode::CREATED, Json(dto)))
}
