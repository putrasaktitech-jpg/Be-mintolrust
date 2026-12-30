use axum::{
    extract::{FromRef, FromRequestParts},
    http::{header::AUTHORIZATION, request::Parts},
};
use chrono::{Duration, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

pub const ACCESS_TOKEN_TTL_SECS: i64 = 15 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessClaims {
    pub sub: String,
    pub role: String,
    pub audience: String,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Clone)]
pub struct JwtKeys {
    encoding: EncodingKey,
    decoding: DecodingKey,
}

impl JwtKeys {
    /// Memuat kunci Ed25519 (EdDSA) dari pasangan PEM PKCS#8.
    pub fn from_pem(private_pem: &str, public_pem: &str) -> AppResult<Self> {
        let encoding = EncodingKey::from_ed_pem(private_pem.as_bytes()).map_err(|err| {
            AppError::Internal(format!("JWT_PRIVATE_KEY_PEM EdDSA tidak valid: {err}"))
        })?;
        let decoding = DecodingKey::from_ed_pem(public_pem.as_bytes()).map_err(|err| {
            AppError::Internal(format!("JWT_PUBLIC_KEY_PEM EdDSA tidak valid: {err}"))
        })?;
        Ok(Self { encoding, decoding })
    }

    /// Menghasilkan pasangan kunci Ed25519 sementara di memori untuk development / testing.
    pub fn generate_ephemeral() -> AppResult<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| {
            AppError::Internal("Gagal membuat pasangan kunci EdDSA sementara.".to_owned())
        })?;
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| {
            AppError::Internal("Gagal membaca pasangan kunci EdDSA sementara.".to_owned())
        })?;

        let encoding = EncodingKey::from_ed_der(pkcs8.as_ref());
        let decoding = DecodingKey::from_ed_der(pair.public_key().as_ref());
        Ok(Self { encoding, decoding })
    }

    /// Menerbitkan Access Token JWT `EdDSA` berumur 15 menit.
    pub fn sign_access_token(
        &self,
        account_id: Uuid,
        role: &str,
        audience: &str,
    ) -> AppResult<String> {
        let now = Utc::now();
        let exp = now + Duration::seconds(ACCESS_TOKEN_TTL_SECS);
        let claims = AccessClaims {
            sub: account_id.to_string(),
            role: role.to_owned(),
            audience: audience.to_owned(),
            iat: now.timestamp(),
            exp: exp.timestamp(),
        };

        encode(&Header::new(Algorithm::EdDSA), &claims, &self.encoding)
            .map_err(|err| AppError::Internal(format!("Gagal menandatangani JWT: {err}")))
    }

    /// Memverifikasi Access Token JWT `EdDSA`.
    pub fn verify_access_token(&self, token: &str) -> AppResult<AuthUser> {
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.validate_exp = true;

        let data = decode::<AccessClaims>(token, &self.decoding, &validation)
            .map_err(|_| AppError::Unauthorized)?;

        let account_id = Uuid::parse_str(&data.claims.sub).map_err(|_| AppError::Unauthorized)?;

        Ok(AuthUser {
            account_id,
            role: data.claims.role,
            audience: data.claims.audience,
        })
    }
}

/// Extractor Axum untuk endpoint terautentikasi.
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub account_id: Uuid,
    pub role: String,
    pub audience: String,
}

impl AuthUser {
    /// Mengizinkan hanya sesi admin (`audience = admin`) dengan salah satu role yang disebut.
    pub fn require_admin_role(&self, allowed: &[&str]) -> AppResult<()> {
        if self.audience == "admin" && allowed.contains(&self.role.as_str()) {
            Ok(())
        } else {
            Err(AppError::Forbidden)
        }
    }
}

impl<S> FromRequestParts<S> for AuthUser
where
    JwtKeys: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let header_value = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(AppError::Unauthorized)?;

        let token = header_value
            .strip_prefix("Bearer ")
            .or_else(|| header_value.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or(AppError::Unauthorized)?;

        let keys = JwtKeys::from_ref(state);
        keys.verify_access_token(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eddsa_jwt_sign_and_verify_roundtrip() {
        let keys = JwtKeys::generate_ephemeral().unwrap();
        let account_id = Uuid::new_v4();
        let token = keys
            .sign_access_token(account_id, "CUSTOMER", "customer")
            .unwrap();

        let user = keys.verify_access_token(&token).unwrap();
        assert_eq!(user.account_id, account_id);
        assert_eq!(user.role, "CUSTOMER");
        assert_eq!(user.audience, "customer");
    }

    #[test]
    fn token_from_different_keypair_is_rejected() {
        let keys_a = JwtKeys::generate_ephemeral().unwrap();
        let keys_b = JwtKeys::generate_ephemeral().unwrap();
        let token = keys_a
            .sign_access_token(Uuid::new_v4(), "CUSTOMER", "customer")
            .unwrap();

        assert!(matches!(
            keys_b.verify_access_token(&token),
            Err(AppError::Unauthorized)
        ));
    }
}
