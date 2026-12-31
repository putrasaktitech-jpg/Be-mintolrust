//! Domain `partner`: Impor 535 teknisi basis Krayo, onboarding, e-KYC, SKCK, jadwal & skor mutu.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `partner`.

pub mod kyc_crypto;
pub mod repo;
pub mod routes;
pub mod service;

pub use repo::{
    MatchedCandidateRow, MitraRow, find_mitra_by_account_id, find_mitra_by_phone,
    list_active_categories,
};
pub use routes::{PartnerApiDoc, router};
pub use service::{
    PartnerService, VerifiedPayoutBankDto, can_receive_payout, get_mitra_id_for_account,
    get_verified_payout_bank, match_candidates_for_order, penalize_mitra_quality,
    record_payout_bank_verdict,
};

pub const DOMAIN: &str = "partner";
