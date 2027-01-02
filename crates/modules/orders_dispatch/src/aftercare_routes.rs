//! Meja kerja admin untuk klaim garansi dan laporan kerusakan.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use identity::AuthUser;
use serde::Deserialize;
use shared::AppResult;
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::{
    damage::{self, DamageReview},
    routes::OrdersRouterState,
    warranty::{self, ClaimReview},
    watch::{self, StuckOrder},
};

#[derive(OpenApi)]
#[openapi(
    paths(list_claims, settle_claim, list_damage, reject_damage, list_stuck),
    components(schemas(ClaimReview, DamageReview, StuckOrder, DecisionBody))
)]
pub struct AftercareApiDoc;

pub(crate) fn router() -> Router<OrdersRouterState> {
    Router::new()
        .route("/admin/warranty", get(list_claims))
        .route("/admin/warranty/{id}/resolve", post(settle_claim))
        .route("/admin/stuck-orders", get(list_stuck))
        .route("/admin/damage-reports", get(list_damage))
        .route("/admin/damage-reports/{id}/reject", post(reject_damage))
}

fn require_support(user: &AuthUser) -> AppResult<()> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA", "CS"])
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DecisionBody {
    /// Dibaca pelanggan dan mitra.
    pub note: String,
}

#[utoipa::path(get, path = "/v1/admin/warranty", tag = "admin_aftercare",
    responses((status = 200, description = "Klaim yang masih berjalan, yang dieskalasi lebih dulu", body = [ClaimReview])))]
async fn list_claims(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<ClaimReview>>> {
    require_support(&user)?;
    let claims = warranty::list_claim_reviews(&state.service.pool).await?;
    Ok(Json(claims))
}

#[utoipa::path(post, path = "/v1/admin/warranty/{id}/resolve", tag = "admin_aftercare",
    params(("id" = Uuid, Path, description = "ID klaim")), request_body = DecisionBody,
    responses((status = 204, description = "Klaim diputuskan dan dikabarkan")))]
async fn settle_claim(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<DecisionBody>,
) -> AppResult<StatusCode> {
    require_support(&user)?;
    warranty::settle_claim(&state.service.pool, user.account_id, id, &body.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/v1/admin/damage-reports", tag = "admin_aftercare",
    responses((status = 200, description = "Laporan yang menunggu keputusan", body = [DamageReview])))]
async fn list_damage(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<DamageReview>>> {
    require_support(&user)?;
    let reports = damage::list_damage_reviews(&state.service.pool).await?;
    Ok(Json(reports))
}

#[utoipa::path(post, path = "/v1/admin/damage-reports/{id}/reject", tag = "admin_aftercare",
    params(("id" = Uuid, Path, description = "ID laporan")), request_body = DecisionBody,
    responses((status = 204, description = "Laporan ditutup tanpa ganti rugi")))]
async fn reject_damage(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<DecisionBody>,
) -> AppResult<StatusCode> {
    require_support(&user)?;
    damage::reject_damage(&state.service.pool, user.account_id, id, &body.note).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/v1/admin/stuck-orders", tag = "admin_aftercare",
    responses((status = 200, description = "Pesanan macet dan tagihan yang menunggak", body = [StuckOrder])))]
async fn list_stuck(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<StuckOrder>>> {
    require_support(&user)?;
    let orders = watch::list_stuck_orders(&state.service.pool).await?;
    Ok(Json(orders))
}
