//! Domain `partner`: Impor 535 teknisi basis Krayo, onboarding, e-KYC, SKCK, jadwal & skor mutu.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `partner`.

pub mod kyc_crypto;
pub mod repo;
pub mod routes;
pub mod service;

pub use routes::{PartnerApiDoc, router};
pub use service::{PartnerService, can_receive_payout};

pub const DOMAIN: &str = "partner";
