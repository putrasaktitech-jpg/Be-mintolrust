use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::{Digest, Sha256};
use shared::{AppError, AppResult};

type HmacSha256 = Hmac<Sha256>;

/// Menghasilkan kode OTP 6 digit acak secara kriptografis (`000000`..=`999999`).
#[must_use]
pub fn generate_otp_code() -> String {
    let mut rng = rand::rngs::OsRng;
    let num: u32 = rng.gen_range(0..1_000_000);
    format!("{num:06}")
}

/// Menghitung HMAC-SHA256 hex untuk OTP agar tidak pernah menyimpan OTP mentah di database.
pub fn hash_otp_code(pepper: &str, phone_e164: &str, code: &str) -> AppResult<String> {
    let mut mac = HmacSha256::new_from_slice(pepper.as_bytes())
        .map_err(|_| AppError::Internal("Konfigurasi OTP pepper tidak valid.".to_owned()))?;
    mac.update(phone_e164.as_bytes());
    mac.update(b":");
    mac.update(code.trim().as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Memverifikasi kode OTP dengan constant-time comparison lewat HMAC.
pub fn verify_otp_code(
    pepper: &str,
    phone_e164: &str,
    code: &str,
    expected_hash_hex: &str,
) -> AppResult<bool> {
    let expected_bytes = hex::decode(expected_hash_hex)
        .map_err(|_| AppError::Internal("Hash OTP di database rusak.".to_owned()))?;
    let mut mac = HmacSha256::new_from_slice(pepper.as_bytes())
        .map_err(|_| AppError::Internal("Konfigurasi OTP pepper tidak valid.".to_owned()))?;
    mac.update(phone_e164.as_bytes());
    mac.update(b":");
    mac.update(code.trim().as_bytes());
    Ok(mac.verify_slice(&expected_bytes).is_ok())
}

/// Menghasilkan opaque refresh token acak 256-bit (base64url tanpa padding).
#[must_use]
pub fn generate_refresh_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::rngs::OsRng.fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Menghitung SHA-256 hex dari opaque refresh token untuk disimpan di `identity.refresh_tokens`.
#[must_use]
pub fn hash_refresh_token(raw_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Memvalidasi format PIN 6 digit angka.
pub fn validate_pin_format(pin: &str) -> AppResult<()> {
    if pin.len() != 6 || !pin.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::Validation(
            "PIN harus terdiri dari tepat 6 digit angka.".to_owned(),
        ));
    }
    Ok(())
}

/// Aturan PIN baru; sama dengan `weakPinReason` di aplikasi.
pub fn validate_new_pin(pin: &str) -> AppResult<()> {
    validate_pin_format(pin)?;
    let digits = pin.as_bytes();
    let all_steps = |step: i16| {
        digits
            .windows(2)
            .all(|w| i16::from(w[1]) - i16::from(w[0]) == step)
    };
    if all_steps(0) {
        return Err(AppError::Validation(
            "PIN tidak boleh angka yang sama semua.".to_owned(),
        ));
    }
    if all_steps(1) || all_steps(-1) {
        return Err(AppError::Validation(
            "PIN tidak boleh angka berurutan.".to_owned(),
        ));
    }
    Ok(())
}

/// Menghasilkan hash Argon2id untuk PIN 6 digit.
pub fn hash_pin_argon2id(pin: &str) -> AppResult<String> {
    validate_pin_format(pin)?;
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    argon2
        .hash_password(pin.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|err| AppError::Internal(format!("Gagal memproses hash PIN: {err}")))
}

/// Memverifikasi PIN 6 digit terhadap hash Argon2id tersimpan.
pub fn verify_pin_argon2id(pin: &str, stored_hash: &str) -> AppResult<bool> {
    if pin.len() != 6 || !pin.chars().all(|c| c.is_ascii_digit()) {
        return Ok(false);
    }
    let parsed = PasswordHash::new(stored_hash)
        .map_err(|err| AppError::Internal(format!("Format hash PIN tidak valid: {err}")))?;
    Ok(Argon2::default()
        .verify_password(pin.as_bytes(), &parsed)
        .is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otp_hmac_roundtrip_and_mismatch() {
        let code = generate_otp_code();
        assert_eq!(code.len(), 6);
        let hashed = hash_otp_code("pepper", "+6281234567890", &code).unwrap();
        assert!(verify_otp_code("pepper", "+6281234567890", &code, &hashed).unwrap());
        assert!(!verify_otp_code("pepper", "+6281234567890", "000001", &hashed).unwrap());
    }

    #[test]
    fn pin_argon2id_roundtrip() {
        let hash = hash_pin_argon2id("192837").unwrap();
        assert!(verify_pin_argon2id("192837", &hash).unwrap());
        assert!(!verify_pin_argon2id("654321", &hash).unwrap());
        assert!(validate_pin_format("12ab56").is_err());
    }

    #[test]
    fn new_pin_rejects_guessable_digits() {
        for weak in ["111111", "123456", "987654", "12345", "12a456"] {
            assert!(validate_new_pin(weak).is_err(), "{weak}");
        }
        assert!(validate_new_pin("294817").is_ok());
    }

    #[test]
    fn refresh_token_hash_is_deterministic_256_bit() {
        let tok = generate_refresh_token();
        assert!(tok.len() >= 43);
        let h1 = hash_refresh_token(&tok);
        let h2 = hash_refresh_token(&tok);
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
    }
}
