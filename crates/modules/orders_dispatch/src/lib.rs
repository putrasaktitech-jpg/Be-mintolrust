//! Domain `orders_dispatch`: Order State Machine, Geo-Matching, Atomic Accept Lock & Garansi.
//! Aturan DOMA: dilarang JOIN/UPDATE langsung ke tabel ledger atau mitra.

pub const DOMAIN: &str = "orders_dispatch";
