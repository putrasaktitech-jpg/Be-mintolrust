//! Domain `ledger_payments`: Double-Entry Ledger, DOKU Checkout/Webhook, Batch Payout & Rekonsiliasi Harian.
//! Aturan DOMA: seluruh mutasi uang wajib melalui jurnal berpasangan dan `IdempotencyKey`.

pub const DOMAIN: &str = "ledger_payments";
