//! Domain `orders_dispatch`: Order State Machine, Geo-Matching, Atomic Accept Lock & Garansi.
//! Aturan DOMA: dilarang JOIN/UPDATE langsung ke tabel ledger atau mitra.

pub mod repo;
pub mod routes;
pub mod service;
pub mod state_machine;

pub use repo::{
    expire_stale_searching_orders, find_order_by_id, mark_cancellation_fee_paid_tx,
    mark_order_completed_tx, mark_tip_paid_tx, set_order_photo_ai_verdict,
};
pub use routes::{OrdersApiDoc, router};
pub use service::OrdersService;

pub const DOMAIN: &str = "orders_dispatch";
