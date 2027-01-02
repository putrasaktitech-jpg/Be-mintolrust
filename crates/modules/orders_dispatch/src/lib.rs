//! Domain `orders_dispatch`: Order State Machine, Geo-Matching, Atomic Accept Lock & Garansi.
//! Aturan DOMA: dilarang JOIN/UPDATE langsung ke tabel ledger atau mitra.

mod aftercare_routes;
pub mod customer;
pub mod damage;
pub mod details;
pub mod discounts;
pub mod dispatch;
pub mod groups;
pub mod impostor;
pub mod intake;
mod notices;
pub mod partner_jobs;
pub mod partner_quality;
pub mod partner_reviews;
pub mod partner_stats;
pub mod placement;
pub mod plans;
pub mod pool;
pub mod reminders;
pub mod repo;
pub mod retention;
pub mod routes;
pub mod schedule;
pub mod service;
pub mod state_machine;
pub mod warranty;
pub mod watch;

pub use aftercare_routes::AftercareApiDoc;
pub use dispatch::{SweepReport, sweep_searching_orders};
pub use repo::{
    SafetyCompensationRow, choose_wallet, find_order_by_id, has_running_order,
    list_customer_order_ids, list_safety_compensations, list_wallet_orders, lock_order_tx,
    mark_cancellation_fee_paid_tx, mark_order_completed_tx, mark_tip_paid_tx,
    set_order_photo_ai_verdict, set_wallet_status, transition_safety_compensation_tx,
};
pub use routes::{OrdersApiDoc, router};
pub use service::OrdersService;

pub use schedule::visit_window_start;
pub use state_machine::VisitSlot;

pub const DOMAIN: &str = "orders_dispatch";
