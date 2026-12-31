//! Domain `ledger_payments`: Double-Entry Ledger, DOKU Checkout/Webhook, Batch Payout & Rekonsiliasi Harian.
//! Aturan DOMA: seluruh mutasi uang wajib melalui jurnal berpasangan dan `IdempotencyKey`.

pub mod account;
pub mod finance_admin;
pub mod ledger;
pub mod payouts;
pub mod repo;
pub mod routes;
pub mod service;
pub mod wallet;
mod wallet_repo;
pub mod wallet_routes;

pub use account::ensure_no_money_left;
pub use ledger::{LedgerPosting, build_order_payment_postings, post_balanced_journal_tx};
pub use routes::{LedgerApiDoc, router};
pub use service::LedgerService;
pub use wallet::WalletService;
pub use wallet_routes::{WalletApiDoc, wallet_router};

pub const DOMAIN: &str = "ledger_payments";
