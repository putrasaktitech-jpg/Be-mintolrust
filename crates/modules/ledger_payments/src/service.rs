use std::sync::Arc;

use adapters::{CreateCheckoutInput, DisbursementInput, PaymentInquiryStatus, PaymentProvider};
use chrono::{DateTime, NaiveDate, Utc};
use orders_dispatch::{
    find_order_by_id, mark_cancellation_fee_paid_tx, mark_order_completed_tx, mark_tip_paid_tx,
};
use partner::{get_mitra_id_for_account, get_verified_payout_bank};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use sqlx::PgPool;
use trust_ops::insert_outbox_event_tx;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    ledger::{
        BIFAST_FEE_RP, build_cancellation_fee_postings, build_order_payment_postings,
        build_payout_postings, build_tip_payment_postings, mitra_payable_code,
        post_balanced_journal_tx,
    },
    repo::{self, NewInvoiceInsert, PaymentInvoiceRow, PayoutItemRow},
};

pub const MIN_TIP_RP: i64 = 5_000;
pub const DEFAULT_MIN_PAYOUT_RP: i64 = 50_000;

#[derive(Clone)]
pub struct LedgerService {
    pub pool: PgPool,
    pub payment: Arc<dyn PaymentProvider>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateCheckoutRequest {
    pub method: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateTipRequest {
    pub amount_rp: i64,
    pub method: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct DokuWebhookPayload {
    pub external_ref: String,
    pub paid_amount_rp: i64,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreatePayoutBatchRequest {
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub min_payout_rp: Option<i64>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PaymentInvoiceDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub purpose: String,
    pub provider: String,
    pub external_ref: String,
    pub method: String,
    pub va_number: Option<String>,
    pub qr_string: Option<String>,
    pub amount_rp: i64,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub paid_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookProcessDto {
    pub external_ref: String,
    pub status: String,
    pub already_processed: bool,
    pub journal_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MitraWalletDto {
    pub mitra_id: Uuid,
    pub available_balance_rp: i64,
    pub total_earned_rp: i64,
    pub total_paid_out_rp: i64,
    pub payout_cooldown_active: bool,
    pub payouts: Vec<PayoutItemDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PayoutItemDto {
    pub id: Uuid,
    pub mitra_id: Uuid,
    pub amount_rp: i64,
    pub bank_code: String,
    pub account_number_masked: String,
    pub doku_ref: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PayoutBatchSummaryDto {
    pub id: Uuid,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub status: String,
    pub included_count: usize,
    pub skipped_cooldown_count: usize,
    pub items: Vec<PayoutItemDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReconciliationReportDto {
    pub unbalanced_journals: i64,
    pub paid_invoices_total_rp: i64,
    pub clearing_debit_total_rp: i64,
    pub clearing_discrepancy_rp: i64,
    pub settled_payouts_total_rp: i64,
    pub bank_disbursement_credit_rp: i64,
    pub healthy: bool,
}

impl LedgerService {
    pub async fn create_order_checkout(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        method: Option<String>,
    ) -> AppResult<PaymentInvoiceDto> {
        let order = find_order_by_id(&self.pool, order_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Order tidak ditemukan.".to_owned()))?;

        if order.customer_id != customer_id {
            return Err(AppError::Forbidden);
        }

        let (purpose, amount_rp) = if order.status == "AWAITING_PAYMENT" {
            ("ORDER_PAYMENT", order.locked_total_rp)
        } else if order.status == "CANCELLED"
            && order.cancellation_fee_rp > order.cancellation_fee_paid_rp
            && !order.cancellation_fee_waived
        {
            (
                "CANCELLATION_FEE",
                order.cancellation_fee_rp - order.cancellation_fee_paid_rp,
            )
        } else {
            return Err(AppError::Conflict(
                "Order belum selesai atau tidak memiliki tagihan aktif untuk dibayar.".to_owned(),
            ));
        };

        let chosen_method = normalize_method(method.as_deref().unwrap_or("QRIS"))?;
        let external_ref = format!("MINTOL-{}-{}", &purpose[..3], Uuid::new_v4().simple());

        let checkout = self
            .payment
            .create_checkout(CreateCheckoutInput {
                external_ref: external_ref.clone(),
                order_id: order.id,
                amount_rp,
                method: chosen_method.clone(),
                customer_name: format!("Customer {}", &customer_id.to_string()[..8]),
            })
            .await?;

        let row = repo::insert_invoice(
            &self.pool,
            &NewInvoiceInsert {
                order_id: order.id,
                purpose: purpose.to_owned(),
                provider: checkout.provider,
                external_ref: checkout.external_ref,
                method: checkout.method,
                va_number: checkout.va_number,
                qr_string: checkout.qr_string,
                amount_rp,
                expires_at: checkout.expires_at,
            },
        )
        .await?;

        Ok(to_invoice_dto(row))
    }

    pub async fn create_tip_checkout(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        amount_rp: i64,
        method: Option<String>,
    ) -> AppResult<PaymentInvoiceDto> {
        if amount_rp < MIN_TIP_RP {
            return Err(AppError::Validation(
                "Nominal tip minimal Rp5.000.".to_owned(),
            ));
        }

        let order = find_order_by_id(&self.pool, order_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Order tidak ditemukan.".to_owned()))?;
        if order.customer_id != customer_id {
            return Err(AppError::Forbidden);
        }
        if order.status != "COMPLETED" || order.mitra_id.is_none() {
            return Err(AppError::Conflict(
                "Tip hanya dapat diberikan setelah pesanan selesai dan dibayar lunas.".to_owned(),
            ));
        }

        let chosen_method = normalize_method(method.as_deref().unwrap_or("QRIS"))?;
        let external_ref = format!("MINTOL-TIP-{}", Uuid::new_v4().simple());

        let checkout = self
            .payment
            .create_checkout(CreateCheckoutInput {
                external_ref: external_ref.clone(),
                order_id: order.id,
                amount_rp,
                method: chosen_method.clone(),
                customer_name: format!("Customer {}", &customer_id.to_string()[..8]),
            })
            .await?;

        let row = repo::insert_invoice(
            &self.pool,
            &NewInvoiceInsert {
                order_id: order.id,
                purpose: "TIP".to_owned(),
                provider: checkout.provider,
                external_ref: checkout.external_ref,
                method: checkout.method,
                va_number: checkout.va_number,
                qr_string: checkout.qr_string,
                amount_rp,
                expires_at: checkout.expires_at,
            },
        )
        .await?;

        Ok(to_invoice_dto(row))
    }

    /// Menangani webhook pembayaran DOKU secara idempoten:
    /// verifikasi tanda tangan + Re-Inquiry ke DOKU + Double-Entry Ledger + update status order.
    pub async fn handle_doku_webhook(
        &self,
        timestamp: &str,
        raw_body: &[u8],
        signature: &str,
    ) -> AppResult<WebhookProcessDto> {
        self.payment
            .verify_webhook_signature(timestamp, raw_body, signature)
            .await?;

        let payload: DokuWebhookPayload = serde_json::from_slice(raw_body).map_err(|_| {
            AppError::Validation("Payload webhook pembayaran tidak valid.".to_owned())
        })?;

        let inquiry = self.payment.re_inquire(&payload.external_ref).await?;
        if inquiry != PaymentInquiryStatus::Paid {
            return Err(AppError::Conflict(
                "Status re-inquiry DOKU belum terkonfirmasi lunas.".to_owned(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let invoice = repo::find_invoice_by_external_ref_tx(&mut tx, &payload.external_ref)
            .await?
            .ok_or_else(|| AppError::NotFound("Invoice pembayaran tidak ditemukan.".to_owned()))?;

        if invoice.status == "PAID" {
            tx.commit().await?;
            return Ok(WebhookProcessDto {
                external_ref: invoice.external_ref,
                status: "PAID".to_owned(),
                already_processed: true,
                journal_id: None,
            });
        }

        if payload.paid_amount_rp != invoice.amount_rp {
            repo::mark_invoice_needs_refund_tx(&mut tx, invoice.id).await?;
            tx.commit().await?;
            return Err(AppError::Conflict(
                "Nominal pembayaran tidak sesuai tagihan; ditandai untuk investigasi refund."
                    .to_owned(),
            ));
        }

        let order = find_order_by_id(&self.pool, invoice.order_id)
            .await?
            .ok_or_else(|| {
                AppError::NotFound("Order terkait invoice tidak ditemukan.".to_owned())
            })?;

        let postings = match invoice.purpose.as_str() {
            "ORDER_PAYMENT" => build_order_payment_postings(&order)?,
            "TIP" => {
                let mitra_id = order.mitra_id.ok_or_else(|| {
                    AppError::Conflict("Order belum memiliki mitra untuk menerima tip.".to_owned())
                })?;
                build_tip_payment_postings(mitra_id, invoice.amount_rp)?
            }
            "CANCELLATION_FEE" => {
                build_cancellation_fee_postings(order.mitra_id, invoice.amount_rp)?
            }
            _ => {
                return Err(AppError::Internal(
                    "Jenis invoice pembayaran tidak dikenali.".to_owned(),
                ));
            }
        };

        repo::mark_invoice_paid_tx(&mut tx, invoice.id).await?;

        let idem_key = format!("doku:paid:{}", invoice.external_ref);
        let (journal_id, _) = post_balanced_journal_tx(
            &mut tx,
            &idem_key,
            &invoice.purpose,
            invoice.id,
            &format!("Pelunasan {} ref {}", invoice.purpose, invoice.external_ref),
            &postings,
        )
        .await?;

        match invoice.purpose.as_str() {
            "ORDER_PAYMENT" => {
                let warranty_days =
                    catalog_pricing::get_active_service_meta(&self.pool, &order.service_code)
                        .await
                        .map(|m| m.warranty_days)
                        .unwrap_or(14);
                mark_order_completed_tx(&mut tx, order.id, warranty_days).await?;
            }
            "TIP" => {
                mark_tip_paid_tx(&mut tx, order.id, invoice.amount_rp).await?;
            }
            "CANCELLATION_FEE" => {
                mark_cancellation_fee_paid_tx(&mut tx, order.id, invoice.amount_rp).await?;
            }
            _ => {}
        }

        insert_outbox_event_tx(
            &mut tx,
            "PAYMENT_SETTLED",
            "CRITICAL",
            &serde_json::json!({
                "invoice_id": invoice.id,
                "order_id": order.id,
                "purpose": invoice.purpose,
                "amount_rp": invoice.amount_rp,
                "journal_id": journal_id,
            }),
        )
        .await?;

        tx.commit().await?;

        Ok(WebhookProcessDto {
            external_ref: invoice.external_ref,
            status: "PAID".to_owned(),
            already_processed: false,
            journal_id: Some(journal_id),
        })
    }

    pub async fn get_mitra_wallet(&self, mitra_account_id: Uuid) -> AppResult<MitraWalletDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let summary =
            repo::get_mitra_wallet_balance(&self.pool, &mitra_payable_code(mitra_id)).await?;
        let cooldown_active = get_verified_payout_bank(&self.pool, mitra_id)
            .await
            .is_err();
        let payouts = repo::list_mitra_payout_items(&self.pool, mitra_id).await?;

        Ok(MitraWalletDto {
            mitra_id,
            available_balance_rp: summary.available_balance_rp,
            total_earned_rp: summary.total_credited_rp,
            total_paid_out_rp: summary.total_debited_rp,
            payout_cooldown_active: cooldown_active,
            payouts: payouts.into_iter().map(to_payout_item_dto).collect(),
        })
    }

    /// Membuat batch pencairan BI-Fast mingguan; otomatis melewati mitra yang sedang `cooldown 24 jam`.
    pub async fn create_weekly_payout_batch(
        &self,
        admin_account_id: Uuid,
        period_start: NaiveDate,
        period_end: NaiveDate,
        min_payout_rp: Option<i64>,
    ) -> AppResult<PayoutBatchSummaryDto> {
        let min_rp = min_payout_rp.unwrap_or(DEFAULT_MIN_PAYOUT_RP).max(1_000);
        let candidates = repo::list_eligible_mitra_balances(&self.pool, min_rp).await?;

        let mut included = Vec::new();
        let mut skipped_cooldown_count = 0_usize;

        for c in candidates {
            match get_verified_payout_bank(&self.pool, c.mitra_id).await {
                Ok(bank) => {
                    included.push((
                        c.mitra_id,
                        c.available_balance_rp,
                        bank.bank_code,
                        bank.account_number_masked,
                    ));
                }
                Err(_) => {
                    skipped_cooldown_count += 1;
                }
            }
        }

        if included.is_empty() {
            return Err(AppError::Conflict(
                "Tidak ada mitra yang memenuhi syarat pencairan (saldo cukup & bebas cooldown 24 jam)."
                    .to_owned(),
            ));
        }

        let (batch, items) = repo::insert_payout_batch(
            &self.pool,
            period_start,
            period_end,
            admin_account_id,
            &included,
        )
        .await?;

        Ok(PayoutBatchSummaryDto {
            id: batch.id,
            period_start: batch.period_start,
            period_end: batch.period_end,
            status: batch.status,
            included_count: items.len(),
            skipped_cooldown_count,
            items: items.into_iter().map(to_payout_item_dto).collect(),
        })
    }

    pub async fn process_payout_batch(&self, batch_id: Uuid) -> AppResult<PayoutBatchSummaryDto> {
        let batch = repo::find_payout_batch(&self.pool, batch_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Batch payout tidak ditemukan.".to_owned()))?;

        if batch.status == "COMPLETED" {
            let items = repo::list_batch_items(&self.pool, batch_id).await?;
            return Ok(PayoutBatchSummaryDto {
                id: batch.id,
                period_start: batch.period_start,
                period_end: batch.period_end,
                status: batch.status,
                included_count: items.len(),
                skipped_cooldown_count: 0,
                items: items.into_iter().map(to_payout_item_dto).collect(),
            });
        }

        let items = repo::list_batch_items(&self.pool, batch_id).await?;
        let mut final_items = Vec::with_capacity(items.len());

        for item in items {
            if item.status == "SETTLED" {
                final_items.push(item);
                continue;
            }

            let Ok(bank) = get_verified_payout_bank(&self.pool, item.mitra_id).await else {
                repo::mark_payout_item_failed(&self.pool, item.id).await?;
                continue;
            };

            let ext_ref = format!("PO-{}", item.id.simple());
            let disb = self
                .payment
                .disburse_bifast(DisbursementInput {
                    external_ref: ext_ref.clone(),
                    bank_code: bank.bank_code,
                    account_number: bank.account_number,
                    holder_name: bank.holder_name,
                    amount_rp: item.amount_rp,
                })
                .await?;

            let mut tx = self.pool.begin().await?;
            let settled =
                repo::mark_payout_item_settled_tx(&mut tx, item.id, &disb.external_ref).await?;
            let postings = build_payout_postings(item.mitra_id, item.amount_rp, BIFAST_FEE_RP)?;
            post_balanced_journal_tx(
                &mut tx,
                &format!("payout:{batch_id}:{}", item.id),
                "PAYOUT",
                item.id,
                &format!("Pencairan BI-Fast mitra {}", item.mitra_id),
                &postings,
            )
            .await?;

            insert_outbox_event_tx(
                &mut tx,
                "PAYOUT_SETTLED",
                "HIGH",
                &serde_json::json!({
                    "batch_id": batch_id,
                    "item_id": item.id,
                    "mitra_id": item.mitra_id,
                    "amount_rp": item.amount_rp,
                }),
            )
            .await?;

            tx.commit().await?;
            final_items.push(settled);
        }

        let completed = repo::mark_batch_completed(&self.pool, batch_id).await?;
        Ok(PayoutBatchSummaryDto {
            id: completed.id,
            period_start: completed.period_start,
            period_end: completed.period_end,
            status: completed.status,
            included_count: final_items.len(),
            skipped_cooldown_count: 0,
            items: final_items.into_iter().map(to_payout_item_dto).collect(),
        })
    }

    pub async fn run_daily_reconciliation(&self) -> AppResult<ReconciliationReportDto> {
        let row = repo::run_daily_reconciliation(&self.pool).await?;
        let clearing_discrepancy_rp = row.paid_invoices_total_rp - row.clearing_debit_total_rp;
        let healthy = row.unbalanced_journals == 0 && clearing_discrepancy_rp == 0;

        Ok(ReconciliationReportDto {
            unbalanced_journals: row.unbalanced_journals,
            paid_invoices_total_rp: row.paid_invoices_total_rp,
            clearing_debit_total_rp: row.clearing_debit_total_rp,
            clearing_discrepancy_rp,
            settled_payouts_total_rp: row.settled_payouts_total_rp,
            bank_disbursement_credit_rp: row.bank_disbursement_credit_rp,
            healthy,
        })
    }
}

fn normalize_method(raw: &str) -> AppResult<String> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "QRIS" => Ok("QRIS".to_owned()),
        "VA" => Ok("VA".to_owned()),
        "SIMULATOR" => Ok("SIMULATOR".to_owned()),
        _ => Err(AppError::Validation(
            "Metode pembayaran harus QRIS, VA, atau SIMULATOR.".to_owned(),
        )),
    }
}

fn to_invoice_dto(row: PaymentInvoiceRow) -> PaymentInvoiceDto {
    PaymentInvoiceDto {
        id: row.id,
        order_id: row.order_id,
        purpose: row.purpose,
        provider: row.provider,
        external_ref: row.external_ref,
        method: row.method,
        va_number: row.va_number,
        qr_string: row.qr_string,
        amount_rp: row.amount_rp,
        status: row.status,
        expires_at: row.expires_at,
        paid_at: row.paid_at,
    }
}

fn to_payout_item_dto(row: PayoutItemRow) -> PayoutItemDto {
    PayoutItemDto {
        id: row.id,
        mitra_id: row.mitra_id,
        amount_rp: row.amount_rp,
        bank_code: row.bank_code,
        account_number_masked: row.account_number_masked,
        doku_ref: row.doku_ref,
        status: row.status,
    }
}
