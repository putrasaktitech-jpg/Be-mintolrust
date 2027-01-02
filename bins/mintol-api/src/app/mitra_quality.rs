//! Skor mutu, materi ulang, sanksi jasa, dan jeda tawaran milik mitra.

use axum::{
    Json,
    extract::{Path, State},
};
use catalog_pricing::find_services;
use chrono::{DateTime, Utc};
use orders_dispatch::partner_quality::{self, Deduction, WINDOW_DAYS};
use partner::{
    offer_penalties,
    onboarding::ensure_mitra,
    service_quality::{self, Sanction},
    shift::must_retrain,
    skill_catalog::skill_catalog,
};
use serde::{Deserialize, Serialize};
use shared::AppResult;
use uuid::Uuid;

use super::{AppApi, AppJson, Mitra, orders::invalid};

#[derive(Serialize)]
pub struct SanctionView {
    name: String,
    #[serde(flatten)]
    sanction: Sanction,
}

#[derive(Serialize)]
pub struct OptionView {
    id: usize,
    text: &'static str,
}

#[derive(Serialize)]
pub struct QuestionView {
    id: &'static str,
    text: &'static str,
    options: Vec<OptionView>,
}

#[derive(Serialize)]
pub struct RetrainView {
    required: bool,
    lesson: &'static [String],
    questions: Vec<QuestionView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityView {
    score: i32,
    level: &'static str,
    penalties: Vec<Deduction>,
    jobs: usize,
    window_days: i64,
    services: Vec<SanctionView>,
    retrain: RetrainView,
}

async fn quality_view(state: &AppApi, mitra_id: Uuid) -> AppResult<Json<QualityView>> {
    let pool = state.pool();
    let quality = partner_quality::refresh_quality(pool, mitra_id).await?;
    let sanctions = service_quality::sanctions(pool, mitra_id).await?;
    let codes: Vec<String> = sanctions.iter().map(|s| s.service.clone()).collect();
    let known = find_services(pool, &codes).await?;
    let name_of = |code: &str| {
        known
            .get(code)
            .map_or_else(|| code.to_owned(), |s| s.name.clone())
    };
    let retrained_at = service_quality::retrained_at(pool, mitra_id).await?;
    let material = &skill_catalog()?.retrain;
    Ok(Json(QualityView {
        services: sanctions
            .into_iter()
            .map(|sanction| SanctionView {
                name: name_of(&sanction.service),
                sanction,
            })
            .collect(),
        retrain: RetrainView {
            required: must_retrain(quality.score, retrained_at, Utc::now()),
            lesson: &material.lesson,
            questions: material
                .questions
                .iter()
                .map(|q| QuestionView {
                    id: &q.id,
                    text: &q.text,
                    options: q
                        .options
                        .iter()
                        .enumerate()
                        .map(|(id, text)| OptionView { id, text })
                        .collect(),
                })
                .collect(),
        },
        score: quality.score,
        level: quality.level,
        penalties: quality.deductions,
        jobs: quality.jobs,
        window_days: WINDOW_DAYS,
    }))
}

pub async fn get(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<QualityView>> {
    let mitra = ensure_mitra(state.pool(), account_id).await?;
    quality_view(&state, mitra.id).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    question_id: String,
    option_id: i32,
}

#[derive(Deserialize)]
pub struct RetrainBody {
    answers: Vec<Answer>,
}

/// Semua jawaban harus benar; boleh diulang kapan saja.
pub async fn retrain(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<RetrainBody>,
) -> AppResult<Json<QualityView>> {
    let mitra = ensure_mitra(state.pool(), account_id).await?;
    let questions = &skill_catalog()?.retrain.questions;
    let is_right = |id: &str, answer: i32| {
        let sent = body.answers.iter().find(|a| a.question_id == id);
        sent.is_some_and(|a| a.option_id == answer)
    };
    let wrong = questions
        .iter()
        .filter(|q| !is_right(&q.id, q.answer))
        .count();
    if wrong > 0 {
        return Err(invalid(&format!(
            "{wrong} jawaban belum tepat. Baca lagi materinya lalu coba lagi."
        )));
    }
    service_quality::mark_retrained(state.pool(), mitra.id).await?;
    quality_view(&state, mitra.id).await
}

#[derive(Deserialize)]
pub struct AppealBody {
    service: String,
    note: String,
}

pub async fn appeal(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<AppealBody>,
) -> AppResult<Json<QualityView>> {
    let mitra = ensure_mitra(state.pool(), account_id).await?;
    service_quality::appeal_service(state.pool(), mitra.id, &body.service, &body.note).await?;
    quality_view(&state, mitra.id).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PenaltyView {
    id: Uuid,
    level: i32,
    reason: String,
    cooldown_until: DateTime<Utc>,
    appeal_status: String,
    appeal_note: Option<String>,
    review_note: Option<String>,
    can_appeal: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PenaltyStatusView {
    in_cooldown: bool,
    cooldown_until: Option<DateTime<Utc>>,
    level: i32,
    reason: Option<String>,
    consecutive_missed_offers: i64,
    latest_penalty: Option<PenaltyView>,
}

async fn penalty_status(state: &AppApi, mitra_id: Uuid) -> AppResult<Json<PenaltyStatusView>> {
    let pool = state.pool();
    let (paused_until, latest) = offer_penalties::current_penalty(pool, mitra_id).await?;
    let current = latest.as_ref().filter(|_| paused_until.is_some());
    Ok(Json(PenaltyStatusView {
        in_cooldown: paused_until.is_some(),
        cooldown_until: paused_until,
        level: current.map_or(0, |p| p.level),
        reason: current.map(|p| p.reason.clone()),
        consecutive_missed_offers: partner_quality::count_missed_in_a_row(pool, mitra_id).await?,
        latest_penalty: latest.map(|p| PenaltyView {
            can_appeal: p.appeal_status == "NONE",
            id: p.id,
            level: p.level,
            reason: p.reason,
            cooldown_until: p.paused_until,
            appeal_status: p.appeal_status,
            appeal_note: p.appeal_note,
            review_note: p.review_note,
        }),
    }))
}

pub async fn penalties(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<PenaltyStatusView>> {
    let mitra = ensure_mitra(state.pool(), account_id).await?;
    penalty_status(&state, mitra.id).await
}

#[derive(Deserialize)]
pub struct NoteBody {
    note: String,
}

pub async fn appeal_penalty(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<NoteBody>,
) -> AppResult<Json<PenaltyStatusView>> {
    let mitra = ensure_mitra(state.pool(), account_id).await?;
    offer_penalties::appeal_penalty(state.pool(), mitra.id, id, &body.note).await?;
    penalty_status(&state, mitra.id).await
}
