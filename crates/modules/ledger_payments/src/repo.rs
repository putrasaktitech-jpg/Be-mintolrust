use chrono::{DateTime, NaiveDate, Utc};
use shared::AppResult;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct PaymentInvoiceRow {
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
    pub needs_refund: bool,
    pub expires_at: DateTime<Utc>,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WalletBalanceRow {
    pub total_credited_rp: i64,
    pub total_debited_rp: i64,
    pub available_balance_rp: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct EligibleMitraBalanceRow {
    pub mitra_id: Uuid,
    pub available_balance_rp: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct PayoutBatchRow {
    pub id: Uuid,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub status: String,
    pub approved_by: Option<Uuid>,
    pub processed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PayoutItemRow {
    pub id: Uuid,
    pub batch_id: Uuid,
    pub mitra_id: Uuid,
    pub amount_rp: i64,
    pub bank_code: String,
    pub account_number_masked: String,
    pub doku_ref: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReconciliationRow {
    pub unbalanced_journals: i64,
    pub paid_invoices_total_rp: i64,
    pub clearing_debit_total_rp: i64,
    pub settled_payouts_total_rp: i64,
    pub bank_disbursement_credit_rp: i64,
}

pub struct NewInvoiceInsert {
    pub order_id: Uuid,
    pub purpose: String,
    pub provider: String,
    pub external_ref: String,
    pub method: String,
    pub va_number: Option<String>,
    pub qr_string: Option<String>,
    pub amount_rp: i64,
    pub expires_at: DateTime<Utc>,
}

pub async fn insert_invoice(
    pool: &PgPool,
    input: &NewInvoiceInsert,
) -> AppResult<PaymentInvoiceRow> {
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(
        "INSERT INTO ledger_payments.payment_invoices (
            order_id, purpose, provider, external_ref, method, va_number, qr_string, amount_rp, status, expires_at
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'PENDING', $9)
         RETURNING id, order_id, purpose, provider, external_ref, method, va_number, qr_string,
                   amount_rp, status, needs_refund, expires_at, paid_at, created_at",
    )
    .bind(input.order_id)
    .bind(&input.purpose)
    .bind(&input.provider)
    .bind(&input.external_ref)
    .bind(&input.method)
    .bind(&input.va_number)
    .bind(&input.qr_string)
    .bind(input.amount_rp)
    .bind(input.expires_at)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn find_invoice_by_external_ref_tx(
    tx: &mut Transaction<'_, Postgres>,
    external_ref: &str,
) -> AppResult<Option<PaymentInvoiceRow>> {
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(
        "SELECT id, order_id, purpose, provider, external_ref, method, va_number, qr_string,
                amount_rp, status, needs_refund, expires_at, paid_at, created_at
         FROM ledger_payments.payment_invoices
         WHERE external_ref = $1
         FOR UPDATE",
    )
    .bind(external_ref)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row)
}

pub async fn mark_invoice_paid_tx(
    tx: &mut Transaction<'_, Postgres>,
    invoice_id: Uuid,
) -> AppResult<PaymentInvoiceRow> {
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(
        "UPDATE ledger_payments.payment_invoices
         SET status = 'PAID', paid_at = NOW(), updated_at = NOW()
         WHERE id = $1
         RETURNING id, order_id, purpose, provider, external_ref, method, va_number, qr_string,
                   amount_rp, status, needs_refund, expires_at, paid_at, created_at",
    )
    .bind(invoice_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row)
}

pub async fn mark_invoice_needs_refund_tx(
    tx: &mut Transaction<'_, Postgres>,
    invoice_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.payment_invoices
         SET needs_refund = TRUE, updated_at = NOW()
         WHERE id = $1",
    )
    .bind(invoice_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn get_mitra_wallet_balance(
    pool: &PgPool,
    account_code: &str,
) -> AppResult<WalletBalanceRow> {
    let row = sqlx::query_as::<_, WalletBalanceRow>(
        "SELECT COALESCE(SUM(e.credit_rp), 0)::bigint AS total_credited_rp,
                COALESCE(SUM(e.debit_rp), 0)::bigint AS total_debited_rp,
                (COALESCE(SUM(e.credit_rp), 0) - COALESCE(SUM(e.debit_rp), 0))::bigint AS available_balance_rp
         FROM ledger_payments.ledger_accounts a
         LEFT JOIN ledger_payments.ledger_entries e ON e.ledger_account_id = a.id
         WHERE a.code = $1",
    )
    .bind(account_code)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn list_mitra_payout_items(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<Vec<PayoutItemRow>> {
    let rows = sqlx::query_as::<_, PayoutItemRow>(
        "SELECT id, batch_id, mitra_id, amount_rp, bank_code, account_number_masked, doku_ref, status, created_at
         FROM ledger_payments.payout_items
         WHERE mitra_id = $1
         ORDER BY created_at DESC
         LIMIT 50",
    )
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn list_eligible_mitra_balances(
    pool: &PgPool,
    min_payout_rp: i64,
) -> AppResult<Vec<EligibleMitraBalanceRow>> {
    let rows = sqlx::query_as::<_, EligibleMitraBalanceRow>(
        "SELECT a.owner_id AS mitra_id,
                (COALESCE(SUM(e.credit_rp), 0) - COALESCE(SUM(e.debit_rp), 0))::bigint AS available_balance_rp
         FROM ledger_payments.ledger_accounts a
         JOIN ledger_payments.ledger_entries e ON e.ledger_account_id = a.id
         WHERE a.owner_id IS NOT NULL
           AND a.account_type = 'LIABILITY'
           AND a.code LIKE 'LIABILITY:MITRA_PAYABLE:%'
         GROUP BY a.owner_id
         HAVING (COALESCE(SUM(e.credit_rp), 0) - COALESCE(SUM(e.debit_rp), 0)) >= $1",
    )
    .bind(min_payout_rp)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn insert_payout_batch(
    pool: &PgPool,
    period_start: NaiveDate,
    period_end: NaiveDate,
    approved_by: Uuid,
    items: &[(Uuid, i64, String, String)],
) -> AppResult<(PayoutBatchRow, Vec<PayoutItemRow>)> {
    let mut tx = pool.begin().await?;

    let batch = sqlx::query_as::<_, PayoutBatchRow>(
        "INSERT INTO ledger_payments.payout_batches (period_start, period_end, status, approved_by)
         VALUES ($1, $2, 'APPROVED', $3)
         RETURNING id, period_start, period_end, status, approved_by, processed_at, created_at",
    )
    .bind(period_start)
    .bind(period_end)
    .bind(approved_by)
    .fetch_one(&mut *tx)
    .await?;

    let mut created_items = Vec::with_capacity(items.len());
    for (mitra_id, amount_rp, bank_code, masked) in items {
        let item = sqlx::query_as::<_, PayoutItemRow>(
            "INSERT INTO ledger_payments.payout_items (
                batch_id, mitra_id, amount_rp, bank_code, account_number_masked, status
             )
             VALUES ($1, $2, $3, $4, $5, 'PENDING')
             RETURNING id, batch_id, mitra_id, amount_rp, bank_code, account_number_masked, doku_ref, status, created_at",
        )
        .bind(batch.id)
        .bind(mitra_id)
        .bind(amount_rp)
        .bind(bank_code)
        .bind(masked)
        .fetch_one(&mut *tx)
        .await?;
        created_items.push(item);
    }

    tx.commit().await?;
    Ok((batch, created_items))
}

pub async fn find_payout_batch(pool: &PgPool, batch_id: Uuid) -> AppResult<Option<PayoutBatchRow>> {
    let row = sqlx::query_as::<_, PayoutBatchRow>(
        "SELECT id, period_start, period_end, status, approved_by, processed_at, created_at
         FROM ledger_payments.payout_batches
         WHERE id = $1",
    )
    .bind(batch_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn list_batch_items(pool: &PgPool, batch_id: Uuid) -> AppResult<Vec<PayoutItemRow>> {
    let rows = sqlx::query_as::<_, PayoutItemRow>(
        "SELECT id, batch_id, mitra_id, amount_rp, bank_code, account_number_masked, doku_ref, status, created_at
         FROM ledger_payments.payout_items
         WHERE batch_id = $1
         ORDER BY created_at ASC",
    )
    .bind(batch_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn mark_payout_item_settled_tx(
    tx: &mut Transaction<'_, Postgres>,
    item_id: Uuid,
    doku_ref: &str,
) -> AppResult<PayoutItemRow> {
    let row = sqlx::query_as::<_, PayoutItemRow>(
        "UPDATE ledger_payments.payout_items
         SET status = 'SETTLED', doku_ref = $2, updated_at = NOW()
         WHERE id = $1
         RETURNING id, batch_id, mitra_id, amount_rp, bank_code, account_number_masked, doku_ref, status, created_at",
    )
    .bind(item_id)
    .bind(doku_ref)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row)
}

pub async fn mark_payout_item_failed(pool: &PgPool, item_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.payout_items
         SET status = 'FAILED', updated_at = NOW()
         WHERE id = $1",
    )
    .bind(item_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_batch_completed(pool: &PgPool, batch_id: Uuid) -> AppResult<PayoutBatchRow> {
    let row = sqlx::query_as::<_, PayoutBatchRow>(
        "UPDATE ledger_payments.payout_batches
         SET status = 'COMPLETED', processed_at = NOW()
         WHERE id = $1
         RETURNING id, period_start, period_end, status, approved_by, processed_at, created_at",
    )
    .bind(batch_id)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn run_daily_reconciliation(pool: &PgPool) -> AppResult<ReconciliationRow> {
    let row = sqlx::query_as::<_, ReconciliationRow>(
        "SELECT
            (SELECT COUNT(*)::bigint FROM (
                SELECT j.id
                FROM ledger_payments.ledger_journals j
                JOIN ledger_payments.ledger_entries e ON e.journal_id = j.id
                GROUP BY j.id
                HAVING COALESCE(SUM(e.debit_rp), 0) <> COALESCE(SUM(e.credit_rp), 0)
            ) u) AS unbalanced_journals,
            (SELECT COALESCE(SUM(amount_rp), 0)::bigint
             FROM ledger_payments.payment_invoices
             WHERE status = 'PAID') AS paid_invoices_total_rp,
            (SELECT COALESCE(SUM(e.debit_rp), 0)::bigint
             FROM ledger_payments.ledger_entries e
             JOIN ledger_payments.ledger_accounts a ON a.id = e.ledger_account_id
             WHERE a.code = 'ASSET:DOKU_CLEARING') AS clearing_debit_total_rp,
            (SELECT COALESCE(SUM(amount_rp), 0)::bigint
             FROM ledger_payments.payout_items
             WHERE status = 'SETTLED') AS settled_payouts_total_rp,
            (SELECT COALESCE(SUM(e.credit_rp), 0)::bigint
             FROM ledger_payments.ledger_entries e
             JOIN ledger_payments.ledger_accounts a ON a.id = e.ledger_account_id
             WHERE a.code = 'ASSET:BANK_DISBURSEMENT') AS bank_disbursement_credit_rp",
    )
    .fetch_one(pool)
    .await?;
    Ok(row)
}
