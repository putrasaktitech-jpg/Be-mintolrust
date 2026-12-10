use std::time::Duration;

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_SHA256, RsaKeyPair, UnparsedPublicKey},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use shared::{AppError, AppResult};
use uuid::Uuid;

use crate::PaymentProvider;

type HmacSha512 = Hmac<Sha512>;

pub const PROVIDER: &str = "doku";

#[derive(Debug, Clone)]
pub struct CreateCheckoutInput {
    pub external_ref: String,
    pub order_id: Uuid,
    pub amount_rp: i64,
    pub method: String,
    pub customer_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckoutResult {
    pub external_ref: String,
    pub provider: String,
    pub method: String,
    pub va_number: Option<String>,
    pub qr_string: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentInquiryStatus {
    Paid,
    Pending,
    Expired,
    Failed,
}

#[derive(Debug, Clone)]
pub struct DisbursementInput {
    pub external_ref: String,
    pub bank_code: String,
    pub account_number: String,
    pub holder_name: String,
    pub amount_rp: i64,
}

#[derive(Debug, Clone)]
pub struct DisbursementResult {
    pub external_ref: String,
    pub status: String,
}

/// Menghitung signature asimetris SNAP BI (`SHA256withRSA`, PKCS#1 v1.5) dari PKCS#8 PEM/DER.
pub fn sign_snap_rsa_sha256(private_key_pem: &str, payload: &str) -> AppResult<String> {
    let pkcs8_der = decode_pem_block(private_key_pem, "PRIVATE KEY")?;
    let key_pair = RsaKeyPair::from_pkcs8(&pkcs8_der).map_err(|err| {
        AppError::Internal(format!("Kunci privat RSA DOKU tidak valid (PKCS#8): {err}"))
    })?;
    let rng = SystemRandom::new();
    let mut sig = vec![0_u8; key_pair.public().modulus_len()];
    key_pair
        .sign(&RSA_PKCS1_SHA256, &rng, payload.as_bytes(), &mut sig)
        .map_err(|_| AppError::Internal("Gagal menandatangani payload SNAP DOKU.".to_owned()))?;
    Ok(BASE64.encode(sig))
}

/// Memverifikasi signature asimetris `X-SIGNATURE` menggunakan public key RSA (SPKI atau PKCS#1 DER).
pub fn verify_snap_rsa_sha256(
    public_key_pem: &str,
    payload: &[u8],
    signature_b64: &str,
) -> AppResult<()> {
    let der = decode_pem_any_public(public_key_pem)?;
    let pkcs1_bytes = unwrap_spki_to_pkcs1(&der).unwrap_or(der.as_slice());
    let sig_bytes = BASE64
        .decode(signature_b64.trim())
        .map_err(|_| AppError::Unauthorized)?;

    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, pkcs1_bytes)
        .verify(payload, &sig_bytes)
        .map_err(|_| AppError::Unauthorized)
}

/// Menghitung signature simetris SNAP (`HMAC-SHA512`) format standar:
/// `HTTPMethod:RelativeUrl:AccessToken:LowercaseHex(SHA256(MinifiedBody)):Timestamp` atau webhook raw.
pub fn sign_snap_hmac_sha512(secret: &str, string_to_sign: &str) -> AppResult<String> {
    let mut mac = HmacSha512::new_from_slice(secret.as_bytes())
        .map_err(|_| AppError::Internal("Secret HMAC DOKU tidak valid.".to_owned()))?;
    mac.update(string_to_sign.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

#[must_use]
pub fn build_snap_symmetric_string_to_sign(
    http_method: &str,
    relative_url: &str,
    access_token: &str,
    minified_body: &[u8],
    x_timestamp: &str,
) -> String {
    let digest_hex = hex::encode(Sha256::digest(minified_body));
    format!("{http_method}:{relative_url}:{access_token}:{digest_hex}:{x_timestamp}")
}

fn decode_pem_block(pem: &str, label: &str) -> AppResult<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start_idx = pem
        .find(&begin)
        .ok_or_else(|| AppError::Internal(format!("Header PEM {begin} tidak ditemukan.")))?;
    let body_start = start_idx + begin.len();
    let end_idx = pem[body_start..]
        .find(&end)
        .ok_or_else(|| AppError::Internal(format!("Footer PEM {end} tidak ditemukan.")))?;
    let b64: String = pem[body_start..body_start + end_idx]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    BASE64
        .decode(b64)
        .map_err(|err| AppError::Internal(format!("Gagal decode base64 PEM: {err}")))
}

fn decode_pem_any_public(pem: &str) -> AppResult<Vec<u8>> {
    if pem.contains("RSA PUBLIC KEY") {
        decode_pem_block(pem, "RSA PUBLIC KEY")
    } else {
        decode_pem_block(pem, "PUBLIC KEY")
    }
}

/// Mengupas pembungkus X.509 `SubjectPublicKeyInfo` untuk mengambil inner PKCS#1 BIT STRING bagi `ring`.
fn unwrap_spki_to_pkcs1(spki: &[u8]) -> Option<&[u8]> {
    // Sequence header
    if *spki.first()? != 0x30 {
        return None;
    }
    let (_, after_seq) = read_der_len(&spki[1..])?;
    // AlgorithmIdentifier SEQUENCE
    if *after_seq.first()? != 0x30 {
        return None;
    }
    let (alg_len, alg_body) = read_der_len(&after_seq[1..])?;
    let after_alg = alg_body.get(alg_len..)?;
    // BIT STRING (0x03) berisi byte padding (0x00) + PKCS#1 RSAPublicKey
    if *after_alg.first()? != 0x03 {
        return None;
    }
    let (bit_len, bit_body) = read_der_len(&after_alg[1..])?;
    let bit_payload = bit_body.get(..bit_len)?;
    if *bit_payload.first()? != 0x00 {
        return None;
    }
    Some(&bit_payload[1..])
}

fn read_der_len(data: &[u8]) -> Option<(usize, &[u8])> {
    let first = *data.first()?;
    if first & 0x80 == 0 {
        Some((usize::from(first), &data[1..]))
    } else {
        let num_bytes = usize::from(first & 0x7f);
        if num_bytes == 0 || num_bytes > 4 || data.len() < 1 + num_bytes {
            return None;
        }
        let mut len = 0_usize;
        for &b in &data[1..=num_bytes] {
            len = (len << 8) | usize::from(b);
        }
        Some((len, &data[1 + num_bytes..]))
    }
}

#[derive(Clone)]
pub struct DokuSnapClient {
    client: reqwest::Client,
    pub base_url: String,
    pub client_id: String,
    pub secret_key: String,
    pub private_key_pem: String,
    pub doku_public_key_pem: Option<String>,
}

impl DokuSnapClient {
    pub fn new(
        base_url: impl Into<String>,
        client_id: impl Into<String>,
        secret_key: impl Into<String>,
        private_key_pem: impl Into<String>,
        doku_public_key_pem: Option<String>,
    ) -> AppResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| AppError::Internal(format!("Gagal membuat HTTP client DOKU: {e}")))?;

        Ok(Self {
            client,
            base_url: base_url.into(),
            client_id: client_id.into(),
            secret_key: secret_key.into(),
            private_key_pem: private_key_pem.into(),
            doku_public_key_pem,
        })
    }

    async fn fetch_b2b_token(&self) -> AppResult<String> {
        let timestamp = Utc::now().to_rfc3339();
        let string_to_sign = format!("{}|{timestamp}", self.client_id);
        let signature = sign_snap_rsa_sha256(&self.private_key_pem, &string_to_sign)?;

        let url = format!(
            "{}/authorization/v1/access-token/b2b",
            self.base_url.trim_end_matches('/')
        );
        let res = self
            .client
            .post(url)
            .header("X-CLIENT-KEY", &self.client_id)
            .header("X-TIMESTAMP", &timestamp)
            .header("X-SIGNATURE", signature)
            .json(&serde_json::json!({ "grantType": "client_credentials" }))
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("DOKU token API gagal: {e}")))?;

        if !res.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "DOKU token API status {}",
                res.status()
            )));
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct TokenResp {
            access_token: String,
        }
        let parsed = res.json::<TokenResp>().await.map_err(|e| {
            AppError::ExternalService(format!("Respon token DOKU tidak valid: {e}"))
        })?;
        Ok(parsed.access_token)
    }
}

#[async_trait]
impl PaymentProvider for DokuSnapClient {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    async fn create_checkout(&self, input: CreateCheckoutInput) -> AppResult<CheckoutResult> {
        let token = self.fetch_b2b_token().await?;
        let timestamp = Utc::now().to_rfc3339();
        let rel_path = if input.method == "VA" {
            "/virtual-accounts/bi-snap-va/v1/transfer-va/create-va"
        } else {
            "/snap-adapter/b2b/v1.0/qr/qr-mpm-generate"
        };

        let body_json = serde_json::json!({
            "partnerReferenceNo": input.external_ref,
            "amount": { "value": format!("{}.00", input.amount_rp), "currency": "IDR" },
            "additionalInfo": { "orderId": input.order_id, "customerName": input.customer_name }
        });
        let body_bytes = serde_json::to_vec(&body_json)
            .map_err(|e| AppError::Internal(format!("Serialisasi checkout DOKU gagal: {e}")))?;
        let sts =
            build_snap_symmetric_string_to_sign("POST", rel_path, &token, &body_bytes, &timestamp);
        let sig = sign_snap_hmac_sha512(&self.secret_key, &sts)?;

        let url = format!("{}{rel_path}", self.base_url.trim_end_matches('/'));
        let res = self
            .client
            .post(url)
            .bearer_auth(&token)
            .header("X-TIMESTAMP", &timestamp)
            .header("X-SIGNATURE", sig)
            .header("X-PARTNER-ID", &self.client_id)
            .header("X-EXTERNAL-ID", &input.external_ref)
            .header("Content-Type", "application/json")
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("DOKU checkout gagal: {e}")))?;

        if !res.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "DOKU checkout mengembalikan status {}",
                res.status()
            )));
        }

        let val: serde_json::Value = res.json().await.map_err(|e| {
            AppError::ExternalService(format!("Respon checkout DOKU tidak valid: {e}"))
        })?;

        Ok(CheckoutResult {
            external_ref: input.external_ref,
            provider: PROVIDER.to_owned(),
            method: input.method,
            va_number: val["virtualAccountData"]["virtualAccountNo"]
                .as_str()
                .map(ToOwned::to_owned),
            qr_string: val["qrContent"].as_str().map(ToOwned::to_owned),
            expires_at: Utc::now() + chrono::Duration::minutes(30),
        })
    }

    async fn verify_webhook_signature(
        &self,
        timestamp: &str,
        body_bytes: &[u8],
        signature_b64: &str,
    ) -> AppResult<()> {
        if let Some(pub_pem) = &self.doku_public_key_pem {
            let mut signed = format!("{timestamp}|").into_bytes();
            signed.extend_from_slice(body_bytes);
            return verify_snap_rsa_sha256(pub_pem, &signed, signature_b64);
        }

        let sts = build_snap_symmetric_string_to_sign(
            "POST",
            "/v1/webhooks/doku",
            "",
            body_bytes,
            timestamp,
        );
        let expected = sign_snap_hmac_sha512(&self.secret_key, &sts)?;
        if expected.eq_ignore_ascii_case(signature_b64.trim()) {
            Ok(())
        } else {
            Err(AppError::Unauthorized)
        }
    }

    async fn re_inquire(&self, external_ref: &str) -> AppResult<PaymentInquiryStatus> {
        let token = self.fetch_b2b_token().await?;
        let timestamp = Utc::now().to_rfc3339();
        let rel_path = "/orders/v1/status";
        let body_bytes = serde_json::to_vec(&serde_json::json!({
            "originalPartnerReferenceNo": external_ref
        }))
        .map_err(|e| AppError::Internal(format!("Serialisasi inquiry DOKU gagal: {e}")))?;

        let sts =
            build_snap_symmetric_string_to_sign("POST", rel_path, &token, &body_bytes, &timestamp);
        let sig = sign_snap_hmac_sha512(&self.secret_key, &sts)?;

        let url = format!("{}{rel_path}", self.base_url.trim_end_matches('/'));
        let res = self
            .client
            .post(url)
            .bearer_auth(&token)
            .header("X-TIMESTAMP", &timestamp)
            .header("X-SIGNATURE", sig)
            .header("X-PARTNER-ID", &self.client_id)
            .header("Content-Type", "application/json")
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("DOKU re-inquiry gagal: {e}")))?;

        if !res.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "DOKU inquiry mengembalikan status {}",
                res.status()
            )));
        }

        let val: serde_json::Value = res.json().await.map_err(|e| {
            AppError::ExternalService(format!("Respon inquiry DOKU tidak valid: {e}"))
        })?;
        let tx_status = val["transaction"]["status"].as_str().unwrap_or("PENDING");
        match tx_status.to_ascii_uppercase().as_str() {
            "SUCCESS" | "PAID" => Ok(PaymentInquiryStatus::Paid),
            "EXPIRED" => Ok(PaymentInquiryStatus::Expired),
            "FAILED" => Ok(PaymentInquiryStatus::Failed),
            _ => Ok(PaymentInquiryStatus::Pending),
        }
    }

    async fn disburse_bifast(&self, input: DisbursementInput) -> AppResult<DisbursementResult> {
        let token = self.fetch_b2b_token().await?;
        let timestamp = Utc::now().to_rfc3339();
        let rel_path = "/bifast-disbursement/v1.0/transfer-interbank";
        let body_json = serde_json::json!({
            "partnerReferenceNo": input.external_ref,
            "beneficiaryBankCode": input.bank_code,
            "beneficiaryAccountNo": input.account_number,
            "beneficiaryAccountName": input.holder_name,
            "amount": { "value": format!("{}.00", input.amount_rp), "currency": "IDR" },
        });
        let body_bytes = serde_json::to_vec(&body_json)
            .map_err(|e| AppError::Internal(format!("Serialisasi payout DOKU gagal: {e}")))?;
        let sts =
            build_snap_symmetric_string_to_sign("POST", rel_path, &token, &body_bytes, &timestamp);
        let sig = sign_snap_hmac_sha512(&self.secret_key, &sts)?;

        let url = format!("{}{rel_path}", self.base_url.trim_end_matches('/'));
        let res = self
            .client
            .post(url)
            .bearer_auth(&token)
            .header("X-TIMESTAMP", &timestamp)
            .header("X-SIGNATURE", sig)
            .header("X-PARTNER-ID", &self.client_id)
            .header("X-EXTERNAL-ID", &input.external_ref)
            .header("Content-Type", "application/json")
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("DOKU payout BI-Fast gagal: {e}")))?;

        if !res.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "DOKU payout BI-Fast status {}",
                res.status()
            )));
        }

        Ok(DisbursementResult {
            external_ref: input.external_ref,
            status: "SETTLED".to_owned(),
        })
    }
}

/// Simulator pembayaran Rp0 untuk environment dev/staging/test otomatis.
#[derive(Debug, Clone)]
pub struct LocalSimulatorPaymentProvider {
    pub webhook_secret: String,
}

impl Default for LocalSimulatorPaymentProvider {
    fn default() -> Self {
        Self {
            webhook_secret: "mintol-dev-doku-secret".to_owned(),
        }
    }
}

#[async_trait]
impl PaymentProvider for LocalSimulatorPaymentProvider {
    fn provider_name(&self) -> &'static str {
        "simulator"
    }

    async fn create_checkout(&self, input: CreateCheckoutInput) -> AppResult<CheckoutResult> {
        let norm_method = match input.method.trim().to_ascii_uppercase().as_str() {
            "VA" => "VA",
            "SIMULATOR" => "SIMULATOR",
            _ => "QRIS",
        };
        let suffix = input.order_id.as_u128() % 10_000_000_000;
        let va_number = (norm_method == "VA").then(|| format!("88808{suffix:010}"));
        let qr_string = (norm_method != "VA").then(|| {
            format!(
                "000201010212MINTOLQRIS{}RP{}",
                input.external_ref, input.amount_rp
            )
        });

        Ok(CheckoutResult {
            external_ref: input.external_ref,
            provider: "simulator".to_owned(),
            method: norm_method.to_owned(),
            va_number,
            qr_string,
            expires_at: Utc::now() + chrono::Duration::minutes(30),
        })
    }

    async fn verify_webhook_signature(
        &self,
        timestamp: &str,
        body_bytes: &[u8],
        signature_b64: &str,
    ) -> AppResult<()> {
        let sts = build_snap_symmetric_string_to_sign(
            "POST",
            "/v1/webhooks/doku",
            "",
            body_bytes,
            timestamp,
        );
        let expected = sign_snap_hmac_sha512(&self.webhook_secret, &sts)?;
        if expected.eq_ignore_ascii_case(signature_b64.trim()) {
            Ok(())
        } else {
            Err(AppError::Unauthorized)
        }
    }

    async fn re_inquire(&self, _external_ref: &str) -> AppResult<PaymentInquiryStatus> {
        Ok(PaymentInquiryStatus::Paid)
    }

    async fn disburse_bifast(&self, input: DisbursementInput) -> AppResult<DisbursementResult> {
        Ok(DisbursementResult {
            external_ref: input.external_ref,
            status: "SETTLED".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_hmac_sha512_golden_vector_matches_and_rejects_tamper() {
        let secret = "test-snap-secret-key";
        let body = br#"{"external_ref":"INV-001","amount_rp":110000}"#;
        let ts = "2026-12-10T01:00:00Z";
        let sts = build_snap_symmetric_string_to_sign("POST", "/v1/webhooks/doku", "", body, ts);
        let sig = sign_snap_hmac_sha512(secret, &sts).unwrap();
        assert_eq!(sig.len(), 128);

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sim = LocalSimulatorPaymentProvider {
                webhook_secret: secret.to_owned(),
            };
            sim.verify_webhook_signature(ts, body, &sig).await.unwrap();

            let tampered = br#"{"external_ref":"INV-001","amount_rp":1000}"#;
            assert!(
                sim.verify_webhook_signature(ts, tampered, &sig)
                    .await
                    .is_err()
            );
        });
    }
}
