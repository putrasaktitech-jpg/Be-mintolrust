//! Bantuan: laporan ke tim Mintol.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use identity::AuthUser;
use orders_dispatch::{customer::find_customer_order, partner_jobs::find_job};
use partner::get_mitra_id_for_account;
use serde::Deserialize;
use shared::{AppError, AppResult};
use trust_ops::support::{self, Ticket};
use uuid::Uuid;

use super::{AppApi, AppJson};

pub async fn list(State(state): State<AppApi>, user: AuthUser) -> AppResult<Json<Vec<Ticket>>> {
    let tickets = support::list_mine(state.pool(), user.account_id, &user.audience).await?;
    Ok(Json(tickets))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TicketBody {
    category: String,
    message: String,
    order_id: Option<Uuid>,
}

pub async fn create(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<TicketBody>,
) -> AppResult<(StatusCode, Json<Ticket>)> {
    let pool = state.pool();
    match (body.order_id, user.audience.as_str()) {
        (None, _) => {}
        (Some(id), "customer") => {
            find_customer_order(pool, user.account_id, id).await?;
        }
        (Some(id), "mitra") => {
            let mitra_id = get_mitra_id_for_account(pool, user.account_id).await?;
            find_job(pool, mitra_id, id).await?;
        }
        _ => return Err(AppError::Forbidden),
    }
    let ticket = support::open_ticket(
        pool,
        user.account_id,
        &user.audience,
        &body.category,
        &body.message,
        body.order_id,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(ticket)))
}

#[derive(Deserialize)]
pub struct MessageBody {
    message: String,
}

pub async fn follow_up(
    State(state): State<AppApi>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<MessageBody>,
) -> AppResult<(StatusCode, Json<Ticket>)> {
    let pool = state.pool();
    let ticket =
        support::follow_up(pool, user.account_id, &user.audience, id, &body.message).await?;
    Ok((StatusCode::CREATED, Json(ticket)))
}
