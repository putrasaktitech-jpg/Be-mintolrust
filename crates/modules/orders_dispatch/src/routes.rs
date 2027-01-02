use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, Path, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::NaiveDate;
use identity::{AuthUser, JwtKeys};
use serde::{Deserialize, Serialize};
use shared::{AppResult, ErrorResponse, LatLng};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::{
    aftercare_routes,
    partner_jobs::Advance,
    service::{
        CreateOrderInput, CustomerOrderDto, MitraJobDto, OfferDto, OrderExtraDto, OrderPhotoDto,
        OrdersService,
    },
    warranty::{NewClaim, submit_claim},
};

#[derive(Clone)]
pub struct OrdersRouterState {
    pub service: Arc<OrdersService>,
    pub jwt: JwtKeys,
}

impl FromRef<OrdersRouterState> for JwtKeys {
    fn from_ref(state: &OrdersRouterState) -> Self {
        state.jwt.clone()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RescheduleBody {
    pub visit_date: NaiveDate,
    pub visit_slot: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DeclineOfferBody {
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AdvanceJobBody {
    pub start_code_4digit: Option<String>,
    /// Posisi HP mitra; wajib saat menandai sudah tiba tanpa kode.
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    /// Android melaporkan lokasinya dari aplikasi GPS palsu.
    #[serde(default)]
    pub mocked: bool,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct SafetyCancelBody {
    /// `GENDER_MISMATCH`, `UNSAFE_LOCATION` (bawaan), atau `HARASSMENT`.
    pub reason: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReleaseJobBody {
    pub reason: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct JobPhotoBody {
    pub kind: String,
    pub slot: String,
    pub r2_key: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ProposeExtraBody {
    pub description: String,
    pub amount_rp: i64,
    pub photo_r2_key: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RatingBody {
    pub stars: i32,
    pub kebersihan: i32,
    pub ketepatan: i32,
    pub komunikasi: i32,
    pub harga: i32,
    pub tags: Vec<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct WarrantyBody {
    pub description: String,
    /// ID foto dari `/v1/uploads` dengan tujuan `WARRANTY`.
    #[serde(default)]
    pub photo_media_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IdCreatedDto {
    pub id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrderMessageDto {
    pub message: String,
}

#[derive(OpenApi)]
#[openapi(
    paths(
        create_order,
        list_orders,
        get_order,
        cancel_order,
        reschedule_order,
        approve_extra,
        decline_extra,
        submit_rating,
        submit_warranty,
        list_offers,
        accept_offer,
        decline_offer,
        advance_job,
        release_job,
        no_show_job,
        safety_cancel_job,
        add_job_photo,
        propose_extra,
        withdraw_extra
    ),
    components(schemas(
        CreateOrderInput,
        CustomerOrderDto,
        MitraJobDto,
        OfferDto,
        OrderExtraDto,
        OrderPhotoDto,
        RescheduleBody,
        DeclineOfferBody,
        AdvanceJobBody,
        ReleaseJobBody,
        SafetyCancelBody,
        JobPhotoBody,
        ProposeExtraBody,
        RatingBody,
        WarrantyBody,
        IdCreatedDto,
        OrderMessageDto,
        ErrorResponse
    ))
)]
pub struct OrdersApiDoc;

pub fn router(service: Arc<OrdersService>, jwt: JwtKeys) -> Router {
    let state = OrdersRouterState { service, jwt };

    Router::new()
        .route("/customer/orders", get(list_orders).post(create_order))
        .route("/customer/orders/{id}", get(get_order))
        .route("/customer/orders/{id}/cancel", post(cancel_order))
        .route("/customer/orders/{id}/reschedule", post(reschedule_order))
        .route(
            "/customer/orders/{id}/extras/{extra_id}/approve",
            post(approve_extra),
        )
        .route(
            "/customer/orders/{id}/extras/{extra_id}/decline",
            post(decline_extra),
        )
        .route("/customer/orders/{id}/rating", post(submit_rating))
        .route("/customer/orders/{id}/warranty", post(submit_warranty))
        .route("/mitra/offers", get(list_offers))
        .route("/mitra/offers/{id}/accept", post(accept_offer))
        .route("/mitra/offers/{id}/decline", post(decline_offer))
        .route("/mitra/jobs/{id}/advance", post(advance_job))
        .route("/mitra/jobs/{id}/release", post(release_job))
        .route("/mitra/jobs/{id}/no-show", post(no_show_job))
        .route("/mitra/jobs/{id}/safety-cancel", post(safety_cancel_job))
        .route("/mitra/jobs/{id}/photos", post(add_job_photo))
        .route("/mitra/jobs/{id}/extras", post(propose_extra))
        .route(
            "/mitra/jobs/{id}/extras/{extra_id}/withdraw",
            post(withdraw_extra),
        )
        .merge(aftercare_routes::router())
        .with_state(state)
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders",
    tag = "orders_customer",
    request_body = CreateOrderInput,
    responses(
        (status = 201, description = "Order dibuat dan mencari mitra", body = CustomerOrderDto),
        (status = 409, description = "Tunggakan biaya pembatalan belum lunas", body = ErrorResponse)
    )
)]
async fn create_order(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Json(body): Json<CreateOrderInput>,
) -> AppResult<(StatusCode, Json<CustomerOrderDto>)> {
    let order = state.service.create_order(user.account_id, &body).await?;
    Ok((StatusCode::CREATED, Json(order)))
}

#[utoipa::path(
    get,
    path = "/v1/customer/orders",
    tag = "orders_customer",
    responses((status = 200, description = "Riwayat pesanan pelanggan", body = [CustomerOrderDto]))
)]
async fn list_orders(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<CustomerOrderDto>>> {
    let items = state.service.list_customer_orders(user.account_id).await?;
    Ok(Json(items))
}

#[utoipa::path(
    get,
    path = "/v1/customer/orders/{id}",
    tag = "orders_customer",
    params(("id" = Uuid, Path, description = "ID order")),
    responses((status = 200, description = "Detail order", body = CustomerOrderDto))
)]
async fn get_order(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<CustomerOrderDto>> {
    let order = state
        .service
        .get_customer_order(user.account_id, id)
        .await?;
    Ok(Json(order))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/cancel",
    tag = "orders_customer",
    params(("id" = Uuid, Path, description = "ID order")),
    responses((status = 200, description = "Pesanan dibatalkan", body = CustomerOrderDto))
)]
async fn cancel_order(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<CustomerOrderDto>> {
    let order = state
        .service
        .cancel_customer_order(user.account_id, id, None)
        .await?;
    Ok(Json(order))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/reschedule",
    tag = "orders_customer",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = RescheduleBody,
    responses((status = 200, description = "Jadwal kunjungan diubah", body = CustomerOrderDto))
)]
async fn reschedule_order(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<RescheduleBody>,
) -> AppResult<Json<CustomerOrderDto>> {
    let order = state
        .service
        .reschedule_customer_order(user.account_id, id, body.visit_date, &body.visit_slot)
        .await?;
    Ok(Json(order))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/extras/{extra_id}/approve",
    tag = "orders_customer",
    params(
        ("id" = Uuid, Path, description = "ID order"),
        ("extra_id" = Uuid, Path, description = "ID biaya tambahan")
    ),
    responses((status = 200, description = "Biaya tambahan disetujui", body = CustomerOrderDto))
)]
async fn approve_extra(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path((id, extra_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<CustomerOrderDto>> {
    let order = state
        .service
        .approve_customer_extra(user.account_id, id, extra_id)
        .await?;
    Ok(Json(order))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/extras/{extra_id}/decline",
    tag = "orders_customer",
    params(
        ("id" = Uuid, Path, description = "ID order"),
        ("extra_id" = Uuid, Path, description = "ID biaya tambahan")
    ),
    responses((status = 200, description = "Biaya tambahan ditolak", body = OrderExtraDto))
)]
async fn decline_extra(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path((id, extra_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<OrderExtraDto>> {
    let extra = state
        .service
        .decline_customer_extra(user.account_id, id, extra_id)
        .await?;
    Ok(Json(extra))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/rating",
    tag = "orders_customer",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = RatingBody,
    responses((status = 200, description = "Rating tersimpan", body = IdCreatedDto))
)]
async fn submit_rating(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<RatingBody>,
) -> AppResult<Json<IdCreatedDto>> {
    let rating_id = state
        .service
        .submit_rating(
            user.account_id,
            id,
            body.stars,
            body.kebersihan,
            body.ketepatan,
            body.komunikasi,
            body.harga,
            &body.tags,
            body.comment.as_deref().unwrap_or(""),
        )
        .await?;
    Ok(Json(IdCreatedDto { id: rating_id }))
}

#[utoipa::path(
    post,
    path = "/v1/customer/orders/{id}/warranty",
    tag = "orders_customer",
    params(("id" = Uuid, Path, description = "ID order")),
    request_body = WarrantyBody,
    responses((status = 200, description = "Klaim garansi tercatat", body = IdCreatedDto))
)]
async fn submit_warranty(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<WarrantyBody>,
) -> AppResult<Json<IdCreatedDto>> {
    let input = NewClaim {
        description: body.description,
        photo_ids: body.photo_media_ids,
        preferred_slots: Vec::new(),
    };
    let claim = submit_claim(&state.service.pool, user.account_id, id, &input).await?;
    Ok(Json(IdCreatedDto { id: claim.id }))
}

#[utoipa::path(
    get,
    path = "/v1/mitra/offers",
    tag = "orders_mitra",
    responses((status = 200, description = "Penawaran order aktif untuk mitra", body = [OfferDto]))
)]
async fn list_offers(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
) -> AppResult<Json<Vec<OfferDto>>> {
    let offers = state.service.list_mitra_offers(user.account_id).await?;
    Ok(Json(offers))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/offers/{id}/accept",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID offer")),
    responses(
        (status = 200, description = "Penawaran diterima secara atomik", body = MitraJobDto),
        (status = 409, description = "Order baru saja diambil partner lain", body = ErrorResponse)
    )
)]
async fn accept_offer(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MitraJobDto>> {
    let job = state
        .service
        .accept_mitra_offer(user.account_id, id)
        .await?;
    Ok(Json(job))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/offers/{id}/decline",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID offer")),
    request_body = DeclineOfferBody,
    responses((status = 200, description = "Penawaran ditolak", body = OrderMessageDto))
)]
async fn decline_offer(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<DeclineOfferBody>,
) -> AppResult<Json<OrderMessageDto>> {
    state
        .service
        .decline_mitra_offer(user.account_id, id, body.reason.as_deref())
        .await?;
    Ok(Json(OrderMessageDto {
        message: "Penawaran dilewati.".to_owned(),
    }))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/jobs/{id}/advance",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID pekerjaan")),
    request_body = AdvanceJobBody,
    responses((status = 200, description = "Status pekerjaan berlanjut", body = MitraJobDto))
)]
async fn advance_job(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<AdvanceJobBody>,
) -> AppResult<Json<MitraJobDto>> {
    let job = state
        .service
        .advance_mitra_job(
            user.account_id,
            id,
            Advance {
                code: body.start_code_4digit,
                at: body.lat.zip(body.lng).map(|(lat, lng)| LatLng { lat, lng }),
                is_mocked: body.mocked,
                ..Advance::default()
            },
        )
        .await?;
    Ok(Json(job))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/jobs/{id}/release",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID pekerjaan")),
    request_body = ReleaseJobBody,
    responses((status = 200, description = "Pekerjaan dilepas ke pencarian", body = OrderMessageDto))
)]
async fn release_job(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<ReleaseJobBody>,
) -> AppResult<Json<OrderMessageDto>> {
    state
        .service
        .release_mitra_job(user.account_id, id, &body.reason)
        .await?;
    Ok(Json(OrderMessageDto {
        message: "Pekerjaan dilepas kembali ke pencarian mitra.".to_owned(),
    }))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/jobs/{id}/no-show",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID pekerjaan")),
    responses((status = 200, description = "Laporan pelanggan tidak di tempat dicatat", body = MitraJobDto))
)]
async fn no_show_job(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MitraJobDto>> {
    let job = state
        .service
        .report_customer_no_show(user.account_id, id)
        .await?;
    Ok(Json(job))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/jobs/{id}/safety-cancel",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID pekerjaan")),
    request_body = SafetyCancelBody,
    responses((status = 200, description = "Pembatalan keamanan mitra dicatat", body = MitraJobDto))
)]
async fn safety_cancel_job(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    body: Option<Json<SafetyCancelBody>>,
) -> AppResult<Json<MitraJobDto>> {
    let body = body.map(|Json(body)| body).unwrap_or_default();
    let reason = body.reason.as_deref().unwrap_or("UNSAFE_LOCATION");
    let job = state
        .service
        .safety_cancel_mitra_job(user.account_id, id, reason, body.note.as_deref())
        .await?;
    Ok(Json(job))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/jobs/{id}/photos",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID pekerjaan")),
    request_body = JobPhotoBody,
    responses((status = 200, description = "Foto pekerjaan tersimpan", body = OrderPhotoDto))
)]
async fn add_job_photo(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<JobPhotoBody>,
) -> AppResult<Json<OrderPhotoDto>> {
    let photo = state
        .service
        .add_job_photo(user.account_id, id, &body.kind, &body.slot, &body.r2_key)
        .await?;
    Ok(Json(photo))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/jobs/{id}/extras",
    tag = "orders_mitra",
    params(("id" = Uuid, Path, description = "ID pekerjaan")),
    request_body = ProposeExtraBody,
    responses((status = 200, description = "Biaya tambahan diajukan ke pelanggan", body = OrderExtraDto))
)]
async fn propose_extra(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<ProposeExtraBody>,
) -> AppResult<Json<OrderExtraDto>> {
    let extra = state
        .service
        .propose_job_extra(
            user.account_id,
            id,
            &body.description,
            body.amount_rp,
            body.photo_r2_key.as_deref(),
        )
        .await?;
    Ok(Json(extra))
}

#[utoipa::path(
    post,
    path = "/v1/mitra/jobs/{id}/extras/{extra_id}/withdraw",
    tag = "orders_mitra",
    params(
        ("id" = Uuid, Path, description = "ID pekerjaan"),
        ("extra_id" = Uuid, Path, description = "ID biaya tambahan")
    ),
    responses((status = 200, description = "Pengajuan biaya tambahan ditarik", body = OrderExtraDto))
)]
async fn withdraw_extra(
    State(state): State<OrdersRouterState>,
    user: AuthUser,
    Path((id, extra_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<OrderExtraDto>> {
    let extra = state
        .service
        .withdraw_job_extra(user.account_id, id, extra_id)
        .await?;
    Ok(Json(extra))
}
