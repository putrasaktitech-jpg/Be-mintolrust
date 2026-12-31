use chrono::{DateTime, Utc};
use shared::AppResult;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

const LINK_COLUMNS: &str =
    "account_id, status, ref, reference_no, name, doku_account_id, link_id, auth_code_enc,
     confirm_hash, access_token_enc, access_token_expires_at, refresh_token_enc, unlink_ref,
     unlink_reference_no, updated_at";
const HOLD_COLUMNS: &str =
    "id, account_id, order_id, order_code, hold_ref, reference_no, amount_rp,
     captured_rp, status, expires_at, op, op_ref, op_amount_rp, op_at, updated_at";

/// Sengaja tidak menurunkan `Debug` agar token tidak ikut tercetak di log.
#[derive(Clone, FromRow)]
pub struct WalletLinkRow {
    pub account_id: Uuid,
    pub status: String,
    #[sqlx(rename = "ref")]
    pub link_ref: String,
    pub reference_no: Option<String>,
    pub name: String,
    pub doku_account_id: Option<String>,
    pub link_id: Option<String>,
    pub auth_code_enc: Option<String>,
    pub confirm_hash: Option<String>,
    pub access_token_enc: Option<String>,
    pub access_token_expires_at: Option<DateTime<Utc>>,
    pub refresh_token_enc: Option<String>,
    pub unlink_ref: Option<String>,
    pub unlink_reference_no: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WalletHoldRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub order_id: Uuid,
    pub order_code: String,
    pub hold_ref: String,
    pub reference_no: Option<String>,
    pub amount_rp: i64,
    pub captured_rp: Option<i64>,
    pub status: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub op: Option<String>,
    pub op_ref: Option<String>,
    pub op_amount_rp: Option<i64>,
    pub op_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

pub struct NewWalletLink {
    pub account_id: Uuid,
    pub status: &'static str,
    pub link_ref: String,
    pub name: String,
    pub reference_no: Option<String>,
    pub doku_account_id: Option<String>,
    pub link_id: Option<String>,
}

pub struct TokenUpdate {
    pub access_token_enc: String,
    pub expires_at: DateTime<Utc>,
    pub refresh_token_enc: Option<String>,
}

pub struct NewWalletHold {
    pub account_id: Uuid,
    pub order_id: Uuid,
    pub order_code: String,
    pub hold_ref: String,
    pub amount_rp: i64,
}

pub async fn find_link(pool: &PgPool, account_id: Uuid) -> AppResult<Option<WalletLinkRow>> {
    let sql =
        format!("SELECT {LINK_COLUMNS} FROM ledger_payments.wallet_links WHERE account_id = $1");
    Ok(sqlx::query_as::<_, WalletLinkRow>(&sql)
        .bind(account_id)
        .fetch_optional(pool)
        .await?)
}

pub async fn find_link_by_ref(pool: &PgPool, link_ref: &str) -> AppResult<Option<WalletLinkRow>> {
    let sql = format!("SELECT {LINK_COLUMNS} FROM ledger_payments.wallet_links WHERE ref = $1");
    Ok(sqlx::query_as::<_, WalletLinkRow>(&sql)
        .bind(link_ref)
        .fetch_optional(pool)
        .await?)
}

/// Percobaan baru menghapus sisa percobaan lama, tetapi tidak pernah menimpa akun yang terhubung.
pub async fn save_link(pool: &PgPool, input: &NewWalletLink) -> AppResult<bool> {
    let res = sqlx::query(
        "INSERT INTO ledger_payments.wallet_links AS l
            (account_id, status, ref, name, reference_no, doku_account_id, link_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (account_id) DO UPDATE
         SET status = EXCLUDED.status, ref = EXCLUDED.ref, name = EXCLUDED.name,
             reference_no = EXCLUDED.reference_no, doku_account_id = EXCLUDED.doku_account_id,
             link_id = EXCLUDED.link_id, auth_code_enc = NULL, confirm_hash = NULL,
             access_token_enc = NULL, access_token_expires_at = NULL, refresh_token_enc = NULL,
             renewing_until = NULL, unlink_ref = NULL, unlink_reference_no = NULL,
             updated_at = NOW()
         WHERE l.status <> 'LINKED'",
    )
    .bind(input.account_id)
    .bind(input.status)
    .bind(&input.link_ref)
    .bind(&input.name)
    .bind(&input.reference_no)
    .bind(&input.doku_account_id)
    .bind(&input.link_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn mark_link_waiting_pin(pool: &PgPool, link_ref: &str) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.wallet_links SET status = 'PIN', updated_at = NOW()
         WHERE ref = $1 AND status = 'OTP'",
    )
    .bind(link_ref)
    .execute(pool)
    .await?;
    Ok(())
}

/// Hanya persetujuan pertama yang diterima.
pub async fn save_consent(
    pool: &PgPool,
    link_ref: &str,
    auth_code_enc: &str,
    confirm_hash: &str,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE ledger_payments.wallet_links
         SET auth_code_enc = $2, confirm_hash = $3, updated_at = NOW()
         WHERE ref = $1 AND status = 'BINDING' AND confirm_hash IS NULL",
    )
    .bind(link_ref)
    .bind(auth_code_enc)
    .bind(confirm_hash)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

pub async fn is_linked_elsewhere(
    pool: &PgPool,
    doku_account_id: &str,
    account_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM ledger_payments.wallet_links
         WHERE doku_account_id = $1 AND status = 'LINKED' AND account_id <> $2)",
    )
    .bind(doku_account_id)
    .bind(account_id)
    .fetch_one(pool)
    .await?)
}

/// Menyimpan token baru; pada konfirmasi pertama sekaligus menandai akun terhubung.
pub async fn save_token(
    pool: &PgPool,
    link: &WalletLinkRow,
    token: &TokenUpdate,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE ledger_payments.wallet_links
         SET status = 'LINKED', linked_at = COALESCE(linked_at, NOW()),
             access_token_enc = $3, access_token_expires_at = $4,
             refresh_token_enc = COALESCE($5, refresh_token_enc),
             auth_code_enc = NULL, confirm_hash = NULL, renewing_until = NULL, updated_at = NOW()
         WHERE account_id = $1 AND ref = $2 AND status IN ('BINDING', 'LINKED')",
    )
    .bind(link.account_id)
    .bind(&link.link_ref)
    .bind(&token.access_token_enc)
    .bind(token.expires_at)
    .bind(&token.refresh_token_enc)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// DOKU hanya mengakui token terbaru, jadi hanya satu proses yang boleh memperbaruinya.
pub async fn claim_token_renewal(pool: &PgPool, link: &WalletLinkRow) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE ledger_payments.wallet_links SET renewing_until = NOW() + INTERVAL '2 minutes'
         WHERE account_id = $1 AND ref = $2 AND status = 'LINKED'
           AND access_token_enc IS NOT DISTINCT FROM $3
           AND (renewing_until IS NULL OR renewing_until < NOW())",
    )
    .bind(link.account_id)
    .bind(&link.link_ref)
    .bind(&link.access_token_enc)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Selesai tanpa token baru; `expired` bila pelanggan harus menghubungkan ulang.
pub async fn finish_failed_renewal(
    pool: &PgPool,
    link: &WalletLinkRow,
    expired: bool,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.wallet_links
         SET renewing_until = NULL,
             status = CASE WHEN $3 THEN 'EXPIRED' ELSE status END,
             access_token_enc = CASE WHEN $3 THEN NULL ELSE access_token_enc END,
             updated_at = NOW()
         WHERE account_id = $1 AND ref = $2 AND status = 'LINKED'",
    )
    .bind(link.account_id)
    .bind(&link.link_ref)
    .bind(expired)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn save_unlink(
    pool: &PgPool,
    account_id: Uuid,
    unlink_ref: &str,
    reference_no: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.wallet_links
         SET unlink_ref = $2, unlink_reference_no = $3, updated_at = NOW()
         WHERE account_id = $1 AND status = 'LINKED'",
    )
    .bind(account_id)
    .bind(unlink_ref)
    .bind(reference_no)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_link(pool: &PgPool, account_id: Uuid, unlink_ref: &str) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM ledger_payments.wallet_links WHERE account_id = $1 AND unlink_ref = $2",
    )
    .bind(account_id)
    .bind(unlink_ref)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn has_live_hold(pool: &PgPool, account_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM ledger_payments.wallet_holds
         WHERE account_id = $1 AND status IN ('PENDING', 'HELD'))",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?)
}

pub async fn sum_held(pool: &PgPool, account_id: Uuid) -> AppResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_rp), 0)::bigint FROM ledger_payments.wallet_holds
         WHERE account_id = $1 AND status = 'HELD'",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?)
}

pub async fn list_captured(pool: &PgPool, account_id: Uuid) -> AppResult<Vec<WalletHoldRow>> {
    let sql = format!(
        "SELECT {HOLD_COLUMNS} FROM ledger_payments.wallet_holds
         WHERE account_id = $1 AND status = 'CAPTURED'
         ORDER BY created_at DESC LIMIT 50"
    );
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .bind(account_id)
        .fetch_all(pool)
        .await?)
}

pub async fn find_live_hold(pool: &PgPool, order_id: Uuid) -> AppResult<Option<WalletHoldRow>> {
    let sql = format!(
        "SELECT {HOLD_COLUMNS} FROM ledger_payments.wallet_holds
         WHERE order_id = $1 AND status IN ('PENDING', 'HELD')"
    );
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .bind(order_id)
        .fetch_optional(pool)
        .await?)
}

pub async fn find_captured_for_invoice(
    pool: &PgPool,
    invoice_id: Uuid,
) -> AppResult<Option<WalletHoldRow>> {
    let sql = format!(
        "SELECT {HOLD_COLUMNS} FROM ledger_payments.wallet_holds
         WHERE invoice_id = $1 AND status = 'CAPTURED'"
    );
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .bind(invoice_id)
        .fetch_optional(pool)
        .await?)
}

async fn get_hold(pool: &PgPool, id: Uuid) -> AppResult<WalletHoldRow> {
    let sql = format!("SELECT {HOLD_COLUMNS} FROM ledger_payments.wallet_holds WHERE id = $1");
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .bind(id)
        .fetch_one(pool)
        .await?)
}

/// Dicatat sebelum DOKU dipanggil. `None` bila order ini sudah punya tahanan hidup.
pub async fn insert_pending_hold(
    pool: &PgPool,
    input: &NewWalletHold,
) -> AppResult<Option<WalletHoldRow>> {
    let sql = format!(
        "INSERT INTO ledger_payments.wallet_holds
            (account_id, order_id, order_code, hold_ref, amount_rp, status,
             op, op_ref, op_amount_rp, op_at)
         VALUES ($1, $2, $3, $4, $5, 'PENDING', 'AUTH', $4, $5, NOW())
         ON CONFLICT (order_id) WHERE status IN ('PENDING', 'HELD') DO NOTHING
         RETURNING {HOLD_COLUMNS}"
    );
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .bind(input.account_id)
        .bind(input.order_id)
        .bind(&input.order_code)
        .bind(&input.hold_ref)
        .bind(input.amount_rp)
        .fetch_optional(pool)
        .await?)
}

/// `None` bila proses lain sedang mengirim perintah untuk tahanan yang sama.
pub async fn start_hold_op(
    pool: &PgPool,
    hold: &WalletHoldRow,
    op: &str,
    op_ref: &str,
    amount_rp: i64,
    invoice_id: Option<Uuid>,
) -> AppResult<Option<WalletHoldRow>> {
    let sql = format!(
        "UPDATE ledger_payments.wallet_holds
         SET op = $2, op_ref = $3, op_amount_rp = $4, op_at = NOW(),
             invoice_id = COALESCE($5, invoice_id), updated_at = NOW()
         WHERE id = $1 AND status = 'HELD' AND op IS NULL
         RETURNING {HOLD_COLUMNS}"
    );
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .bind(hold.id)
        .bind(op)
        .bind(op_ref)
        .bind(amount_rp)
        .bind(invoice_id)
        .fetch_optional(pool)
        .await?)
}

/// Menutup perintah yang sedang berjalan dengan hasil pastinya, tepat satu kali.
/// `keep_ref` menyimpan nomornya agar perintah yang tak pernah sampai diulang dengan nomor sama.
pub async fn close_hold_op(
    pool: &PgPool,
    hold: &WalletHoldRow,
    status: &str,
    reference_no: Option<&str>,
    keep_ref: bool,
) -> AppResult<WalletHoldRow> {
    sqlx::query(
        "UPDATE ledger_payments.wallet_holds
         SET status = $2,
             reference_no = COALESCE($3, reference_no),
             captured_rp = CASE WHEN $2 = 'CAPTURED' THEN op_amount_rp END,
             expires_at = CASE WHEN op = 'AUTH' THEN op_at + INTERVAL '24 hours' ELSE expires_at END,
             op = NULL,
             op_ref = CASE WHEN $4 THEN op_ref END,
             updated_at = NOW()
         WHERE id = $1 AND op = $5 AND op_ref = $6",
    )
    .bind(hold.id)
    .bind(status)
    .bind(reference_no)
    .bind(keep_ref)
    .bind(&hold.op)
    .bind(&hold.op_ref)
    .execute(pool)
    .await?;
    get_hold(pool, hold.id).await
}

/// DOKU melepas sendiri tahanan yang lewat 24 jam.
pub async fn mark_hold_lapsed(pool: &PgPool, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE ledger_payments.wallet_holds SET status = 'VOIDED', updated_at = NOW()
         WHERE id = $1 AND status = 'HELD' AND op IS NULL AND expires_at <= NOW()",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_open_ops(pool: &PgPool) -> AppResult<Vec<WalletHoldRow>> {
    let sql = format!(
        "SELECT {HOLD_COLUMNS} FROM ledger_payments.wallet_holds
         WHERE op IS NOT NULL AND op_at < NOW() - INTERVAL '1 minute'
         ORDER BY op_at LIMIT 100"
    );
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .fetch_all(pool)
        .await?)
}

pub async fn list_idle_holds(pool: &PgPool) -> AppResult<Vec<WalletHoldRow>> {
    let sql = format!(
        "SELECT {HOLD_COLUMNS} FROM ledger_payments.wallet_holds
         WHERE status = 'HELD' AND op IS NULL ORDER BY updated_at"
    );
    Ok(sqlx::query_as::<_, WalletHoldRow>(&sql)
        .fetch_all(pool)
        .await?)
}

/// Uang yang sudah diambil dari pelanggan tetapi belum dibukukan: `(external_ref, nominal)`.
pub async fn list_unbooked_captures(pool: &PgPool) -> AppResult<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT i.external_ref, h.captured_rp
         FROM ledger_payments.wallet_holds h
         JOIN ledger_payments.payment_invoices i ON i.id = h.invoice_id
         WHERE h.status = 'CAPTURED' AND i.status NOT IN ('PAID', 'REFUNDED')
         ORDER BY h.updated_at LIMIT 100",
    )
    .fetch_all(pool)
    .await?)
}
