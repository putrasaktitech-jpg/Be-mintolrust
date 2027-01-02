//! Domain `realtime_comms`: WebSocket hub (GPS tracking & filter chat), Redis Pub/Sub & Push FCM/APNs.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `realtime_comms`.

pub mod filter;
pub mod hub;
pub mod inbox;
pub mod order_events;
pub mod repo;
pub mod retention;
pub mod routes;
pub mod service;

pub use hub::{OrderMessageDto, RealtimeHub, WsServerEvent};
pub use routes::{RealtimeApiDoc, router};
pub use service::RealtimeService;

pub const DOMAIN: &str = "realtime_comms";
