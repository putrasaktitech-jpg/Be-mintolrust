use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, Path, State},
    routing::{get, post},
};
use identity::{AuthUser, JwtKeys};
use serde::{Deserialize, Serialize};
use shared::{AppResult, ErrorResponse};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::{
    service::{
        DiagnosisSessionDto, PresignUploadDto, PublicConfigDto, SignedDownloadDto, TrustOpsService,
    },
    support::{self, Ticket, TicketMessage},
};

#[derive(Clone)]
pub struct TrustOpsRouterState {
    pub service: Arc<TrustOpsService>,
    pub jwt: JwtKeys,
}

impl FromRef<TrustOpsRouterState> for JwtKeys {
    fn from_ref(state: &TrustOpsRouterState) -> Self {
        state.jwt.clone()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PresignUploadBody {
    pub purpose: String,
    pub content_type: String,
    pub size_bytes: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DiagnosisBody {
    pub session_id: Option<Uuid>,
    pub complaint: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UploadConfirmDto {
    pub media_id: Uuid,
    pub status: &'static str,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        presign_upload,
        confirm_upload,
        get_upload_url,
        get_config,
        customer_diagnosis,
        list_tickets,
        reply_ticket
    ),
    components(schemas(
        PresignUploadBody,
        PresignUploadDto,
        UploadConfirmDto,
        SignedDownloadDto,
        PublicConfigDto,
        DiagnosisBody,
        DiagnosisSessionDto,
        Ticket,
        TicketMessage,
        ReplyBody,
        ErrorResponse
    ))
)]
pub struct TrustOpsApiDoc;

pub fn router(service: Arc<TrustOpsService>, jwt: JwtKeys) -> Router {
    let state = TrustOpsRouterState { service, jwt };

    Router::new()
        .route("/config", get(get_config))
        .route("/customer/diagnosis", post(customer_diagnosis))
        .route("/uploads/presign", post(presign_upload))
        .route("/uploads/{id}/confirm", post(confirm_upload))
        .route("/uploads/{id}/url", get(get_upload_url))
        .route("/admin/support-tickets", get(list_tickets))
        .route("/admin/support-tickets/{id}/reply", post(reply_ticket))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/v1/config",
    tag = "config",
    responses(
        (status = 200, description = "Konfigurasi remote & feature flag V1", body = PublicConfigDto)
    )
)]
async fn get_config(State(state): State<TrustOpsRouterState>) -> AppResult<Json<PublicConfigDto>> {
    let cfg = state.service.get_public_config().await?;
    Ok(Json(cfg))
}

#[utoipa::path(
    post,
    path = "/v1/uploads/presign",
    tag = "uploads",
    request_body = PresignUploadBody,
    responses(
        (status = 200, description = "URL pre-signed upload R2 berhasil dibuat", body = PresignUploadDto),
        (status = 400, description = "Format atau ukuran file tidak valid", body = ErrorResponse)
    )
)]
async fn presign_upload(
    State(state): State<TrustOpsRouterState>,
    user: AuthUser,
    Json(body): Json<PresignUploadBody>,
) -> AppResult<Json<PresignUploadDto>> {
    let res = state
        .service
        .presign_upload(
            user.account_id,
            &body.purpose,
            &body.content_type,
            body.size_bytes,
        )
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/v1/uploads/{id}/confirm",
    tag = "uploads",
    params(("id" = Uuid, Path, description = "ID objek media")),
    responses(
        (status = 200, description = "Status media diubah ke READY", body = UploadConfirmDto),
        (status = 403, description = "Akses ditolak untuk non-pemilik", body = ErrorResponse)
    )
)]
async fn confirm_upload(
    State(state): State<TrustOpsRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<UploadConfirmDto>> {
    state.service.confirm_upload(user.account_id, id).await?;
    Ok(Json(UploadConfirmDto {
        media_id: id,
        status: "READY",
    }))
}

#[utoipa::path(
    get,
    path = "/v1/uploads/{id}/url",
    tag = "uploads",
    params(("id" = Uuid, Path, description = "ID objek media")),
    responses(
        (status = 200, description = "Signed URL download sementara (hanya pemilik atau admin)", body = SignedDownloadDto),
        (status = 403, description = "Non-pemilik dilarang mengunduh KTP/media privat", body = ErrorResponse)
    )
)]
async fn get_upload_url(
    State(state): State<TrustOpsRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<SignedDownloadDto>> {
    let res = state.service.signed_download_url(&user, id).await?;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/v1/customer/diagnosis",
    tag = "ai_diagnosis",
    request_body = DiagnosisBody,
    responses(
        (status = 200, description = "Rekomendasi layanan dari AI Gemini Flash-Lite atau rule fallback", body = DiagnosisSessionDto),
        (status = 409, description = "Batas 2 giliran konsultasi AI tercapai", body = ErrorResponse)
    )
)]
async fn customer_diagnosis(
    State(state): State<TrustOpsRouterState>,
    user: AuthUser,
    Json(body): Json<DiagnosisBody>,
) -> AppResult<Json<DiagnosisSessionDto>> {
    let res = state
        .service
        .diagnose_customer_complaint(user.account_id, body.session_id, &body.complaint)
        .await?;
    Ok(Json(res))
}

fn require_support(user: &AuthUser) -> AppResult<()> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA", "CS"])
}

#[utoipa::path(get, path = "/v1/admin/support-tickets", tag = "admin_support",
    responses((status = 200, description = "Yang belum dijawab lebih dulu, soal keamanan paling atas", body = [Ticket])))]
async fn list_tickets(
    State(state): State<TrustOpsRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<Ticket>>> {
    require_support(&user)?;
    Ok(Json(support::list_queue(&state.service.pool).await?))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReplyBody {
    pub reply: String,
}

#[utoipa::path(post, path = "/v1/admin/support-tickets/{id}/reply", tag = "admin_support",
    params(("id" = Uuid, Path, description = "ID laporan")), request_body = ReplyBody,
    responses((status = 200, description = "Jawaban dikirim dan laporannya ditutup", body = Ticket)))]
async fn reply_ticket(
    State(state): State<TrustOpsRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<ReplyBody>,
) -> AppResult<Json<Ticket>> {
    require_support(&user)?;
    let ticket = support::reply(&state.service.pool, user.account_id, id, &body.reply).await?;
    Ok(Json(ticket))
}
