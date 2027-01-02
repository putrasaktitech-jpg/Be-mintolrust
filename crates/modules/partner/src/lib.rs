//! Domain `partner`: Impor 535 teknisi basis Krayo, onboarding, e-KYC, SKCK, jadwal & skor mutu.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `partner`.

pub mod favorites;
pub mod kyc_crypto;
pub mod onboarding;
pub mod pool;
pub mod posts;
pub mod repo;
pub mod routes;
pub mod service;
pub mod shift;
pub mod work;

pub use pool::{
    PartnerCard, PartnerNeed, PoolPartner, count_district_partners, is_category_served,
    list_capable_partners, list_partner_cards, regency_of,
};
pub use repo::{MitraRow, find_mitra_by_account_id, find_mitra_by_phone, list_active_categories};
pub use routes::{PartnerApiDoc, router};
pub use service::{
    PartnerService, VerifiedPayoutBankDto, can_receive_payout, get_mitra_id_for_account,
    get_verified_payout_bank, penalize_mitra_quality, record_payout_bank_verdict,
};

pub const DOMAIN: &str = "partner";
