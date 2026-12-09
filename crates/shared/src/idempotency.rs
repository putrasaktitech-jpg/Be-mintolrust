use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// Kunci idempotensi tervalidasi untuk mencegah eksekusi ganda (webhook, payout, ledger).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    pub fn parse(raw: impl Into<String>) -> Result<Self, AppError> {
        let trimmed = raw.into().trim().to_owned();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err(AppError::Validation(
                "Idempotency key harus berisi 1 sampai 128 karakter.".to_owned(),
            ));
        }
        Ok(Self(trimmed))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idempotency_key_rejects_empty_and_oversized() {
        assert!(IdempotencyKey::parse("   ").is_err());
        assert!(IdempotencyKey::parse("a".repeat(129)).is_err());
        assert_eq!(
            IdempotencyKey::parse(" doku-inv-123 ").unwrap().as_str(),
            "doku-inv-123"
        );
    }
}
