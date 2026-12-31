use sha2::{Digest, Sha256};
use shared::{AppError, AppResult, decrypt_secret, encrypt_secret};

/// Memvalidasi format NIK 16 digit (pre-check lokal gratis sebelum memanggil API berbayar `api.co.id`).
pub fn validate_nik_format(raw: &str) -> AppResult<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.len() != 16 || !cleaned.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::Validation(
            "NIK harus terdiri dari tepat 16 digit angka.".to_owned(),
        ));
    }

    let prov: u32 = cleaned[0..2]
        .parse()
        .map_err(|_| AppError::Validation("Kode provinsi NIK tidak valid.".to_owned()))?;
    let day: u32 = cleaned[6..8]
        .parse()
        .map_err(|_| AppError::Validation("Tanggal lahir pada NIK tidak valid.".to_owned()))?;
    let month: u32 = cleaned[8..10]
        .parse()
        .map_err(|_| AppError::Validation("Bulan lahir pada NIK tidak valid.".to_owned()))?;

    let day_ok = (1..=31).contains(&day) || (41..=71).contains(&day);
    if prov < 11 || !day_ok || !(1..=12).contains(&month) {
        return Err(AppError::Validation(
            "Format NIK tidak sesuai struktur KTP Indonesia.".to_owned(),
        ));
    }

    Ok(cleaned)
}

/// Menghitung hash SHA-256 deterministik untuk deduplikasi & cek blacklist NIK tanpa membuka NIK mentah.
#[must_use]
pub fn hash_nik(secret: &str, nik: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hasher.update(b":");
    hasher.update(nik.as_bytes());
    hex::encode(hasher.finalize())
}

/// Mengenkripsi NIK memakai AES-256-GCM (kepatuhan UU PDP).
pub fn encrypt_nik_aes256_gcm(secret: &str, nik: &str) -> AppResult<String> {
    encrypt_secret(secret, nik)
}

/// Mendekripsi NIK AES-256-GCM (untuk kebutuhan audit/verifikasi internal).
pub fn decrypt_nik_aes256_gcm(secret: &str, encoded: &str) -> AppResult<String> {
    decrypt_secret(secret, encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nik_validation_accepts_valid_and_rejects_bad() {
        assert_eq!(
            validate_nik_format("3171 0105 0895 0001").unwrap(),
            "3171010508950001"
        );
        // Female day +40 = 45 -> valid
        assert!(validate_nik_format("3171014508950001").is_ok());
        // Too short
        assert!(validate_nik_format("317101050895").is_err());
        // Invalid month 19
        assert!(validate_nik_format("3171010519950001").is_err());
        // Invalid province 05
        assert!(validate_nik_format("0571010508950001").is_err());
    }

    #[test]
    fn nik_aes256_gcm_roundtrip_works() {
        let encrypted = encrypt_nik_aes256_gcm("secret-kunci", "3171010508950001").unwrap();
        assert_ne!(encrypted, "3171010508950001");
        let decrypted = decrypt_nik_aes256_gcm("secret-kunci", &encrypted).unwrap();
        assert_eq!(decrypted, "3171010508950001");
    }
}
