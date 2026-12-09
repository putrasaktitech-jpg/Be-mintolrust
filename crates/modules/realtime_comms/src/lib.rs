//! Domain `realtime_comms`: WebSocket hub (GPS tracking & filter chat), Redis Pub/Sub & Push FCM/APNs.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `realtime_comms`.

pub const DOMAIN: &str = "realtime_comms";
