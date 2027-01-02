//! Satu potongan untuk satu pesanan: promo, atau poin bila tidak memakai promo.

use catalog_pricing::{
    CartQuote, ServiceInfo,
    promos::{PromoAccount, PromoChoice, PromoDraft, take_promo_tx},
    rewards::take_points_tx,
};
use chrono::{DateTime, Utc};
use identity::get_account_phone_hash;
use partner::count_district_partners;
use shared::{AppError, AppResult};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    customer::{count_assigned_by_slot, slot_hints},
    state_machine::VisitSlot,
};

#[derive(Debug, Clone, Default)]
pub struct DiscountChoice {
    pub promo: PromoChoice,
    pub use_points: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discount {
    /// `PROMO`, `POINTS`, atau `GROUP`; `None` = tanpa potongan.
    pub kind: Option<&'static str>,
    pub amount_rp: i64,
    pub label: Option<String>,
}

pub async fn load_promo_account(pool: &PgPool, customer_id: Uuid) -> AppResult<PromoAccount> {
    let phone_hash = get_account_phone_hash(pool, customer_id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let last_paid_at = sqlx::query_scalar(
        "SELECT MAX(paid_at) FROM orders_dispatch.orders
         WHERE customer_id = $1 AND status = 'COMPLETED'",
    )
    .bind(customer_id)
    .fetch_one(pool)
    .await?;
    Ok(PromoAccount {
        account_id: customer_id,
        phone_hash,
        last_paid_at,
    })
}

pub async fn promo_draft(
    pool: &PgPool,
    quote: &CartQuote,
    service: &ServiceInfo,
    slot: VisitSlot,
    district_code: Option<&str>,
    is_from_plan: bool,
) -> AppResult<PromoDraft> {
    let quiet_slots = match district_code {
        Some(code) => {
            let (_, active) = count_district_partners(pool, code).await?;
            let hints = slot_hints(active, &count_assigned_by_slot(pool, code).await?);
            Some(
                hints
                    .into_iter()
                    .filter(|hint| hint.is_quiet)
                    .map(|hint| hint.slot.as_str().to_owned())
                    .collect(),
            )
        }
        None => None,
    };
    Ok(PromoDraft {
        service: service.code.clone(),
        category: service.category.clone(),
        subtotal: quote.breakdown.subtotal,
        app_fee: quote.breakdown.app_fee,
        partner_commission: quote.breakdown.partner_commission,
        slot: (slot != VisitSlot::Asap).then(|| slot.as_str().to_owned()),
        is_from_plan,
        quiet_slots,
    })
}

/// Memesan potongan di transaksi pembuatan pesanan, supaya jatahnya tidak terpakai dua kali.
pub(crate) async fn take_discount_tx(
    tx: &mut Transaction<'_, Postgres>,
    account: &PromoAccount,
    choice: &DiscountChoice,
    draft: &PromoDraft,
    quote: &CartQuote,
    order_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<Discount> {
    if let Some(taken) = take_promo_tx(tx, account, &choice.promo, draft, order_id, now).await? {
        return Ok(Discount {
            kind: Some("PROMO"),
            amount_rp: taken.amount_rp,
            label: Some(taken.label),
        });
    }
    if !choice.use_points {
        return Ok(Discount::default());
    }
    let points = take_points_tx(tx, account.account_id, order_id, &quote.breakdown, now).await?;
    Ok(Discount {
        kind: (points > 0).then_some("POINTS"),
        amount_rp: points,
        label: (points > 0).then(|| "Poin Mintol".to_owned()),
    })
}
