//! Kabar untuk pelanggan dan mitra satu pesanan.

use serde_json::Value;
use shared::AppResult;
use sqlx::{PgPool, Postgres, Transaction};
use trust_ops::{AccountNotice, insert_account_notice_tx};
use uuid::Uuid;

pub(crate) async fn tell_customer_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
    title: &str,
    body: &str,
    data: Value,
) -> AppResult<()> {
    let notice = AccountNotice {
        account_id: customer_id,
        audience: "customer".to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        kind: "ORDER".to_owned(),
        data,
    };
    insert_account_notice_tx(tx, &notice).await
}

pub(crate) async fn tell_partner_tx(
    pool: &PgPool,
    tx: &mut Transaction<'_, Postgres>,
    mitra_id: Uuid,
    title: &str,
    body: &str,
    data: Value,
) -> AppResult<()> {
    let card = partner::list_partner_cards(pool, &[mitra_id]).await?.pop();
    let Some(account_id) = card.and_then(|c| c.account_id) else {
        return Ok(());
    };
    let notice = AccountNotice {
        account_id,
        audience: "mitra".to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        kind: "ORDER".to_owned(),
        data,
    };
    insert_account_notice_tx(tx, &notice).await
}
