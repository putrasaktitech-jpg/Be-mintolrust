use base64::{Engine as _, engine::general_purpose::STANDARD};
use rand::RngCore;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use sha2::{Digest, Sha256};

use crate::{AppError, AppResult};

fn aes_key(secret: &str) -> AppResult<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, &Sha256::digest(secret.as_bytes()))
        .map(LessSafeKey::new)
        .map_err(|_| AppError::Internal("Gagal menyiapkan kunci AES-256-GCM.".to_owned()))
}

/// Mengenkripsi data sensitif memakai AES-256-GCM; hasilnya base64 dari `nonce + isi + tag`.
pub fn encrypt_secret(secret: &str, plain: &str) -> AppResult<String> {
    let mut nonce = [0_u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let mut buf = plain.as_bytes().to_vec();
    aes_key(secret)?
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| AppError::Internal("Gagal mengenkripsi data.".to_owned()))?;
    let mut combined = nonce.to_vec();
    combined.extend_from_slice(&buf);
    Ok(STANDARD.encode(combined))
}

/// Kebalikan `encrypt_secret`.
pub fn decrypt_secret(secret: &str, encoded: &str) -> AppResult<String> {
    let damaged = || AppError::Internal("Data terenkripsi tidak bisa dibuka.".to_owned());
    let combined = STANDARD.decode(encoded.trim()).map_err(|_| damaged())?;
    let (nonce, sealed) = combined
        .split_first_chunk::<NONCE_LEN>()
        .ok_or_else(damaged)?;
    let mut buf = sealed.to_vec();
    let plain = aes_key(secret)?
        .open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::empty(), &mut buf)
        .map_err(|_| damaged())?;
    String::from_utf8(plain.to_vec()).map_err(|_| damaged())
}
