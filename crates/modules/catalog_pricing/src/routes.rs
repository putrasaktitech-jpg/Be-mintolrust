use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, Path, Query, State},
    http::StatusCode,
    routing::{get, patch, post},
};
use identity::{AuthUser, JwtKeys};
use serde::{Deserialize, Serialize};
use shared::{AppResult, ErrorResponse};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::{
    diagnosis::{DemandSummary, summarize_demands},
    maps_service::{
        MapsProxyService, MapsReverseDto, MapsRouteDto, MapsSearchDto, PlaceSuggestionDto,
    },
    promos::{PromoReport, PromoSwitch, list_promo_reports, switch_promo},
    service::{
        CatalogCategoryDto, CatalogService, CatalogServiceDto, QuoteDto, QuoteRequestInput,
        ServiceVariantDto, WilayahDistrictDto,
    },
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
        create_service_demand,
        list_demands,
        list_admin_promos,
        switch_admin_promo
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
        DemandSummary,
        PromoReport,
        PromoSwitch,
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
        .route("/admin/demands", get(list_demands))
        .route("/admin/promos", get(list_admin_promos))
        .route("/admin/promos/{id}", patch(switch_admin_promo))
        .route("/promos/claim", post(claim_promo))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
pub struct MapsSearchQuery {
    pub q: String,
    pub session_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MapsReverseQuery {
    pub lat: f64,
    pub lng: f64,
}

#[derive(Debug, Deserialize)]
pub struct MapsRouteQuery {
    pub origin_lat: f64,
    pub origin_lng: f64,
    pub dest_lat: f64,
    pub dest_lng: f64,
}

#[derive(OpenApi)]
#[openapi(
    paths(maps_search, maps_reverse, maps_route),
    components(schemas(
        MapsSearchDto,
        PlaceSuggestionDto,
        MapsReverseDto,
        MapsRouteDto,
        ErrorResponse
    ))
)]
pub struct MapsApiDoc;

pub fn maps_router(service: Arc<MapsProxyService>) -> Router {
    Router::new()
        .route("/maps/search", get(maps_search))
        .route("/maps/reverse", get(maps_reverse))
        .route("/maps/route", get(maps_route))
        .with_state(service)
}

#[utoipa::path(
    get,
    path = "/v1/maps/search",
    tag = "maps",
    params(
        ("q" = String, Query, description = "Kata kunci pencarian alamat"),
        ("session_token" = Option<String>, Query, description = "Google Places session token")
    ),
    responses(
        (status = 200, description = "Saran alamat (cached via Redis)", body = MapsSearchDto)
    )
)]
async fn maps_search(
    State(service): State<Arc<MapsProxyService>>,
    Query(query): Query<MapsSearchQuery>,
) -> AppResult<Json<MapsSearchDto>> {
    let res = service
        .search_places(&query.q, query.session_token.as_deref())
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/v1/maps/reverse",
    tag = "maps",
    params(
        ("lat" = f64, Query, description = "Latitude"),
        ("lng" = f64, Query, description = "Longitude")
    ),
    responses(
        (status = 200, description = "Alamat & kode kecamatan BPS (cached via Redis + PostGIS)", body = MapsReverseDto)
    )
)]
async fn maps_reverse(
    State(service): State<Arc<MapsProxyService>>,
    Query(query): Query<MapsReverseQuery>,
) -> AppResult<Json<MapsReverseDto>> {
    let res = service.reverse_geocode(query.lat, query.lng).await?;
    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/v1/maps/route",
    tag = "maps",
    params(
        ("origin_lat" = f64, Query, description = "Latitude asal"),
        ("origin_lng" = f64, Query, description = "Longitude asal"),
        ("dest_lat" = f64, Query, description = "Latitude tujuan"),
        ("dest_lng" = f64, Query, description = "Longitude tujuan")
    ),
    responses(
        (status = 200, description = "Jarak dan estimasi waktu tempuh (cached via Redis)", body = MapsRouteDto)
    )
)]
async fn maps_route(
    State(service): State<Arc<MapsProxyService>>,
    Query(query): Query<MapsRouteQuery>,
) -> AppResult<Json<MapsRouteDto>> {
    let res = service
        .compute_route(
            query.origin_lat,
            query.origin_lng,
            query.dest_lat,
            query.dest_lng,
        )
        .await?;
    Ok(Json(res))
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

#[utoipa::path(get, path = "/v1/admin/demands", tag = "catalog_pricing",
    responses((status = 200, description = "Jasa yang dicari tetapi belum tersedia", body = [DemandSummary])))]
async fn list_demands(
    State(state): State<CatalogRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<DemandSummary>>> {
    user.require_admin_role(&["SUPERADMIN", "OPS_MITRA", "CS"])?;
    Ok(Json(summarize_demands(&state.service.pool).await?))
}

#[utoipa::path(get, path = "/v1/admin/promos", tag = "catalog_pricing",
    responses((status = 200, description = "Promo umum dan pemakaiannya", body = [PromoReport])))]
async fn list_admin_promos(
    State(state): State<CatalogRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<PromoReport>>> {
    user.require_admin_role(&["SUPERADMIN", "FINANCE"])?;
    Ok(Json(list_promo_reports(&state.service.pool).await?))
}

#[utoipa::path(patch, path = "/v1/admin/promos/{id}", tag = "catalog_pricing",
    request_body = PromoSwitch,
    responses((status = 204, description = "Promo dinyalakan atau dimatikan")))]
async fn switch_admin_promo(
    State(state): State<CatalogRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<PromoSwitch>,
) -> AppResult<StatusCode> {
    user.require_admin_role(&["SUPERADMIN", "FINANCE"])?;
    switch_promo(&state.service.pool, id, body.is_active).await?;
    Ok(StatusCode::NO_CONTENT)
}
