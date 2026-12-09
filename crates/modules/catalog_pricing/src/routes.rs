use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, Query, State},
    routing::{get, post},
};
use identity::{AuthUser, JwtKeys};
use serde::{Deserialize, Serialize};
use shared::{AppResult, ErrorResponse};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::service::{
    CatalogCategoryDto, CatalogService, CatalogServiceDto, QuoteDto, QuoteRequestInput,
    ServiceVariantDto, WilayahDistrictDto,
};

#[derive(Clone)]
pub struct CatalogRouterState {
    pub service: Arc<CatalogService>,
    pub jwt: JwtKeys,
}

impl FromRef<CatalogRouterState> for JwtKeys {
    fn from_ref(state: &CatalogRouterState) -> Self {
        state.jwt.clone()
    }
}

#[derive(Debug, Deserialize)]
pub struct ServicesQuery {
    pub active_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct WilayahQuery {
    pub q: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QuoteGetQuery {
    pub service_code: String,
    pub variant_code: Option<String>,
    pub units: Option<i32>,
    pub promo_code: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ClaimPromoBody {
    pub code: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ServiceDemandBody {
    pub service_code: String,
    pub district_code: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DemandCreatedDto {
    pub id: Uuid,
    pub message: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PromoClaimedDto {
    pub message: String,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        list_services,
        list_categories,
        list_wilayah,
        quote_post,
        quote_get,
        claim_promo,
        create_service_demand
    ),
    components(schemas(
        CatalogServiceDto,
        ServiceVariantDto,
        CatalogCategoryDto,
        WilayahDistrictDto,
        QuoteRequestInput,
        crate::service::QuoteItemInput,
        QuoteDto,
        ClaimPromoBody,
        ServiceDemandBody,
        DemandCreatedDto,
        PromoClaimedDto,
        ErrorResponse
    ))
)]
pub struct CatalogApiDoc;

pub fn router(service: Arc<CatalogService>, jwt: JwtKeys) -> Router {
    let state = CatalogRouterState { service, jwt };

    Router::new()
        .route("/catalog/services", get(list_services))
        .route("/catalog/categories", get(list_categories))
        .route("/catalog/wilayah", get(list_wilayah))
        .route("/customer/quote", get(quote_get).post(quote_post))
        .route("/customer/service-demands", post(create_service_demand))
        .route("/promos/claim", post(claim_promo))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/v1/catalog/services",
    tag = "catalog_pricing",
    params(("active_only" = Option<bool>, Query, description = "Tampilkan hanya layanan aktif")),
    responses(
        (status = 200, description = "Daftar layanan dan varian tarif", body = [CatalogServiceDto])
    )
)]
async fn list_services(
    State(state): State<CatalogRouterState>,
    Query(query): Query<ServicesQuery>,
) -> AppResult<Json<Vec<CatalogServiceDto>>> {
    let items = state
        .service
        .list_services(query.active_only.unwrap_or(true))
        .await?;
    Ok(Json(items))
}

#[utoipa::path(
    get,
    path = "/v1/catalog/categories",
    tag = "catalog_pricing",
    responses(
        (status = 200, description = "Daftar kategori layanan V1", body = [CatalogCategoryDto])
    )
)]
async fn list_categories(
    State(state): State<CatalogRouterState>,
) -> AppResult<Json<Vec<CatalogCategoryDto>>> {
    let items = state.service.list_categories().await?;
    Ok(Json(items))
}

#[utoipa::path(
    get,
    path = "/v1/catalog/wilayah",
    tag = "catalog_pricing",
    params(("q" = Option<String>, Query, description = "Kata kunci kecamatan/kota")),
    responses(
        (status = 200, description = "Daftar wilayah kecamatan terdaftar", body = [WilayahDistrictDto])
    )
)]
async fn list_wilayah(
    State(state): State<CatalogRouterState>,
    Query(query): Query<WilayahQuery>,
) -> AppResult<Json<Vec<WilayahDistrictDto>>> {
    let items = state.service.list_wilayah(query.q.as_deref()).await?;
    Ok(Json(items))
}

#[utoipa::path(
    get,
    path = "/v1/customer/quote",
    tag = "catalog_pricing",
    params(
        ("service_code" = String, Query, description = "Kode layanan"),
        ("variant_code" = Option<String>, Query, description = "Kode varian"),
        ("units" = Option<i32>, Query, description = "Jumlah unit"),
        ("promo_code" = Option<String>, Query, description = "Kode promo opsional")
    ),
    responses(
        (status = 200, description = "Simulasi total tagihan terkunci", body = QuoteDto)
    )
)]
async fn quote_get(
    State(state): State<CatalogRouterState>,
    Query(q): Query<QuoteGetQuery>,
) -> AppResult<Json<QuoteDto>> {
    let req = QuoteRequestInput {
        service_code: q.service_code,
        variant_code: q.variant_code,
        units: q.units,
        items: None,
        promo_code: q.promo_code,
    };
    let quote = state.service.calculate_quote(&req).await?;
    Ok(Json(quote))
}

#[utoipa::path(
    post,
    path = "/v1/customer/quote",
    tag = "catalog_pricing",
    request_body = QuoteRequestInput,
    responses(
        (status = 200, description = "Simulasi total tagihan terkunci (mendukung multi-item)", body = QuoteDto),
        (status = 409, description = "Promo melanggar guardrail margin atau kuota habis", body = ErrorResponse)
    )
)]
async fn quote_post(
    State(state): State<CatalogRouterState>,
    Json(body): Json<QuoteRequestInput>,
) -> AppResult<Json<QuoteDto>> {
    let quote = state.service.calculate_quote(&body).await?;
    Ok(Json(quote))
}

#[utoipa::path(
    post,
    path = "/v1/promos/claim",
    tag = "catalog_pricing",
    request_body = ClaimPromoBody,
    responses(
        (status = 200, description = "Promo berhasil diklaim", body = PromoClaimedDto)
    )
)]
async fn claim_promo(
    State(state): State<CatalogRouterState>,
    user: AuthUser,
    Json(body): Json<ClaimPromoBody>,
) -> AppResult<Json<PromoClaimedDto>> {
    state
        .service
        .claim_promo(user.account_id, &body.code)
        .await?;
    Ok(Json(PromoClaimedDto {
        message: "Promo berhasil disimpan ke akunmu.".to_owned(),
    }))
}

#[utoipa::path(
    post,
    path = "/v1/customer/service-demands",
    tag = "catalog_pricing",
    request_body = ServiceDemandBody,
    responses(
        (status = 200, description = "Permintaan notifikasi layanan tercatat", body = DemandCreatedDto)
    )
)]
async fn create_service_demand(
    State(state): State<CatalogRouterState>,
    user: AuthUser,
    Json(body): Json<ServiceDemandBody>,
) -> AppResult<Json<DemandCreatedDto>> {
    let id = state
        .service
        .record_service_demand(user.account_id, &body.service_code, &body.district_code)
        .await?;
    Ok(Json(DemandCreatedDto {
        id,
        message: "Permintaanmu dicatat. Kami akan kabari begitu layanan buka di wilayahmu!"
            .to_owned(),
    }))
}
