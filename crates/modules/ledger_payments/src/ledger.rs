use orders_dispatch::repo::OrderRow;
use shared::{AppError, AppResult, Rupiah};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

pub const WARRANTY_POOL_ALLOC_RP: i64 = 1_000;
pub const BIFAST_FEE_RP: i64 = 2_500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerPosting {
    pub account_code: String,
    pub owner_id: Option<Uuid>,
    pub account_type: String,
    pub debit_rp: i64,
    pub credit_rp: i64,
}

#[must_use]
pub fn mitra_payable_code(mitra_id: Uuid) -> String {
    format!("LIABILITY:MITRA_PAYABLE:{mitra_id}")
}

/// Memvalidasi keseimbangan `SUM(debit_rp) == SUM(credit_rp)` secara ketat lalu menuliskan
/// jurnal double-entry beserta entri buku besar (*append-only*) secara idempoten.
pub async fn post_balanced_journal_tx(
    tx: &mut Transaction<'_, Postgres>,
    idempotency_key: &str,
    reference_type: &str,
    reference_id: Uuid,
    description: &str,
    postings: &[LedgerPosting],
) -> AppResult<(Uuid, bool)> {
    validate_postings_balanced(postings)?;

    let maybe_id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO ledger_payments.ledger_journals (idempotency_key, reference_type, reference_id, description)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (idempotency_key) DO NOTHING
         RETURNING id",
    )
    .bind(idempotency_key)
    .bind(reference_type)
    .bind(reference_id)
    .bind(description)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(journal_id) = maybe_id else {
        let existing_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM ledger_payments.ledger_journals WHERE idempotency_key = $1",
        )
        .bind(idempotency_key)
        .fetch_one(&mut **tx)
        .await?;
        return Ok((existing_id, false));
    };

    for line in postings {
        let account_id =
            ensure_ledger_account_tx(tx, &line.account_code, line.owner_id, &line.account_type)
                .await?;

        sqlx::query(
            "INSERT INTO ledger_payments.ledger_entries (journal_id, ledger_account_id, debit_rp, credit_rp)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(journal_id)
        .bind(account_id)
        .bind(line.debit_rp)
        .bind(line.credit_rp)
        .execute(&mut **tx)
        .await?;
    }

    Ok((journal_id, true))
}

async fn ensure_ledger_account_tx(
    tx: &mut Transaction<'_, Postgres>,
    code: &str,
    owner_id: Option<Uuid>,
    account_type: &str,
) -> AppResult<Uuid> {
    if let Some(existing) = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM ledger_payments.ledger_accounts WHERE code = $1",
    )
    .bind(code)
    .fetch_optional(&mut **tx)
    .await?
    {
        return Ok(existing);
    }

    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO ledger_payments.ledger_accounts (code, owner_id, account_type)
         VALUES ($1, $2, $3)
         ON CONFLICT (code) DO NOTHING
         RETURNING id",
    )
    .bind(code)
    .bind(owner_id)
    .bind(account_type)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(id) = inserted {
        return Ok(id);
    }

    let resolved: Uuid =
        sqlx::query_scalar("SELECT id FROM ledger_payments.ledger_accounts WHERE code = $1")
            .bind(code)
            .fetch_one(&mut **tx)
            .await?;
    Ok(resolved)
}

pub fn validate_postings_balanced(postings: &[LedgerPosting]) -> AppResult<()> {
    if postings.is_empty() {
        return Err(AppError::Internal(
            "Jurnal akuntansi wajib memiliki minimal dua baris.".to_owned(),
        ));
    }

    let mut total_debit = Rupiah::ZERO;
    let mut total_credit = Rupiah::ZERO;

    for p in postings {
        let valid_side =
            (p.debit_rp > 0 && p.credit_rp == 0) || (p.credit_rp > 0 && p.debit_rp == 0);
        if !valid_side {
            return Err(AppError::Internal(
                "Setiap baris buku besar hanya boleh mengisi sisi debit atau kredit > 0."
                    .to_owned(),
            ));
        }
        total_debit = total_debit.checked_add(Rupiah(p.debit_rp))?;
        total_credit = total_credit.checked_add(Rupiah(p.credit_rp))?;
    }

    if total_debit.as_i64() <= 0 || total_debit != total_credit {
        return Err(AppError::Internal(format!(
            "Jurnal tidak seimbang: debit={} credit={}",
            total_debit.as_i64(),
            total_credit.as_i64()
        )));
    }

    Ok(())
}

/// Menyusun jurnal Double-Entry pembayaran order yang selalu seimbang tepat hingga Rp1 terakhir.
pub fn build_order_payment_postings(order: &OrderRow) -> AppResult<Vec<LedgerPosting>> {
    let mitra_id = order.mitra_id.ok_or_else(|| {
        AppError::Conflict(
            "Order belum memiliki mitra terpasang untuk pembagian ledger.".to_owned(),
        )
    })?;

    let mut lines = Vec::new();
    lines.push(LedgerPosting {
        account_code: "ASSET:DOKU_CLEARING".to_owned(),
        owner_id: None,
        account_type: "ASSET".to_owned(),
        debit_rp: order.locked_total_rp,
        credit_rp: 0,
    });

    if order.promo_discount_rp > 0 {
        lines.push(LedgerPosting {
            account_code: "EXPENSE:PROMO_SUBSIDY".to_owned(),
            owner_id: None,
            account_type: "EXPENSE".to_owned(),
            debit_rp: order.promo_discount_rp,
            credit_rp: 0,
        });
    }

    if order.mitra_share_rp > 0 {
        lines.push(LedgerPosting {
            account_code: mitra_payable_code(mitra_id),
            owner_id: Some(mitra_id),
            account_type: "LIABILITY".to_owned(),
            debit_rp: 0,
            credit_rp: order.mitra_share_rp,
        });
    }

    if order.partner_commission_rp > 0 {
        lines.push(LedgerPosting {
            account_code: "REVENUE:PARTNER_COMMISSION".to_owned(),
            owner_id: None,
            account_type: "REVENUE".to_owned(),
            debit_rp: 0,
            credit_rp: order.partner_commission_rp,
        });
    }

    let gross_service = Rupiah(order.subtotal_rp).checked_add(Rupiah(order.extras_total_rp))?;
    let extras_commission_rp = gross_service
        .as_i64()
        .checked_sub(order.mitra_share_rp)
        .and_then(|v| v.checked_sub(order.partner_commission_rp))
        .ok_or(AppError::ArithmeticOverflow)?;
    if extras_commission_rp > 0 {
        lines.push(LedgerPosting {
            account_code: "REVENUE:EXTRAS_COMMISSION".to_owned(),
            owner_id: None,
            account_type: "REVENUE".to_owned(),
            debit_rp: 0,
            credit_rp: extras_commission_rp,
        });
    }

    let warranty_rp = order.app_fee_rp.min(WARRANTY_POOL_ALLOC_RP);
    if warranty_rp > 0 {
        lines.push(LedgerPosting {
            account_code: "RESERVE:WARRANTY_POOL".to_owned(),
            owner_id: None,
            account_type: "RESERVE".to_owned(),
            debit_rp: 0,
            credit_rp: warranty_rp,
        });
    }

    let net_app_fee_rp = order
        .app_fee_rp
        .checked_sub(warranty_rp)
        .ok_or(AppError::ArithmeticOverflow)?;
    if net_app_fee_rp > 0 {
        lines.push(LedgerPosting {
            account_code: "REVENUE:PLATFORM_APP_FEE".to_owned(),
            owner_id: None,
            account_type: "REVENUE".to_owned(),
            debit_rp: 0,
            credit_rp: net_app_fee_rp,
        });
    }

    validate_postings_balanced(&lines)?;
    Ok(lines)
}

pub fn build_tip_payment_postings(mitra_id: Uuid, amount_rp: i64) -> AppResult<Vec<LedgerPosting>> {
    let lines = vec![
        LedgerPosting {
            account_code: "ASSET:DOKU_CLEARING".to_owned(),
            owner_id: None,
            account_type: "ASSET".to_owned(),
            debit_rp: amount_rp,
            credit_rp: 0,
        },
        LedgerPosting {
            account_code: mitra_payable_code(mitra_id),
            owner_id: Some(mitra_id),
            account_type: "LIABILITY".to_owned(),
            debit_rp: 0,
            credit_rp: amount_rp,
        },
    ];
    validate_postings_balanced(&lines)?;
    Ok(lines)
}

pub fn build_cancellation_fee_postings(
    mitra_id: Option<Uuid>,
    amount_rp: i64,
) -> AppResult<Vec<LedgerPosting>> {
    let mut lines = vec![LedgerPosting {
        account_code: "ASSET:DOKU_CLEARING".to_owned(),
        owner_id: None,
        account_type: "ASSET".to_owned(),
        debit_rp: amount_rp,
        credit_rp: 0,
    }];

    if let Some(mid) = mitra_id {
        let mitra_comp = Rupiah(amount_rp).checked_bps(8_000)?; // 80% kompensasi mitra
        let platform_fee = amount_rp
            .checked_sub(mitra_comp.as_i64())
            .ok_or(AppError::ArithmeticOverflow)?;
        if mitra_comp.as_i64() > 0 {
            lines.push(LedgerPosting {
                account_code: mitra_payable_code(mid),
                owner_id: Some(mid),
                account_type: "LIABILITY".to_owned(),
                debit_rp: 0,
                credit_rp: mitra_comp.as_i64(),
            });
        }
        if platform_fee > 0 {
            lines.push(LedgerPosting {
                account_code: "REVENUE:PLATFORM_APP_FEE".to_owned(),
                owner_id: None,
                account_type: "REVENUE".to_owned(),
                debit_rp: 0,
                credit_rp: platform_fee,
            });
        }
    } else {
        lines.push(LedgerPosting {
            account_code: "REVENUE:PLATFORM_APP_FEE".to_owned(),
            owner_id: None,
            account_type: "REVENUE".to_owned(),
            debit_rp: 0,
            credit_rp: amount_rp,
        });
    }

    validate_postings_balanced(&lines)?;
    Ok(lines)
}

pub fn build_payout_postings(
    mitra_id: Uuid,
    amount_rp: i64,
    bifast_fee_rp: i64,
) -> AppResult<Vec<LedgerPosting>> {
    let mut lines = vec![
        LedgerPosting {
            account_code: mitra_payable_code(mitra_id),
            owner_id: Some(mitra_id),
            account_type: "LIABILITY".to_owned(),
            debit_rp: amount_rp,
            credit_rp: 0,
        },
        LedgerPosting {
            account_code: "ASSET:BANK_DISBURSEMENT".to_owned(),
            owner_id: None,
            account_type: "ASSET".to_owned(),
            debit_rp: 0,
            credit_rp: amount_rp,
        },
    ];

    if bifast_fee_rp > 0 {
        lines.push(LedgerPosting {
            account_code: "EXPENSE:BIFAST_FEE".to_owned(),
            owner_id: None,
            account_type: "EXPENSE".to_owned(),
            debit_rp: bifast_fee_rp,
            credit_rp: 0,
        });
        lines.push(LedgerPosting {
            account_code: "ASSET:BANK_DISBURSEMENT".to_owned(),
            owner_id: None,
            account_type: "ASSET".to_owned(),
            debit_rp: 0,
            credit_rp: bifast_fee_rp,
        });
    }

    validate_postings_balanced(&lines)?;
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;

    fn sample_order() -> OrderRow {
        OrderRow {
            id: Uuid::new_v4(),
            code: "MNT-TEST".to_owned(),
            customer_id: Uuid::new_v4(),
            mitra_id: Some(Uuid::new_v4()),
            preferred_mitra_id: None,
            service_code: "cuci-ac-split".to_owned(),
            variant_code: "0.5-1pk".to_owned(),
            units: 1,
            price_per_unit_rp: 100_000,
            items_json: serde_json::json!([]),
            status: "AWAITING_PAYMENT".to_owned(),
            subtotal_rp: 100_000,
            app_fee_rp: 10_000,
            partner_commission_rp: 8_000,
            promo_discount_rp: 5_000,
            extras_total_rp: 100_000,
            locked_total_rp: 205_000, // 100k + 10k - 5k + 100k extras
            mitra_share_rp: 187_000,  // 92k + 95k extras
            cancellation_fee_rp: 0,
            cancellation_fee_paid_rp: 0,
            cancellation_fee_waived: false,
            safety_compensation_rp: 0,
            tip_rp: 0,
            tip_paid_at: None,
            start_code_4digit: "1234".to_owned(),
            district_code: "3171010".to_owned(),
            visit_date: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            visit_slot: "ASAP".to_owned(),
            rescheduled_at: None,
            search_expires_at: chrono::Utc::now(),
            partner_gender: None,
            warranty_until: None,
            assigned_at: None,
            departed_at: None,
            arrived_at: None,
            started_at: None,
            work_done_at: None,
            paid_at: None,
            cancelled_at: None,
            cancelled_by: None,
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn order_payment_postings_always_balance_with_promo_and_extras() {
        let ord = sample_order();
        let postings = build_order_payment_postings(&ord).unwrap();
        let sum_d: i64 = postings.iter().map(|p| p.debit_rp).sum();
        let sum_c: i64 = postings.iter().map(|p| p.credit_rp).sum();
        assert_eq!(sum_d, sum_c);
        assert_eq!(sum_d, 210_000);
    }

    #[test]
    fn reject_unbalanced_or_dual_side_postings() {
        let bad = vec![
            LedgerPosting {
                account_code: "ASSET:DOKU_CLEARING".to_owned(),
                owner_id: None,
                account_type: "ASSET".to_owned(),
                debit_rp: 10_000,
                credit_rp: 0,
            },
            LedgerPosting {
                account_code: "REVENUE:PLATFORM_APP_FEE".to_owned(),
                owner_id: None,
                account_type: "REVENUE".to_owned(),
                debit_rp: 0,
                credit_rp: 9_000,
            },
        ];
        assert!(validate_postings_balanced(&bad).is_err());
    }
}
