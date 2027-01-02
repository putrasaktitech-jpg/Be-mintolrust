use std::sync::Arc;

use adapters::{
    CreateCheckoutInput, NotificationHeaders, PaymentInquiryStatus, PaymentProvider,
    SIMULATOR_PROVIDER,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use orders_dispatch::{
    find_order_by_id, lock_order_tx, mark_cancellation_fee_paid_tx, mark_order_completed_tx,
    mark_tip_paid_tx, repo::OrderRow, transition_safety_compensation_tx,
};
use partner::{get_mitra_id_for_account, get_verified_payout_bank};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use sqlx::{PgPool, Postgres, Transaction};
use trust_ops::insert_outbox_event_tx;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    ledger::{
        LedgerPosting, build_cancellation_fee_postings, build_order_payment_postings,
        build_tip_payment_postings, build_unapplied_payment_postings, mitra_payable_code,
        post_balanced_journal_tx,
    },
    repo::{self, NewInvoiceInsert, NewRefund, PaymentInvoiceRow, PayoutItemRow},
};

pub const MIN_TIP_RP: i64 = 5_000;
pub const MAX_TIP_RP: i64 = 1_000_000;
pub const DEFAULT_MIN_PAYOUT_RP: i64 = 50_000;
/// Tagihan lama dipakai ulang hanya bila sisa waktunya masih cukup untuk membayar.
const REUSE_MIN_REMAINING_MINUTES: i64 = 2;
const ORDER_PAYMENT: &str = "ORDER_PAYMENT";
const CANCELLATION_FEE: &str = "CANCELLATION_FEE";
const SAFETY_COMPENSATION: &str = "SAFETY_COMPENSATION";
/// Dipakai hanya bila jasanya sudah dihapus dari katalog.
const DEFAULT_WARRANTY_DAYS: i32 = 14;
const TIP: &str = "TIP";
pub(crate) const WALLET_METHOD: &str = "WALLET";
const WALLET_PROVIDER: &str = "doku_wallet";
/// Selama ini tagihan DOKU Wallet menutup jalan bayar lain agar pelanggan tidak tertagih dua kali.
const WALLET_INVOICE_DAYS: i64 = 7;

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
    /// Halaman bayar DOKU; buka tautan ini di browser/webview.
    pub checkout_url: Option<String>,
    pub amount_rp: i64,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub paid_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookProcessDto {
    pub external_ref: String,
    /// `PAID`, `PAID_NEEDS_REFUND`, atau `IGNORED`.
    pub status: String,
    pub already_processed: bool,
    pub journal_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MitraWalletDto {
    pub mitra_id: Uuid,
    pub available_balance_rp: i64,
    /// Sedang dalam proses pencairan dan sudah dikurangkan dari `available_balance_rp`.
    pub pending_payout_rp: i64,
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
    pub failure_reason: Option<String>,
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
    pub payout_discrepancy_rp: i64,
    pub bank_disbursement_credit_rp: i64,
    pub open_refunds_count: i64,
    pub open_refunds_total_rp: i64,
    pub refund_discrepancy_rp: i64,
    pub negative_mitra_balances: i64,
    pub stuck_payouts_count: i64,
    pub healthy: bool,
}

impl LedgerService {
    pub async fn create_order_checkout(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        method: Option<String>,
    ) -> AppResult<PaymentInvoiceDto> {
        let method = self.normalize_method(method.as_deref())?;
        let mut tx = self.pool.begin().await?;
        let order = lock_order_tx(&mut tx, order_id).await?;
        if order.customer_id != customer_id {
            return Err(AppError::Forbidden);
        }

        let (purpose, amount_rp) = amount_due(&order).ok_or_else(|| {
            AppError::Conflict(
                "Order belum selesai atau tidak memiliki tagihan aktif untuk dibayar.".to_owned(),
            )
        })?;

        if let Some(existing) = repo::find_pending_invoice_tx(&mut tx, order.id, purpose).await? {
            let now = Utc::now();
            if existing.method == WALLET_METHOD {
                return Err(AppError::Conflict(
                    "Pembayaran dari DOKU Wallet sedang diproses. Tunggu sebentar, ya.".to_owned(),
                ));
            }
            if existing.checkout_url.is_none() && existing.created_at > now - Duration::minutes(1) {
                return Err(AppError::Conflict(
                    "Tagihan sedang dibuat. Tunggu sebentar lalu coba lagi, ya.".to_owned(),
                ));
            }
            let reusable = existing.checkout_url.is_some()
                && existing.amount_rp == amount_rp
                && existing.method == method
                && existing.provider == self.payment.provider_name()
                && existing.expires_at > now + Duration::minutes(REUSE_MIN_REMAINING_MINUTES);
            if reusable {
                return Ok(to_invoice_dto(existing));
            }
            repo::expire_pending_invoices_tx(&mut tx, order.id, purpose).await?;
        }

        self.issue_invoice(tx, &order, purpose, amount_rp, method)
            .await
    }

    pub async fn latest_invoice(&self, order_id: Uuid) -> AppResult<Option<PaymentInvoiceDto>> {
        Ok(repo::find_latest_invoice(&self.pool, order_id)
            .await?
            .map(to_invoice_dto))
    }

    /// Tagihan yang akan dibayar dari DOKU Wallet. `None` bila tidak ada yang harus dibayar atau
    /// pelanggan sedang membayar lewat QRIS/VA.
    pub(crate) async fn open_wallet_invoice(
        &self,
        order_id: Uuid,
    ) -> AppResult<Option<PaymentInvoiceRow>> {
        let mut tx = self.pool.begin().await?;
        let order = lock_order_tx(&mut tx, order_id).await?;
        let Some((purpose, amount_rp)) = wallet_due(&order) else {
            return Ok(None);
        };
        if let Some(existing) = repo::find_pending_invoice_tx(&mut tx, order.id, purpose).await? {
            if existing.method == WALLET_METHOD {
                return Ok(Some(existing));
            }
            if existing.expires_at > Utc::now() {
                return Ok(None);
            }
            repo::expire_pending_invoices_tx(&mut tx, order.id, purpose).await?;
        }
        let invoice = repo::insert_pending_invoice_tx(
            &mut tx,
            &NewInvoiceInsert {
                order_id: order.id,
                purpose: purpose.to_owned(),
                provider: WALLET_PROVIDER.to_owned(),
                external_ref: format!("MTLDW{}", Uuid::new_v4().simple()),
                method: WALLET_METHOD.to_owned(),
                amount_rp,
                expires_at: Utc::now() + Duration::days(WALLET_INVOICE_DAYS),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Some(invoice))
    }

    /// Pelanggan memilih DOKU Wallet: tagihan QRIS/VA yang belum dibayar ditutup.
    pub(crate) async fn close_other_invoices(&self, order_id: Uuid) -> AppResult<()> {
        let mut tx = self.pool.begin().await?;
        let order = lock_order_tx(&mut tx, order_id).await?;
        if let Some((purpose, _)) = amount_due(&order)
            && let Some(open) = repo::find_pending_invoice_tx(&mut tx, order.id, purpose).await?
            && open.method != WALLET_METHOD
        {
            repo::expire_pending_invoices_tx(&mut tx, order.id, purpose).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn create_tip_checkout(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        amount_rp: i64,
        method: Option<String>,
    ) -> AppResult<PaymentInvoiceDto> {
        if !(MIN_TIP_RP..=MAX_TIP_RP).contains(&amount_rp) {
            return Err(AppError::Validation(
                "Nominal tip harus antara Rp5.000 dan Rp1.000.000.".to_owned(),
            ));
        }
        let method = self.normalize_method(method.as_deref())?;

        let mut tx = self.pool.begin().await?;
        let order = lock_order_tx(&mut tx, order_id).await?;
        if order.customer_id != customer_id {
            return Err(AppError::Forbidden);
        }
        if order.status != "COMPLETED" || order.mitra_id.is_none() {
            return Err(AppError::Conflict(
                "Tip hanya dapat diberikan setelah pesanan selesai dan dibayar lunas.".to_owned(),
            ));
        }
        self.issue_invoice(tx, &order, TIP, amount_rp, method).await
    }

    /// Invoice disimpan dulu baru DOKU dipanggil, sehingga setiap pembayaran pasti punya catatan
    /// dan tidak ada koneksi database yang tertahan selama menunggu DOKU.
    async fn issue_invoice(
        &self,
        mut tx: Transaction<'_, Postgres>,
        order: &OrderRow,
        purpose: &str,
        amount_rp: i64,
        method: String,
    ) -> AppResult<PaymentInvoiceDto> {
        let unique = Uuid::new_v4().simple().to_string();
        let prefix = match purpose {
            ORDER_PAYMENT => "ORD",
            CANCELLATION_FEE => "FEE",
            _ => "TIP",
        };
        let invoice = repo::insert_pending_invoice_tx(
            &mut tx,
            &NewInvoiceInsert {
                order_id: order.id,
                purpose: purpose.to_owned(),
                provider: self.payment.provider_name().to_owned(),
                // Maksimal 30 karakter agar diterima semua kanal bank DOKU.
                external_ref: format!("MTL{prefix}{}", &unique[..24]),
                method: method.clone(),
                amount_rp,
                expires_at: Utc::now() + Duration::minutes(5),
            },
        )
        .await?;
        tx.commit().await?;

        let result = self
            .payment
            .create_checkout(CreateCheckoutInput {
                external_ref: invoice.external_ref.clone(),
                order_id: order.id,
                amount_rp,
                method,
                customer_name: format!("Pelanggan {}", order.code),
            })
            .await;
        match result {
            Ok(checkout) => {
                let row = repo::set_invoice_checkout(&self.pool, invoice.id, &checkout).await?;
                Ok(to_invoice_dto(row))
            }
            Err(err) => {
                repo::mark_invoice_failed(&self.pool, invoice.id).await?;
                Err(err)
            }
        }
    }

    /// Menangani notifikasi pembayaran DOKU: verifikasi tanda tangan, cek ulang status langsung
    /// ke DOKU, lalu bukukan. Balasan non-2xx membuat DOKU mengirim ulang notifikasinya.
    pub async fn handle_doku_webhook(
        &self,
        headers: &NotificationHeaders,
        raw_body: &[u8],
    ) -> AppResult<WebhookProcessDto> {
        let notification = self.payment.verify_notification(headers, raw_body)?;
        if notification.status != "SUCCESS" {
            // Menurut DOKU, FAILED pada Checkout belum final karena pelanggan masih bisa mencoba lagi.
            return Ok(WebhookProcessDto {
                external_ref: notification.external_ref,
                status: "IGNORED".to_owned(),
                already_processed: false,
                journal_id: None,
            });
        }

        let inquiry = self
            .payment
            .inquire_payment(&notification.external_ref)
            .await?;
        if inquiry.status != PaymentInquiryStatus::Paid {
            return Err(AppError::ExternalService(format!(
                "Notifikasi {} SUCCESS tetapi status DOKU {:?}",
                notification.external_ref, inquiry.status
            )));
        }
        self.apply_payment(
            &notification.external_ref,
            inquiry.amount_rp.unwrap_or(notification.amount_rp),
        )
        .await
    }

    /// Membukukan uang yang sudah pasti diterima, tepat satu kali per invoice.
    /// Uang yang tidak bisa dipakai membayar order dicatat sebagai utang refund, tidak pernah hilang.
    pub(crate) async fn apply_payment(
        &self,
        external_ref: &str,
        paid_rp: i64,
    ) -> AppResult<WebhookProcessDto> {
        if paid_rp <= 0 {
            return Err(AppError::ExternalService(
                "DOKU mengirim nominal pembayaran tidak valid.".to_owned(),
            ));
        }
        let found = repo::find_invoice_by_external_ref(&self.pool, external_ref)
            .await?
            .ok_or_else(|| AppError::NotFound("Invoice pembayaran tidak ditemukan.".to_owned()))?;
        let order = find_order_by_id(&self.pool, found.order_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Pesanan tagihan tidak ditemukan.".to_owned()))?;
        // Termasuk jasa yang sudah tidak dijual: garansinya tetap yang dijanjikan ke pelanggan.
        let warranty_days =
            catalog_pricing::find_services(&self.pool, std::slice::from_ref(&order.service_code))
                .await?
                .get(&order.service_code)
                .map_or(DEFAULT_WARRANTY_DAYS, |service| service.warranty_days);

        // Urutan kunci selalu order lalu invoice, sama dengan checkout, agar tidak saling mengunci.
        let mut tx = self.pool.begin().await?;
        let order = lock_order_tx(&mut tx, found.order_id).await?;
        let invoice = repo::lock_invoice_tx(&mut tx, found.id).await?;
        if matches!(invoice.status.as_str(), "PAID" | "REFUNDED") {
            return Ok(WebhookProcessDto {
                external_ref: invoice.external_ref,
                status: invoice.status,
                already_processed: true,
                journal_id: None,
            });
        }

        let (postings, refund_reason) = match plan_postings(&order, &invoice, paid_rp)? {
            PaymentPlan::Apply(postings) => (postings, None),
            PaymentPlan::Refund(reason) => {
                (build_unapplied_payment_postings(paid_rp)?, Some(reason))
            }
        };

        repo::mark_invoice_paid_tx(&mut tx, invoice.id, paid_rp, refund_reason.is_some()).await?;
        let (journal_id, _) = post_balanced_journal_tx(
            &mut tx,
            &format!("doku:paid:{}", invoice.external_ref),
            &invoice.purpose,
            invoice.id,
            &format!("Pelunasan {} ref {}", invoice.purpose, invoice.external_ref),
            &postings,
        )
        .await?;

        if let Some(reason) = refund_reason {
            repo::insert_refund_tx(
                &mut tx,
                &NewRefund {
                    order_id: order.id,
                    invoice_id: Some(invoice.id),
                    amount_rp: paid_rp,
                    reason: reason.to_owned(),
                    created_by: None,
                    damage_report_id: None,
                },
            )
            .await?;
            tx.commit().await?;
            tracing::error!(
                external_ref = %invoice.external_ref,
                paid_rp,
                reason,
                "pembayaran masuk tidak bisa dipakai, masuk antrean refund"
            );
            return Ok(WebhookProcessDto {
                external_ref: invoice.external_ref,
                status: "PAID_NEEDS_REFUND".to_owned(),
                already_processed: false,
                journal_id: Some(journal_id),
            });
        }

        match invoice.purpose.as_str() {
            ORDER_PAYMENT => mark_order_completed_tx(&mut tx, &order, warranty_days).await?,
            TIP => mark_tip_paid_tx(&mut tx, order.id, paid_rp).await?,
            SAFETY_COMPENSATION => {
                transition_safety_compensation_tx(&mut tx, order.id, "HOLD", "POSTED").await?;
            }
            _ => mark_cancellation_fee_paid_tx(&mut tx, order.id, paid_rp).await?,
        }
        if invoice.purpose != TIP {
            repo::expire_pending_invoices_tx(&mut tx, order.id, &invoice.purpose).await?;
        }

        insert_outbox_event_tx(
            &mut tx,
            "PAYMENT_SETTLED",
            "CRITICAL",
            &serde_json::json!({
                "invoice_id": invoice.id,
                "order_id": order.id,
                "customer_id": order.customer_id,
                "purpose": invoice.purpose,
                "amount_rp": paid_rp,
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

    /// Cadangan bila notifikasi DOKU tidak sampai: menanyakan sendiri status tagihan yang terbuka.
    /// Mengembalikan jumlah pembayaran yang baru dibukukan.
    pub async fn poll_open_invoices(&self) -> AppResult<usize> {
        let mut applied = 0_usize;
        // Simulator selalu menjawab "lunas", jadi tidak boleh ikut polling.
        if self.payment.provider_name() != SIMULATOR_PROVIDER {
            for invoice in
                repo::list_invoices_to_poll(&self.pool, self.payment.provider_name()).await?
            {
                match self.poll_invoice(&invoice).await {
                    Ok(true) => applied += 1,
                    Ok(false) => {}
                    Err(err) => tracing::warn!(
                        error = %err,
                        external_ref = %invoice.external_ref,
                        "cek status tagihan DOKU gagal"
                    ),
                }
            }
        }
        repo::expire_overdue_invoices(&self.pool).await?;
        Ok(applied)
    }

    async fn poll_invoice(&self, invoice: &PaymentInvoiceRow) -> AppResult<bool> {
        repo::touch_invoice_inquired(&self.pool, invoice.id).await?;
        let inquiry = self.payment.inquire_payment(&invoice.external_ref).await?;
        if inquiry.status != PaymentInquiryStatus::Paid {
            return Ok(false);
        }
        let amount_rp = inquiry.amount_rp.ok_or_else(|| {
            AppError::ExternalService("Status DOKU lunas tanpa nominal pembayaran.".to_owned())
        })?;
        let result = self.apply_payment(&invoice.external_ref, amount_rp).await?;
        Ok(!result.already_processed)
    }

    pub async fn get_mitra_wallet(&self, mitra_account_id: Uuid) -> AppResult<MitraWalletDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let summary =
            repo::get_mitra_wallet_balance(&self.pool, &mitra_payable_code(mitra_id)).await?;
        let pending_payout_rp = repo::sum_active_payouts(&self.pool, mitra_id).await?;
        let payout_held = match get_verified_payout_bank(&self.pool, mitra_id).await {
            Ok(_) => false,
            Err(AppError::Conflict(_)) => true,
            Err(err) => return Err(err),
        };
        let payouts = repo::list_mitra_payout_items(&self.pool, mitra_id).await?;

        Ok(MitraWalletDto {
            mitra_id,
            available_balance_rp: summary
                .available_balance_rp
                .checked_sub(pending_payout_rp)
                .ok_or(AppError::ArithmeticOverflow)?,
            pending_payout_rp,
            total_earned_rp: summary.total_credited_rp,
            total_paid_out_rp: summary.total_debited_rp,
            payout_cooldown_active: payout_held,
            payouts: payouts.into_iter().map(to_payout_item_dto).collect(),
        })
    }

    pub async fn run_daily_reconciliation(&self) -> AppResult<ReconciliationReportDto> {
        let row = repo::run_daily_reconciliation(&self.pool).await?;
        let clearing_discrepancy_rp = row.paid_invoices_total_rp - row.clearing_debit_total_rp;
        let payout_discrepancy_rp = row.settled_payouts_total_rp - row.journaled_payouts_total_rp;
        let refund_discrepancy_rp = row.open_refunds_total_rp - row.refund_payable_balance_rp;
        let healthy = row.unbalanced_journals == 0
            && clearing_discrepancy_rp == 0
            && payout_discrepancy_rp == 0
            && refund_discrepancy_rp == 0
            && row.open_refunds_count == 0
            && row.negative_mitra_balances == 0
            && row.stuck_payouts_count == 0;

        Ok(ReconciliationReportDto {
            unbalanced_journals: row.unbalanced_journals,
            paid_invoices_total_rp: row.paid_invoices_total_rp,
            clearing_debit_total_rp: row.clearing_debit_total_rp,
            clearing_discrepancy_rp,
            settled_payouts_total_rp: row.settled_payouts_total_rp,
            payout_discrepancy_rp,
            bank_disbursement_credit_rp: row.bank_disbursement_credit_rp,
            open_refunds_count: row.open_refunds_count,
            open_refunds_total_rp: row.open_refunds_total_rp,
            refund_discrepancy_rp,
            negative_mitra_balances: row.negative_mitra_balances,
            stuck_payouts_count: row.stuck_payouts_count,
            healthy,
        })
    }

    fn normalize_method(&self, raw: Option<&str>) -> AppResult<String> {
        let method = raw.unwrap_or("QRIS").trim().to_ascii_uppercase();
        match method.as_str() {
            "QRIS" | "VA" => Ok(method),
            "SIMULATOR" if self.payment.provider_name() == SIMULATOR_PROVIDER => Ok(method),
            _ => Err(AppError::Validation(
                "Metode pembayaran harus QRIS atau VA.".to_owned(),
            )),
        }
    }
}

enum PaymentPlan {
    Apply(Vec<LedgerPosting>),
    Refund(&'static str),
}

/// Yang harus dibayar pelanggan sekarang: `(tujuan, nominal)`.
pub(crate) fn amount_due(order: &OrderRow) -> Option<(&'static str, i64)> {
    match order.status.as_str() {
        "AWAITING_PAYMENT" => Some((ORDER_PAYMENT, order.locked_total_rp)),
        "CANCELLED" => Some((CANCELLATION_FEE, outstanding_fee(order))),
        _ => None,
    }
    .filter(|(_, amount_rp)| *amount_rp > 0)
}

/// Yang diambil dari dana tertahan di DOKU Wallet. Ganti ongkos mitra yang berhenti demi
/// keselamatan hanya pernah diambil dari sini, tidak ditagihkan ke pelanggan.
pub(crate) fn wallet_due(order: &OrderRow) -> Option<(&'static str, i64)> {
    if order.safety_compensation_status == "HOLD" {
        Some((SAFETY_COMPENSATION, order.safety_compensation_rp))
    } else {
        amount_due(order)
    }
}

fn outstanding_fee(order: &OrderRow) -> i64 {
    if order.cancellation_fee_waived {
        0
    } else {
        (order.cancellation_fee_rp - order.cancellation_fee_paid_rp).max(0)
    }
}

fn plan_postings(
    order: &OrderRow,
    invoice: &PaymentInvoiceRow,
    paid_rp: i64,
) -> AppResult<PaymentPlan> {
    if paid_rp != invoice.amount_rp {
        return Ok(PaymentPlan::Refund("Nominal dibayar berbeda dari tagihan"));
    }
    match (invoice.purpose.as_str(), order.mitra_id) {
        (ORDER_PAYMENT, _) if order.status != "AWAITING_PAYMENT" => Ok(PaymentPlan::Refund(
            "Pembayaran ganda atau order tidak lagi menunggu pembayaran",
        )),
        (ORDER_PAYMENT, _) if order.locked_total_rp != paid_rp => Ok(PaymentPlan::Refund(
            "Total order berubah setelah tagihan dibuat",
        )),
        (ORDER_PAYMENT, _) => Ok(PaymentPlan::Apply(build_order_payment_postings(order)?)),
        (CANCELLATION_FEE, _) if outstanding_fee(order) != paid_rp => Ok(PaymentPlan::Refund(
            "Denda pembatalan sudah lunas atau dibebaskan",
        )),
        (CANCELLATION_FEE, mitra_id) => Ok(PaymentPlan::Apply(build_cancellation_fee_postings(
            mitra_id, paid_rp,
        )?)),
        (SAFETY_COMPENSATION, Some(mitra_id))
            if order.safety_compensation_status == "HOLD"
                && order.safety_compensation_rp == paid_rp =>
        {
            Ok(PaymentPlan::Apply(build_cancellation_fee_postings(
                Some(mitra_id),
                paid_rp,
            )?))
        }
        (TIP, Some(mitra_id)) => Ok(PaymentPlan::Apply(build_tip_payment_postings(
            mitra_id, paid_rp,
        )?)),
        _ => Ok(PaymentPlan::Refund("Tagihan tidak punya tujuan yang sah")),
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
        checkout_url: row.checkout_url,
        amount_rp: row.amount_rp,
        status: row.status,
        expires_at: row.expires_at,
        paid_at: row.paid_at,
    }
}

pub(crate) fn to_payout_item_dto(row: PayoutItemRow) -> PayoutItemDto {
    PayoutItemDto {
        id: row.id,
        mitra_id: row.mitra_id,
        amount_rp: row.amount_rp,
        bank_code: row.bank_code,
        account_number_masked: row.account_number_masked,
        doku_ref: row.doku_ref,
        status: row.status,
        failure_reason: row.failure_reason,
    }
}
