use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, Path, State},
    routing::{delete, get, post},
};
use chrono::NaiveDate;
use identity::{AuthUser, JwtKeys};
use serde::{Deserialize, Serialize};
use shared::{AppResult, ErrorResponse};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::{
    posts::{self, NewPost},
    repo::WorkScheduleUpdate,
    review_routes,
    service::{
        BankAccountDto, KrayoImportSummaryDto, KrayoTechnicianImportItem, MitraProfileDto,
        MitraRegistrationInput, PartnerService, QualificationDto, to_mitra_dto,
    },
};

#[derive(Clone)]
pub struct PartnerRouterState {
    pub service: Arc<PartnerService>,
    pub jwt: JwtKeys,
}

impl FromRef<PartnerRouterState> for JwtKeys {
    fn from_ref(state: &PartnerRouterState) -> Self {
        state.jwt.clone()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SkckBody {
    pub skck_r2_key: String,
    pub is_receipt: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AcceptTermsBody {
    pub phone: String,
    pub terms_version: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateWorkBody {
    pub work_days: Vec<i32>,
    pub work_start: i32,
    pub work_end: i32,
    pub off_from: Option<NaiveDate>,
    pub off_until: Option<NaiveDate>,
    pub district_code: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdatePayoutAccountBody {
    pub pin: String,
    pub bank_code: String,
    pub account_number: String,
    pub holder_name: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SelfieBody {
    pub selfie_r2_key: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OnlineToggleBody {
    pub is_online: bool,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ImportKrayoBody {
    pub technicians: Vec<KrayoTechnicianImportItem>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PartnerOkDto {
    pub message: String,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        get_registration,
        submit_registration,
        submit_skck,
        accept_terms,
        get_work,
        update_work,
        update_payout_account,
        list_qualifications,
        submit_selfie,
        toggle_online,
        admin_import_krayo,
        admin_approve_mitra,
        admin_reject_mitra,
        admin_create_post,
        admin_archive_post
    ),
    components(schemas(
        MitraRegistrationInput,
        MitraProfileDto,
        SkckBody,
        AcceptTermsBody,
        UpdateWorkBody,
        UpdatePayoutAccountBody,
        BankAccountDto,
        QualificationDto,
        SelfieBody,
        OnlineToggleBody,
        ImportKrayoBody,
        KrayoTechnicianImportItem,
        KrayoImportSummaryDto,
        RejectBody,
        NewPost,
        PostCreatedDto,
        PartnerOkDto,
        ErrorResponse
    ))
)]
pub struct PartnerApiDoc;

pub fn router(service: Arc<PartnerService>, jwt: JwtKeys) -> Router {
    let state = PartnerRouterState { service, jwt };

    Router::new()
        .route(
            "/mitra/registration",
            get(get_registration).post(submit_registration),
        )
        .route("/mitra/skck", post(submit_skck))
        .route("/mitra/terms/accept", post(accept_terms))
        .route("/mitra/work", get(get_work).patch(update_work))
        .route("/mitra/work/payout-account", post(update_payout_account))
        .route("/mitra/qualifications", get(list_qualifications))
        .route("/mitra/selfie", post(submit_selfie))
        .route("/mitra/online", post(toggle_online))
        .route("/admin/mitras/import-krayo", post(admin_import_krayo))
        .route("/admin/mitras/{id}/approve", post(admin_approve_mitra))
        .route("/admin/mitras/{id}/reject", post(admin_reject_mitra))
        .merge(review_routes::router())
        .route("/admin/mitra-posts", post(admin_create_post))
        .route("/admin/mitra-posts/{id}", delete(admin_archive_post))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/v1/mitra/registration",
    tag = "partner",
    responses(
        (status = 200, description = "Status pendaftaran mitra", body = MitraProfileDto)
    )
)]
async fn get_registration(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
) -> AppResult<Json<MitraProfileDto>> {
    let profile = state.service.get_registration(user.account_id).await?;
    Ok(Json(profile))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/registration",
    tag = "partner",
    request_body = MitraRegistrationInput,
    responses(
        (status = 200, description = "Pendaftaran dan e-KYC mitra diproses", body = MitraProfileDto),
        (status = 400, description = "Format NIK atau dokumen tidak valid", body = ErrorResponse),
        (status = 409, description = "NIK sudah terdaftar pada mitra lain", body = ErrorResponse)
    )
)]
async fn submit_registration(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<MitraRegistrationInput>,
) -> AppResult<Json<MitraProfileDto>> {
    let profile = state
        .service
        .submit_registration_with_ekyc(user.account_id, &body)
        .await?;
    Ok(Json(profile))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/skck",
    tag = "partner",
    request_body = SkckBody,
    responses(
        (status = 200, description = "SKCK atau resi tercatat", body = PartnerOkDto)
    )
)]
async fn submit_skck(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<SkckBody>,
) -> AppResult<Json<PartnerOkDto>> {
    state
        .service
        .submit_skck(user.account_id, &body.skck_r2_key, body.is_receipt)
        .await?;
    Ok(Json(PartnerOkDto {
        message: "Dokumen SKCK berhasil disimpan.".to_owned(),
    }))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/terms/accept",
    tag = "partner",
    request_body = AcceptTermsBody,
    responses(
        (status = 200, description = "S&K mitra disetujui dan akun tertaut", body = MitraProfileDto)
    )
)]
async fn accept_terms(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<AcceptTermsBody>,
) -> AppResult<Json<MitraProfileDto>> {
    let profile = state
        .service
        .accept_terms_and_link_by_phone(user.account_id, &body.phone, &body.terms_version)
        .await?;
    Ok(Json(profile))
}

#[utoipa::path(
    get,
    path = "/v1/mitra/work",
    tag = "partner",
    responses(
        (status = 200, description = "Jadwal dan wilayah kerja mitra", body = MitraProfileDto)
    )
)]
async fn get_work(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
) -> AppResult<Json<MitraProfileDto>> {
    let profile = state.service.get_work(user.account_id).await?;
    Ok(Json(profile))
}

#[utoipa::path(
    patch,
    path = "/v1/mitra/work",
    tag = "partner",
    request_body = UpdateWorkBody,
    responses(
        (status = 200, description = "Jadwal kerja diperbarui", body = MitraProfileDto)
    )
)]
async fn update_work(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<UpdateWorkBody>,
) -> AppResult<Json<MitraProfileDto>> {
    let profile = state
        .service
        .update_work(
            user.account_id,
            &WorkScheduleUpdate {
                work_days: &body.work_days,
                work_start: body.work_start,
                work_end: body.work_end,
                off_from: body.off_from,
                off_until: body.off_until,
                district_code: body.district_code.as_deref(),
            },
        )
        .await?;
    Ok(Json(profile))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/work/payout-account",
    tag = "partner",
    request_body = UpdatePayoutAccountBody,
    responses(
        (status = 200, description = "Rekening diperbarui dengan cooldown pengamanan 24 jam", body = BankAccountDto),
        (status = 400, description = "PIN atau data rekening tidak valid", body = ErrorResponse)
    )
)]
async fn update_payout_account(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<UpdatePayoutAccountBody>,
) -> AppResult<Json<BankAccountDto>> {
    let bank = state
        .service
        .update_payout_account(
            user.account_id,
            &body.pin,
            &body.bank_code,
            &body.account_number,
            &body.holder_name,
        )
        .await?;
    Ok(Json(bank))
}

#[utoipa::path(
    get,
    path = "/v1/mitra/qualifications",
    tag = "partner",
    responses(
        (status = 200, description = "Daftar kualifikasi kategori mitra", body = [QualificationDto])
    )
)]
async fn list_qualifications(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<QualificationDto>>> {
    let items = state.service.list_qualifications(user.account_id).await?;
    Ok(Json(items))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/selfie",
    tag = "partner",
    request_body = SelfieBody,
    responses(
        (status = 200, description = "Swafoto kehadiran dicatat", body = MitraProfileDto)
    )
)]
async fn submit_selfie(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<SelfieBody>,
) -> AppResult<Json<MitraProfileDto>> {
    let profile = state
        .service
        .record_selfie(user.account_id, &body.selfie_r2_key)
        .await?;
    Ok(Json(profile))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/online",
    tag = "partner",
    request_body = OnlineToggleBody,
    responses(
        (status = 200, description = "Status online mitra diperbarui", body = MitraProfileDto),
        (status = 409, description = "Swafoto segar <12 jam diperlukan sebelum online", body = ErrorResponse)
    )
)]
async fn toggle_online(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<OnlineToggleBody>,
) -> AppResult<Json<MitraProfileDto>> {
    let coords = match (body.lat, body.lng) {
        (Some(lat), Some(lng)) => Some((lat, lng)),
        _ => None,
    };
    let profile = state
        .service
        .set_online(user.account_id, body.is_online, coords)
        .await?;
    Ok(Json(profile))
}

#[utoipa::path(
    post,
    path = "/v1/admin/mitras/import-krayo",
    tag = "admin_partner",
    request_body = ImportKrayoBody,
    responses(
        (status = 200, description = "Impor batch teknisi Krayo selesai secara idempoten", body = KrayoImportSummaryDto),
        (status = 403, description = "Khusus admin", body = ErrorResponse)
    )
)]
async fn admin_import_krayo(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<ImportKrayoBody>,
) -> AppResult<Json<KrayoImportSummaryDto>> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA"])?;
    let summary = state
        .service
        .import_krayo_technicians(&body.technicians)
        .await?;
    Ok(Json(summary))
}

#[utoipa::path(
    post,
    path = "/v1/admin/mitras/{id}/approve",
    tag = "admin_partner",
    params(("id" = Uuid, Path, description = "ID mitra")),
    responses(
        (status = 200, description = "Mitra diaktifkan (ACTIVE)", body = MitraProfileDto),
        (status = 403, description = "Khusus admin", body = ErrorResponse)
    )
)]
async fn admin_approve_mitra(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MitraProfileDto>> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA"])?;
    let mitra = state.service.approve(user.account_id, id).await?;
    Ok(Json(to_mitra_dto(mitra)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/mitras/{id}/reject",
    tag = "admin_partner",
    params(("id" = Uuid, Path, description = "ID mitra")),
    request_body = RejectBody,
    responses(
        (status = 200, description = "Dikembalikan ke mitra untuk diperbaiki", body = MitraProfileDto),
        (status = 403, description = "Khusus admin", body = ErrorResponse)
    )
)]
async fn admin_reject_mitra(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<RejectBody>,
) -> AppResult<Json<MitraProfileDto>> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA"])?;
    let mitra = state
        .service
        .reject(user.account_id, id, &body.reason)
        .await?;
    Ok(Json(to_mitra_dto(mitra)))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RejectBody {
    /// Dibaca mitra di aplikasinya.
    pub reason: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PostCreatedDto {
    pub id: Uuid,
}

#[utoipa::path(
    post,
    path = "/v1/admin/mitra-posts",
    tag = "admin_partner",
    request_body = NewPost,
    responses(
        (status = 200, description = "Kabar tampil di aplikasi semua mitra", body = PostCreatedDto),
        (status = 403, description = "Khusus admin", body = ErrorResponse)
    )
)]
async fn admin_create_post(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Json(body): Json<NewPost>,
) -> AppResult<Json<PostCreatedDto>> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA"])?;
    let id = posts::create_post(&state.service.pool, user.account_id, &body).await?;
    Ok(Json(PostCreatedDto { id }))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/mitra-posts/{id}",
    tag = "admin_partner",
    params(("id" = Uuid, Path, description = "ID kabar")),
    responses(
        (status = 200, description = "Kabar tidak tampil lagi", body = PartnerOkDto),
        (status = 403, description = "Khusus admin", body = ErrorResponse)
    )
)]
async fn admin_archive_post(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<PartnerOkDto>> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA"])?;
    posts::archive_post(&state.service.pool, id).await?;
    Ok(Json(PartnerOkDto {
        message: "Kabar diarsipkan.".to_owned(),
    }))
}
