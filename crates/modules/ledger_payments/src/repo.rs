use chrono::{DateTime, NaiveDate, Utc};
use shared::AppResult;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

const INVOICE_COLUMNS: &str =
    "id, order_id, purpose, provider, external_ref, method, va_number, qr_string, checkout_url,
     amount_rp, status, needs_refund, expires_at, paid_at, created_at";
const ITEM_COLUMNS: &str =
    "id, batch_id, mitra_id, amount_rp, bank_code, account_number_masked, bank_account_number,
     doku_ref, status, failure_reason, fee_rp, admin_fee_rp, is_quest_reward, created_at, updated_at";
const BATCH_COLUMNS: &str =
    "id, period_start, period_end, status, approved_by, processed_at, created_at";
const REFUND_COLUMNS: &str =
    "id, order_id, invoice_id, amount_rp, reason, status, transfer_ref, created_at, completed_at";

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
    pub checkout_url: Option<String>,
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
    pub bank_account_number: Option<String>,
    pub doku_ref: Option<String>,
    pub status: String,
    pub failure_reason: Option<String>,
    /// Biaya DOKU yang ditanggung Mintol.
    pub fee_rp: Option<i64>,
    /// Biaya tarik yang dipotong dari saldo mitra.
    pub admin_fee_rp: i64,
    pub is_quest_reward: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl PayoutItemRow {
    /// Yang benar-benar masuk ke rekening mitra.
    #[must_use]
    pub fn net_rp(&self) -> i64 {
        self.amount_rp - self.admin_fee_rp
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct RefundRow {
    pub id: Uuid,
    pub order_id: Uuid,
    pub invoice_id: Option<Uuid>,
    pub amount_rp: i64,
    pub reason: String,
    pub status: String,
    pub transfer_ref: Option<String>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReconciliationRow {
    pub unbalanced_journals: i64,
    pub paid_invoices_total_rp: i64,
    pub clearing_debit_total_rp: i64,
    pub settled_payouts_total_rp: i64,
    pub journaled_payouts_total_rp: i64,
    pub bank_disbursement_credit_rp: i64,
    pub open_refunds_count: i64,
    pub open_refunds_total_rp: i64,
    pub refund_payable_balance_rp: i64,
    pub negative_mitra_balances: i64,
    pub stuck_payouts_count: i64,
}

pub struct NewInvoiceInsert {
    pub order_id: Uuid,
    pub purpose: String,
    pub provider: String,
    pub external_ref: String,
    pub method: String,
    pub amount_rp: i64,
    pub expires_at: DateTime<Utc>,
}

pub struct NewPayoutItem {
    pub mitra_id: Uuid,
    pub amount_rp: i64,
    pub bank_code: String,
    pub account_number_masked: String,
}

pub struct NewRefund {
    pub order_id: Uuid,
    pub invoice_id: Option<Uuid>,
    pub amount_rp: i64,
    pub reason: String,
    pub created_by: Option<Uuid>,
    pub damage_report_id: Option<Uuid>,
}

/// Mengunci satu proses keuangan (mis. pembuatan batch payout) sampai transaksi selesai.
pub async fn advisory_lock_tx(tx: &mut Transaction<'_, Postgres>, key: &str) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('ledger:' || $1, 0))")
        .bind(key)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn insert_pending_invoice_tx(
    tx: &mut Transaction<'_, Postgres>,
    input: &NewInvoiceInsert,
) -> AppResult<PaymentInvoiceRow> {
    let sql = format!(
        "INSERT INTO ledger_payments.payment_invoices (
            order_id, purpose, provider, external_ref, method, amount_rp, status, expires_at
         )
         VALUES ($1, $2, $3, $4, $5, $6, 'PENDING', $7)
         RETURNING {INVOICE_COLUMNS}"
    );
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(&sql)
        .bind(input.order_id)
        .bind(&input.purpose)
        .bind(&input.provider)
        .bind(&input.external_ref)
        .bind(&input.method)
        .bind(input.amount_rp)
        .bind(input.expires_at)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row)
}

pub async fn set_invoice_checkout(
    pool: &PgPool,
    invoice_id: Uuid,
    checkout: &adapters::CheckoutResult,
) -> AppResult<PaymentInvoiceRow> {
    let sql = format!(
        "UPDATE ledger_payments.payment_invoices
         SET checkout_url = $2, va_number = $3, qr_string = $4, expires_at = $5, updated_at = NOW()
         WHERE id = $1
         RETURNING {INVOICE_COLUMNS}"
    );
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(&sql)
        .bind(invoice_id)
        .bind(&checkout.checkout_url)
        .bind(&checkout.va_number)
        .bind(&checkout.qr_string)
        .bind(checkout.expires_at)
        .fetch_one(pool)
        .await?;
    Ok(row)
}

pub async fn mark_invoice_failed(pool: &PgPool, invoice_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.payment_invoices
         SET status = 'FAILED', updated_at = NOW()
         WHERE id = $1 AND status = 'PENDING'",
    )
    .bind(invoice_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn find_pending_invoice_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    purpose: &str,
) -> AppResult<Option<PaymentInvoiceRow>> {
    let sql = format!(
        "SELECT {INVOICE_COLUMNS} FROM ledger_payments.payment_invoices
         WHERE order_id = $1 AND purpose = $2 AND status = 'PENDING'
         ORDER BY created_at DESC
         LIMIT 1
         FOR UPDATE"
    );
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(&sql)
        .bind(order_id)
        .bind(purpose)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row)
}

/// Menutup tagihan aktif lain. Tagihan tertutup yang ternyata tetap dibayar masih terdeteksi polling.
pub async fn expire_pending_invoices_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    purpose: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.payment_invoices
         SET status = 'EXPIRED', updated_at = NOW()
         WHERE order_id = $1 AND purpose = $2 AND status = 'PENDING'",
    )
    .bind(order_id)
    .bind(purpose)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Tagihan terakhir pesanan ini, di luar tip.
pub async fn find_latest_invoice(
    pool: &PgPool,
    order_id: Uuid,
) -> AppResult<Option<PaymentInvoiceRow>> {
    let row = sqlx::query_as(&format!(
        "SELECT {INVOICE_COLUMNS} FROM ledger_payments.payment_invoices
         WHERE order_id = $1 AND purpose <> 'TIP'
         ORDER BY (status = 'PAID') DESC, created_at DESC LIMIT 1"
    ))
    .bind(order_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn find_invoice_by_external_ref(
    pool: &PgPool,
    external_ref: &str,
) -> AppResult<Option<PaymentInvoiceRow>> {
    let sql = format!(
        "SELECT {INVOICE_COLUMNS} FROM ledger_payments.payment_invoices WHERE external_ref = $1"
    );
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(&sql)
        .bind(external_ref)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub async fn lock_invoice_tx(
    tx: &mut Transaction<'_, Postgres>,
    invoice_id: Uuid,
) -> AppResult<PaymentInvoiceRow> {
    let sql = format!(
        "SELECT {INVOICE_COLUMNS} FROM ledger_payments.payment_invoices WHERE id = $1 FOR UPDATE"
    );
    let row = sqlx::query_as::<_, PaymentInvoiceRow>(&sql)
        .bind(invoice_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row)
}

pub async fn mark_invoice_paid_tx(
    tx: &mut Transaction<'_, Postgres>,
    invoice_id: Uuid,
    paid_amount_rp: i64,
    needs_refund: bool,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.payment_invoices
         SET status = 'PAID', paid_at = NOW(), paid_amount_rp = $2, needs_refund = $3,
             updated_at = NOW()
         WHERE id = $1",
    )
    .bind(invoice_id)
    .bind(paid_amount_rp)
    .bind(needs_refund)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Tagihan yang perlu dicek ke DOKU. Tagihan tertutup tetap dicek (lebih jarang) sampai 24 jam
/// setelah jatuh tempo, karena halaman bayarnya bisa saja sudah terlanjur dipakai pelanggan.
pub async fn list_invoices_to_poll(
    pool: &PgPool,
    provider: &str,
) -> AppResult<Vec<PaymentInvoiceRow>> {
    let sql = format!(
        "SELECT {INVOICE_COLUMNS} FROM ledger_payments.payment_invoices
         WHERE provider = $1
           AND status IN ('PENDING', 'EXPIRED')
           AND created_at < NOW() - INTERVAL '1 minute'
           AND expires_at > NOW() - INTERVAL '24 hours'
           AND (last_inquired_at IS NULL
                OR last_inquired_at < NOW() - CASE WHEN status = 'PENDING'
                    THEN INTERVAL '1 minute' ELSE INTERVAL '30 minutes' END)
         ORDER BY last_inquired_at ASC NULLS FIRST
         LIMIT 50"
    );
    let rows = sqlx::query_as::<_, PaymentInvoiceRow>(&sql)
        .bind(provider)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn touch_invoice_inquired(pool: &PgPool, invoice_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.payment_invoices SET last_inquired_at = NOW() WHERE id = $1",
    )
    .bind(invoice_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn expire_overdue_invoices(pool: &PgPool) -> AppResult<u64> {
    let res = sqlx::query(
        "UPDATE ledger_payments.payment_invoices
         SET status = 'EXPIRED', updated_at = NOW()
         WHERE status = 'PENDING' AND expires_at < NOW()",
    )
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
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

/// Saldo sisi kredit (kredit dikurangi debit) sebuah akun.
pub async fn credit_balance_tx(
    tx: &mut Transaction<'_, Postgres>,
    account_code: &str,
) -> AppResult<i64> {
    let balance: i64 = sqlx::query_scalar(
        "SELECT (COALESCE(SUM(e.credit_rp), 0) - COALESCE(SUM(e.debit_rp), 0))::bigint
         FROM ledger_payments.ledger_entries e
         JOIN ledger_payments.ledger_accounts a ON a.id = e.ledger_account_id
         WHERE a.code = $1",
    )
    .bind(account_code)
    .fetch_one(&mut **tx)
    .await?;
    Ok(balance)
}

pub async fn sum_active_payouts(pool: &PgPool, mitra_id: Uuid) -> AppResult<i64> {
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_rp), 0)::bigint FROM ledger_payments.payout_items
         WHERE mitra_id = $1 AND status IN ('PENDING', 'SENT')",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    Ok(total)
}

pub async fn list_mitra_payout_items(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<Vec<PayoutItemRow>> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM ledger_payments.payout_items
         WHERE mitra_id = $1
         ORDER BY created_at DESC
         LIMIT 50"
    );
    let rows = sqlx::query_as::<_, PayoutItemRow>(&sql)
        .bind(mitra_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// Saldo mitra dari pendapatan sampai akhir `period_end` (WIB) dikurangi semua pencairan.
/// Mitra dengan pencairan yang belum tuntas dilewati agar tidak dibayar dua kali.
pub async fn list_eligible_mitra_balances_tx(
    tx: &mut Transaction<'_, Postgres>,
    period_end: NaiveDate,
    min_payout_rp: i64,
) -> AppResult<Vec<EligibleMitraBalanceRow>> {
    let rows = sqlx::query_as::<_, EligibleMitraBalanceRow>(
        "SELECT mitra_id, available_balance_rp FROM (
            SELECT a.owner_id AS mitra_id,
                   (COALESCE(SUM(e.credit_rp) FILTER (
                        WHERE (e.created_at AT TIME ZONE 'Asia/Jakarta')::date <= $1
                    ), 0) - COALESCE(SUM(e.debit_rp), 0))::bigint AS available_balance_rp
            FROM ledger_payments.ledger_accounts a
            JOIN ledger_payments.ledger_entries e ON e.ledger_account_id = a.id
            WHERE a.owner_id IS NOT NULL
              AND a.account_type = 'LIABILITY'
              AND a.code LIKE 'LIABILITY:MITRA_PAYABLE:%'
            GROUP BY a.owner_id
         ) b
         WHERE b.available_balance_rp >= $2
           AND NOT EXISTS (
               SELECT 1 FROM ledger_payments.payout_items p
               WHERE p.mitra_id = b.mitra_id AND p.status IN ('PENDING', 'SENT')
           )",
    )
    .bind(period_end)
    .bind(min_payout_rp)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows)
}

pub async fn insert_payout_batch_tx(
    tx: &mut Transaction<'_, Postgres>,
    period_start: NaiveDate,
    period_end: NaiveDate,
    approved_by: Uuid,
    items: &[NewPayoutItem],
) -> AppResult<(PayoutBatchRow, Vec<PayoutItemRow>)> {
    let sql = format!(
        "INSERT INTO ledger_payments.payout_batches (period_start, period_end, status, approved_by)
         VALUES ($1, $2, 'APPROVED', $3)
         RETURNING {BATCH_COLUMNS}"
    );
    let batch = sqlx::query_as::<_, PayoutBatchRow>(&sql)
        .bind(period_start)
        .bind(period_end)
        .bind(approved_by)
        .fetch_one(&mut **tx)
        .await?;

    let item_sql = format!(
        "INSERT INTO ledger_payments.payout_items (
            batch_id, mitra_id, amount_rp, bank_code, account_number_masked, status
         )
         VALUES ($1, $2, $3, $4, $5, 'PENDING')
         RETURNING {ITEM_COLUMNS}"
    );
    let mut created_items = Vec::with_capacity(items.len());
    for new_item in items {
        let item = sqlx::query_as::<_, PayoutItemRow>(&item_sql)
            .bind(batch.id)
            .bind(new_item.mitra_id)
            .bind(new_item.amount_rp)
            .bind(&new_item.bank_code)
            .bind(&new_item.account_number_masked)
            .fetch_one(&mut **tx)
            .await?;
        created_items.push(item);
    }
    Ok((batch, created_items))
}

/// Tarik saldo yang diminta mitra: satu kumpulan berisi satu baris, tanpa persetujuan admin.
pub async fn insert_requested_payout_tx(
    tx: &mut Transaction<'_, Postgres>,
    today: NaiveDate,
    item: &NewPayoutItem,
    admin_fee_rp: i64,
    is_quest_reward: bool,
) -> AppResult<PayoutItemRow> {
    let sql = format!(
        "WITH batch AS (
             INSERT INTO ledger_payments.payout_batches (period_start, period_end, status)
             VALUES ($1, $1, 'APPROVED') RETURNING id AS new_batch_id
         )
         INSERT INTO ledger_payments.payout_items (
             batch_id, mitra_id, amount_rp, bank_code, account_number_masked, status,
             admin_fee_rp, is_quest_reward)
         SELECT new_batch_id, $2, $3, $4, $5, 'PENDING', $6, $7 FROM batch
         RETURNING {ITEM_COLUMNS}"
    );
    let row = sqlx::query_as::<_, PayoutItemRow>(&sql)
        .bind(today)
        .bind(item.mitra_id)
        .bind(item.amount_rp)
        .bind(&item.bank_code)
        .bind(&item.account_number_masked)
        .bind(admin_fee_rp)
        .bind(is_quest_reward)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row)
}

/// Jatah bebas biaya tarik yang sudah terpakai sejak `since`.
pub async fn count_quest_payouts(
    pool: &PgPool,
    mitra_id: Uuid,
    since: DateTime<Utc>,
) -> AppResult<i64> {
    let used = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ledger_payments.payout_items
         WHERE mitra_id = $1 AND is_quest_reward AND status <> 'FAILED' AND created_at >= $2",
    )
    .bind(mitra_id)
    .bind(since)
    .fetch_one(pool)
    .await?;
    Ok(used)
}

/// Permintaan mitra yang belum sempat dikirim karena gangguan sementara.
pub async fn list_waiting_requests(pool: &PgPool) -> AppResult<Vec<PayoutItemRow>> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM ledger_payments.payout_items
         WHERE status = 'PENDING'
           AND GREATEST(created_at, last_inquired_at) < NOW() - INTERVAL '5 minutes'
           AND batch_id IN (SELECT id FROM ledger_payments.payout_batches WHERE approved_by IS NULL)
         ORDER BY created_at LIMIT 50"
    );
    let rows = sqlx::query_as::<_, PayoutItemRow>(&sql)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn sum_settled_payouts(pool: &PgPool, mitra_id: Uuid) -> AppResult<i64> {
    let total = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_rp), 0)::bigint FROM ledger_payments.payout_items
         WHERE mitra_id = $1 AND status = 'SETTLED'",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    Ok(total)
}

pub async fn find_payout_batch(pool: &PgPool, batch_id: Uuid) -> AppResult<Option<PayoutBatchRow>> {
    let sql = format!("SELECT {BATCH_COLUMNS} FROM ledger_payments.payout_batches WHERE id = $1");
    let row = sqlx::query_as::<_, PayoutBatchRow>(&sql)
        .bind(batch_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

pub async fn list_batch_items(pool: &PgPool, batch_id: Uuid) -> AppResult<Vec<PayoutItemRow>> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM ledger_payments.payout_items
         WHERE batch_id = $1
         ORDER BY created_at ASC, id ASC"
    );
    let rows = sqlx::query_as::<_, PayoutItemRow>(&sql)
        .bind(batch_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

pub async fn find_payout_item(pool: &PgPool, item_id: Uuid) -> AppResult<Option<PayoutItemRow>> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM ledger_payments.payout_items WHERE id = $1");
    let row = sqlx::query_as::<_, PayoutItemRow>(&sql)
        .bind(item_id)
        .fetch_optional(pool)
        .await?;
    Ok(row)
}

/// Klaim atomik `PENDING -> SENT`. Hanya satu proses yang bisa menang, dan klaim disimpan
/// SEBELUM uang dikirim sehingga proses yang mati di tengah jalan tidak memicu kirim ulang.
pub async fn claim_payout_item(
    pool: &PgPool,
    item_id: Uuid,
    bank_code: &str,
    account_number: &str,
    account_number_masked: &str,
    fee_rp: i64,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE ledger_payments.payout_items
         SET status = 'SENT', bank_code = $2, bank_account_number = $3,
             account_number_masked = $4, fee_rp = $5, failure_reason = NULL,
             sent_at = NOW(), updated_at = NOW()
         WHERE id = $1 AND status = 'PENDING'",
    )
    .bind(item_id)
    .bind(bank_code)
    .bind(account_number)
    .bind(account_number_masked)
    .bind(fee_rp)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn mark_payout_item_settled_tx(
    tx: &mut Transaction<'_, Postgres>,
    item_id: Uuid,
    doku_ref: &str,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE ledger_payments.payout_items
         SET status = 'SETTLED', doku_ref = $2, failure_reason = NULL, updated_at = NOW()
         WHERE id = $1 AND status = 'SENT'",
    )
    .bind(item_id)
    .bind(doku_ref)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Menggagalkan item hanya bila statusnya masih `from_status`.
pub async fn mark_payout_item_failed_tx(
    tx: &mut Transaction<'_, Postgres>,
    item_id: Uuid,
    from_status: &str,
    reason: &str,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE ledger_payments.payout_items
         SET status = 'FAILED', failure_reason = $3, updated_at = NOW()
         WHERE id = $1 AND status = $2",
    )
    .bind(item_id)
    .bind(from_status)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Mencatat alasan tertunda tanpa mengubah status item.
pub async fn note_payout_item(pool: &PgPool, item_id: Uuid, reason: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.payout_items
         SET failure_reason = $2, last_inquired_at = NOW(), updated_at = NOW()
         WHERE id = $1 AND status IN ('PENDING', 'SENT')",
    )
    .bind(item_id)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_sent_items_to_poll(pool: &PgPool) -> AppResult<Vec<PayoutItemRow>> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM ledger_payments.payout_items
         WHERE status = 'SENT'
           AND (sent_at IS NULL OR sent_at < NOW() - INTERVAL '1 minute')
           AND (last_inquired_at IS NULL OR last_inquired_at < NOW() - INTERVAL '5 minutes')
         ORDER BY last_inquired_at ASC NULLS FIRST
         LIMIT 50"
    );
    let rows = sqlx::query_as::<_, PayoutItemRow>(&sql)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// Menyimpulkan status batch dari seluruh itemnya.
pub async fn refresh_batch_status(pool: &PgPool, batch_id: Uuid) -> AppResult<PayoutBatchRow> {
    let sql = format!(
        "UPDATE ledger_payments.payout_batches b
         SET status = s.status,
             processed_at = CASE WHEN s.status = 'PROCESSING' THEN NULL
                                 ELSE COALESCE(b.processed_at, NOW()) END
         FROM (
             SELECT CASE
                 WHEN BOOL_OR(status IN ('PENDING', 'SENT')) THEN 'PROCESSING'
                 WHEN BOOL_OR(status = 'SETTLED') THEN 'COMPLETED'
                 ELSE 'FAILED' END AS status
             FROM ledger_payments.payout_items WHERE batch_id = $1
         ) s
         WHERE b.id = $1
         RETURNING {}",
        BATCH_COLUMNS
            .split(", ")
            .map(|column| format!("b.{column}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let row = sqlx::query_as::<_, PayoutBatchRow>(&sql)
        .bind(batch_id)
        .fetch_one(pool)
        .await?;
    Ok(row)
}

pub async fn insert_refund_tx(
    tx: &mut Transaction<'_, Postgres>,
    input: &NewRefund,
) -> AppResult<RefundRow> {
    let sql = format!(
        "INSERT INTO ledger_payments.refunds
             (order_id, invoice_id, amount_rp, reason, created_by, damage_report_id)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING {REFUND_COLUMNS}"
    );
    let row = sqlx::query_as::<_, RefundRow>(&sql)
        .bind(input.order_id)
        .bind(input.invoice_id)
        .bind(input.amount_rp)
        .bind(&input.reason)
        .bind(input.created_by)
        .bind(input.damage_report_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row)
}

pub async fn list_refunds(pool: &PgPool, status: &str) -> AppResult<Vec<RefundRow>> {
    let sql = format!(
        "SELECT {REFUND_COLUMNS} FROM ledger_payments.refunds
         WHERE status = $1
         ORDER BY created_at ASC
         LIMIT 200"
    );
    let rows = sqlx::query_as::<_, RefundRow>(&sql)
        .bind(status)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// Mengembalikan `None` bila refund tidak ada atau sudah pernah diselesaikan.
pub async fn complete_refund_tx(
    tx: &mut Transaction<'_, Postgres>,
    refund_id: Uuid,
    transfer_ref: &str,
    completed_by: Uuid,
) -> AppResult<Option<RefundRow>> {
    let sql = format!(
        "UPDATE ledger_payments.refunds
         SET status = 'PAID', transfer_ref = $2, completed_by = $3, completed_at = NOW()
         WHERE id = $1 AND status = 'OPEN'
         RETURNING {REFUND_COLUMNS}"
    );
    let row = sqlx::query_as::<_, RefundRow>(&sql)
        .bind(refund_id)
        .bind(transfer_ref)
        .bind(completed_by)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some(invoice_id) = row.as_ref().and_then(|r| r.invoice_id) {
        sqlx::query(
            "UPDATE ledger_payments.payment_invoices
             SET status = 'REFUNDED', refunded_at = NOW(), updated_at = NOW()
             WHERE id = $1",
        )
        .bind(invoice_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(row)
}

/// Sisa uang pelanggan pada order yang masih boleh dikembalikan, dan apakah ada refund terbuka.
pub async fn refundable_amount_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
) -> AppResult<(i64, bool)> {
    let row: (i64, bool) = sqlx::query_as(
        "SELECT
            (COALESCE((SELECT SUM(COALESCE(paid_amount_rp, amount_rp))
                       FROM ledger_payments.payment_invoices
                       WHERE order_id = $1 AND status = 'PAID' AND purpose = 'ORDER_PAYMENT'
                         AND needs_refund = FALSE), 0)
             - COALESCE((SELECT SUM(amount_rp) FROM ledger_payments.refunds
                         WHERE order_id = $1 AND invoice_id IS NULL
                           AND damage_report_id IS NULL), 0))::bigint,
            EXISTS (SELECT 1 FROM ledger_payments.refunds
                    WHERE order_id = $1 AND invoice_id IS NULL
                           AND damage_report_id IS NULL AND status = 'OPEN')",
    )
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row)
}

pub async fn run_daily_reconciliation(pool: &PgPool) -> AppResult<ReconciliationRow> {
    let row = sqlx::query_as::<_, ReconciliationRow>(
        "WITH totals AS (
            SELECT a.code, a.owner_id, j.reference_type,
                   SUM(e.debit_rp) AS debit_rp, SUM(e.credit_rp) AS credit_rp
            FROM ledger_payments.ledger_entries e
            JOIN ledger_payments.ledger_accounts a ON a.id = e.ledger_account_id
            JOIN ledger_payments.ledger_journals j ON j.id = e.journal_id
            GROUP BY a.code, a.owner_id, j.reference_type
         )
         SELECT
            (SELECT COUNT(*)::bigint FROM (
                SELECT e.journal_id
                FROM ledger_payments.ledger_entries e
                GROUP BY e.journal_id
                HAVING SUM(e.debit_rp) <> SUM(e.credit_rp)
            ) u) AS unbalanced_journals,
            (SELECT COALESCE(SUM(COALESCE(paid_amount_rp, amount_rp)), 0)::bigint
             FROM ledger_payments.payment_invoices
             WHERE status IN ('PAID', 'REFUNDED')) AS paid_invoices_total_rp,
            (SELECT COALESCE(SUM(debit_rp), 0)::bigint FROM totals
             WHERE code = 'ASSET:DOKU_CLEARING') AS clearing_debit_total_rp,
            (SELECT COALESCE(SUM(amount_rp), 0)::bigint
             FROM ledger_payments.payout_items
             WHERE status = 'SETTLED') AS settled_payouts_total_rp,
            (SELECT COALESCE(SUM(debit_rp), 0)::bigint FROM totals
             WHERE reference_type = 'PAYOUT' AND owner_id IS NOT NULL) AS journaled_payouts_total_rp,
            (SELECT COALESCE(SUM(credit_rp), 0)::bigint FROM totals
             WHERE code = 'ASSET:BANK_DISBURSEMENT') AS bank_disbursement_credit_rp,
            (SELECT COUNT(*)::bigint FROM ledger_payments.refunds
             WHERE status = 'OPEN') AS open_refunds_count,
            (SELECT COALESCE(SUM(amount_rp), 0)::bigint FROM ledger_payments.refunds
             WHERE status = 'OPEN') AS open_refunds_total_rp,
            (SELECT COALESCE(SUM(credit_rp) - SUM(debit_rp), 0)::bigint FROM totals
             WHERE code = 'LIABILITY:CUSTOMER_REFUND_PAYABLE') AS refund_payable_balance_rp,
            (SELECT COUNT(*)::bigint FROM (
                SELECT owner_id FROM totals
                WHERE owner_id IS NOT NULL
                GROUP BY owner_id
                HAVING SUM(credit_rp) < SUM(debit_rp)
            ) n) AS negative_mitra_balances,
            (SELECT COUNT(*)::bigint FROM ledger_payments.payout_items
             WHERE status = 'SENT'
               AND COALESCE(sent_at, created_at) < NOW() - INTERVAL '24 hours') AS stuck_payouts_count",
    )
    .fetch_one(pool)
    .await?;
    Ok(row)
}
