//! Asisten keluhan dan "Kabari saya" untuk jasa yang belum dibuka.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use catalog_pricing::diagnosis::{
    self, Diagnosis, DiagnosisSummary, DiagnosisView, notify_for_chat,
};
use serde::{Deserialize, Serialize};
use shared::AppResult;
use uuid::Uuid;

use super::{AppApi, AppJson, Customer, catalog::open_categories};

async fn assistant(state: &AppApi) -> AppResult<Diagnosis> {
    Ok(Diagnosis {
        pool: state.pool().clone(),
        open: open_categories(state).await?,
    })
}

#[derive(Deserialize)]
pub struct StartBody {
    complaint: Option<String>,
}

pub async fn start(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<StartBody>,
) -> AppResult<(StatusCode, Json<DiagnosisView>)> {
    let view = assistant(&state)
        .await?
        .start(account_id, body.complaint.as_deref())
        .await?;
    Ok((StatusCode::CREATED, Json(view)))
}

#[derive(Deserialize)]
pub struct AnswerBody {
    text: String,
}

pub async fn answer(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<AnswerBody>,
) -> AppResult<Json<DiagnosisView>> {
    let assistant = assistant(&state).await?;
    Ok(Json(assistant.answer(account_id, id, &body.text).await?))
}

pub async fn get(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<DiagnosisView>> {
    Ok(Json(assistant(&state).await?.get(account_id, id).await?))
}

#[derive(Serialize)]
pub struct LastDiagnosis {
    session: Option<DiagnosisView>,
}

pub async fn last(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<LastDiagnosis>> {
    let session = assistant(&state).await?.last(account_id).await?;
    Ok(Json(LastDiagnosis { session }))
}

pub async fn history(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<Vec<DiagnosisSummary>>> {
    let summaries = diagnosis::history(state.pool(), account_id).await?;
    Ok(Json(summaries))
}

#[derive(Serialize)]
pub struct Noted {
    notify: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<String>,
}

pub async fn notify(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Noted>> {
    notify_for_chat(state.pool(), account_id, id).await?;
    Ok(Json(Noted {
        notify: true,
        category: None,
    }))
}

#[derive(Deserialize)]
pub struct DemandBody {
    category: String,
}

pub async fn demand(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<DemandBody>,
) -> AppResult<Json<Noted>> {
    assistant(&state)
        .await?
        .notify_for_category(account_id, &body.category)
        .await?;
    Ok(Json(Noted {
        notify: true,
        category: Some(body.category),
    }))
}
