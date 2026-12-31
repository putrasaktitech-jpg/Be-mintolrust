//! Domain `orders_dispatch`: Order State Machine, Geo-Matching, Atomic Accept Lock & Garansi.
//! Aturan DOMA: dilarang JOIN/UPDATE langsung ke tabel ledger atau mitra.

pub mod repo;
pub mod routes;
pub mod service;
pub mod state_machine;

pub use repo::{
    SafetyCompensationRow, choose_wallet, expire_stale_searching_orders, find_order_by_id,
    has_running_order, list_customer_order_ids, list_safety_compensations, list_wallet_orders,
    lock_order_tx, mark_cancellation_fee_paid_tx, mark_order_completed_tx, mark_tip_paid_tx,
    set_order_photo_ai_verdict, set_wallet_status, transition_safety_compensation_tx,
};
pub use routes::{OrdersApiDoc, router};
pub use service::{OrdersService, dispatch_pending_orders};

pub use state_machine::{VisitSlot, visit_window_start};

pub const DOMAIN: &str = "orders_dispatch";
