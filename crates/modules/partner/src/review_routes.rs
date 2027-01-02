//! Meja kerja admin mitra: video keahlian, sanksi jasa, dan jeda tawaran.

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use identity::AuthUser;
use serde::Deserialize;
use shared::AppResult;
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::{
    offer_penalties::{self, OfferPenalty},
    routes::{PartnerOkDto, PartnerRouterState},
    service_quality::{self, SanctionDecision, SanctionReview},
    skill_reviews::{self, ReviewedService, VideoDecision, VideoReview, VideoReviewItem},
};

#[derive(OpenApi)]
#[openapi(
    paths(
        list_videos,
        open_video,
        decide_video,
        list_sanctions,
        decide_sanction,
        list_penalties,
        decide_penalty
    ),
    components(schemas(
        VideoReviewItem,
        VideoReview,
        ReviewedService,
        VideoDecision,
        VideoDecisionBody,
        SanctionReview,
        SanctionDecision,
        SanctionBody,
        OfferPenalty,
        PenaltyBody
    ))
)]
pub struct PartnerReviewApiDoc;

pub(crate) fn router() -> Router<PartnerRouterState> {
    Router::new()
        .route("/admin/skill-videos", get(list_videos))
        .route("/admin/skill-videos/{id}", get(open_video))
        .route("/admin/skill-videos/{id}/decision", post(decide_video))
        .route("/admin/service-sanctions", get(list_sanctions))
        .route(
            "/admin/mitras/{id}/services/{code}/decision",
            post(decide_sanction),
        )
        .route("/admin/offer-penalties", get(list_penalties))
        .route("/admin/offer-penalties/{id}/decision", post(decide_penalty))
}

fn saved() -> PartnerOkDto {
    PartnerOkDto {
        message: "Keputusan disimpan.".to_owned(),
    }
}

fn require_reviewer(user: &AuthUser) -> AppResult<()> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA"])
}

#[utoipa::path(get, path = "/v1/admin/skill-videos", tag = "admin_partner",
    responses((status = 200, description = "Video yang menunggu diperiksa", body = [VideoReviewItem])))]
async fn list_videos(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<VideoReviewItem>>> {
    require_reviewer(&user)?;
    let items = skill_reviews::list_video_reviews(&state.service.pool).await?;
    Ok(Json(items))
}

#[utoipa::path(get, path = "/v1/admin/skill-videos/{id}", tag = "admin_partner",
    params(("id" = Uuid, Path, description = "ID video")),
    responses((status = 200, description = "Video dan pembandingnya (pembukaan tercatat)", body = VideoReview)))]
async fn open_video(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<VideoReview>> {
    require_reviewer(&user)?;
    let review = state.service.open_video_review(user.account_id, id).await?;
    Ok(Json(review))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct VideoDecisionBody {
    pub decision: VideoDecision,
    /// Jasa yang terbukti; wajib saat menyetujui.
    #[serde(default)]
    pub services: Vec<String>,
    /// Dibaca mitra.
    pub reason: String,
}

#[utoipa::path(post, path = "/v1/admin/skill-videos/{id}/decision", tag = "admin_partner",
    params(("id" = Uuid, Path, description = "ID video")), request_body = VideoDecisionBody,
    responses((status = 200, description = "Keputusan disimpan dan dikabarkan", body = PartnerOkDto)))]
async fn decide_video(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<VideoDecisionBody>,
) -> AppResult<Json<PartnerOkDto>> {
    require_reviewer(&user)?;
    let service = &state.service;
    service
        .decide_video(
            user.account_id,
            id,
            body.decision,
            &body.services,
            &body.reason,
        )
        .await?;
    Ok(Json(saved()))
}

#[utoipa::path(get, path = "/v1/admin/service-sanctions", tag = "admin_partner",
    responses((status = 200, description = "Sanksi jasa yang menunggu keputusan", body = [SanctionReview])))]
async fn list_sanctions(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<SanctionReview>>> {
    require_reviewer(&user)?;
    let items = service_quality::list_sanction_reviews(&state.service.pool).await?;
    Ok(Json(items))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SanctionBody {
    pub decision: SanctionDecision,
    pub reason: String,
}

#[utoipa::path(post, path = "/v1/admin/mitras/{id}/services/{code}/decision", tag = "admin_partner",
    params(("id" = Uuid, Path, description = "ID mitra"), ("code" = String, Path, description = "Kode jasa")),
    request_body = SanctionBody,
    responses((status = 200, description = "Keputusan disimpan dan dikabarkan", body = PartnerOkDto)))]
async fn decide_sanction(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Path((id, code)): Path<(Uuid, String)>,
    Json(body): Json<SanctionBody>,
) -> AppResult<Json<PartnerOkDto>> {
    require_reviewer(&user)?;
    service_quality::decide_sanction(
        &state.service.pool,
        user.account_id,
        id,
        &code,
        body.decision,
        &body.reason,
    )
    .await?;
    Ok(Json(saved()))
}

#[utoipa::path(get, path = "/v1/admin/offer-penalties", tag = "admin_partner",
    responses((status = 200, description = "Jeda tawaran yang menunggu keputusan", body = [OfferPenalty])))]
async fn list_penalties(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<OfferPenalty>>> {
    require_reviewer(&user)?;
    let items = offer_penalties::list_penalty_reviews(&state.service.pool).await?;
    Ok(Json(items))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PenaltyBody {
    /// `true` mencabut jedanya.
    pub lift: bool,
    pub note: String,
}

#[utoipa::path(post, path = "/v1/admin/offer-penalties/{id}/decision", tag = "admin_partner",
    params(("id" = Uuid, Path, description = "ID jeda")), request_body = PenaltyBody,
    responses((status = 200, description = "Keputusan disimpan dan dikabarkan", body = PartnerOkDto)))]
async fn decide_penalty(
    State(state): State<PartnerRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<PenaltyBody>,
) -> AppResult<Json<PartnerOkDto>> {
    require_reviewer(&user)?;
    let pool = &state.service.pool;
    offer_penalties::decide_penalty(pool, user.account_id, id, body.lift, &body.note).await?;
    Ok(Json(saved()))
}
