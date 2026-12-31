//! Domain `identity`: OTP, JWT EdDSA, Refresh Token Rotation, PIN Argon2id, Device & UU PDP Consent.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `identity`.

pub mod crypto;
pub mod jwt;
pub mod phone;
pub mod rate_limit;
pub mod repo;
pub mod routes;
pub mod service;

pub use jwt::{AuthUser, JwtKeys};
pub use rate_limit::OtpRateLimitConfig;
pub use repo::{
    ensure_superadmin, find_account_by_id, get_account_phone_hash, list_push_tokens_for_account,
    purge_expired_otps_and_sessions,
};
pub use routes::{IdentityApiDoc, router};
pub use service::{IdentityConfig, IdentityService, verify_account_pin};

pub const DOMAIN: &str = "identity";
