//! Catatan rumah dan langganan rutin pelanggan.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use catalog_pricing::find_services;
use chrono::{NaiveDate, Utc};
use orders_dispatch::{
    VisitSlot,
    plans::{self, ServicePlan},
    reminders::{self, HomeItem},
};
use serde::{Deserialize, Serialize};
use shared::AppResult;
use uuid::Uuid;

use super::{AppApi, AppJson, Customer};

pub async fn list_home_items(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<Vec<HomeItem>>> {
    let items = reminders::list_home_items(state.pool(), account_id).await?;
    Ok(Json(items))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeItemBody {
    units: i32,
    months_ago: Option<i64>,
}

pub async fn save_home_item(
    State(state): State<AppApi>,
    customer: Customer,
    Path(service): Path<String>,
    AppJson(body): AppJson<HomeItemBody>,
) -> AppResult<Json<Vec<HomeItem>>> {
    reminders::save_home_item(
        state.pool(),
        customer.0,
        &service,
        body.units,
        body.months_ago,
        Utc::now(),
    )
    .await?;
    list_home_items(State(state), customer).await
}

#[derive(Serialize)]
struct PlanVisit {
    slot: String,
    window: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanDto {
    id: Uuid,
    service: String,
    service_name: String,
    units: i32,
    address_line: String,
    visit: PlanVisit,
    next_date: NaiveDate,
    interval_days: i32,
    source_order_id: Uuid,
}

async fn to_dtos(state: &AppApi, plans: Vec<ServicePlan>) -> AppResult<Vec<PlanDto>> {
    let codes: Vec<String> = plans.iter().map(|p| p.service_code.clone()).collect();
    let services = find_services(state.pool(), &codes).await?;
    plans
        .into_iter()
        .map(|plan| {
            Ok(PlanDto {
                id: plan.id,
                service_name: services
                    .get(&plan.service_code)
                    .map_or_else(|| plan.service_code.clone(), |s| s.name.clone()),
                service: plan.service_code,
                units: plan.units,
                address_line: plan.address_line,
                visit: PlanVisit {
                    window: VisitSlot::parse(&plan.visit_slot)?.window(),
                    slot: plan.visit_slot,
                },
                next_date: plan.next_date,
                interval_days: plan.interval_days,
                source_order_id: plan.source_order_id,
            })
        })
        .collect()
}

async fn to_dto(state: &AppApi, plan: ServicePlan) -> AppResult<Json<PlanDto>> {
    let mut dtos = to_dtos(state, vec![plan]).await?;
    Ok(Json(dtos.remove(0)))
}

pub async fn list_plans(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<Vec<PlanDto>>> {
    let plans = plans::list_plans(state.pool(), account_id).await?;
    to_dtos(&state, plans).await.map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePlanBody {
    interval_days: Option<i32>,
}

pub async fn create_plan(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(order_id): Path<Uuid>,
    AppJson(body): AppJson<CreatePlanBody>,
) -> AppResult<(StatusCode, Json<PlanDto>)> {
    let plan = plans::create_plan(
        state.pool(),
        account_id,
        order_id,
        body.interval_days,
        Utc::now(),
    )
    .await?;
    Ok((StatusCode::CREATED, to_dto(&state, plan).await?))
}

pub async fn skip_plan(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<PlanDto>> {
    let plan = plans::skip_plan(state.pool(), account_id, id).await?;
    to_dto(&state, plan).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntervalBody {
    interval_days: i32,
}

pub async fn change_plan(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<IntervalBody>,
) -> AppResult<Json<PlanDto>> {
    let plan = plans::change_interval(state.pool(), account_id, id, body.interval_days, Utc::now())
        .await?;
    to_dto(&state, plan).await
}

pub async fn cancel_plan(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    plans::cancel_plan(state.pool(), account_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
