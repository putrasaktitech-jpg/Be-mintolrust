//! Embedded Wallet DOKU: menghubungkan, menahan, dan mengambil uang dari DOKU Wallet pelanggan.
//! Rujukan: <https://developers.doku.com/wallet-as-a-service/embedded-wallet>

use aes::{
    Aes128, Aes192, Aes256,
    cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray},
};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use shared::{AppError, AppResult, DokuConfig};
use uuid::Uuid;

use crate::doku::{SnapClient, SnapReply, parse_amount_rp};

/// Token pelanggan DOKU berlaku 15 menit.
const CUSTOMER_TOKEN_SECS: i64 = 900;
const AES_BLOCK: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalletError {
    /// DOKU pasti menolak: tidak ada uang yang bergerak.
    Rejected { code: String, message: String },
    /// Tidak ada jawaban pasti: perintahnya mungkin sudah dijalankan DOKU.
    Unsure(String),
}

impl WalletError {
    /// Kode DOKU: `HTTP(3) + layanan(2) + kasus(2)`.
    fn is_case(&self, http: &str, case: &str) -> bool {
        matches!(self, Self::Rejected { code, .. }
            if code.len() == 7 && code.starts_with(http) && code.ends_with(case))
    }

    #[must_use]
    pub fn insufficient_funds(&self) -> bool {
        self.is_case("403", "14")
    }

    #[must_use]
    pub fn token_invalid(&self) -> bool {
        self.is_case("401", "01")
    }
}

impl std::fmt::Display for WalletError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected { code, message } => write!(f, "DOKU menolak ({code}) {message}"),
            Self::Unsure(reason) => write!(f, "DOKU belum pasti: {reason}"),
        }
    }
}

impl From<WalletError> for AppError {
    fn from(err: WalletError) -> Self {
        match err {
            WalletError::Rejected { .. } => {
                tracing::warn!(error = %err, "perintah DOKU Wallet ditolak");
                Self::Conflict(
                    "DOKU Wallet menolak permintaan ini. Coba lagi atau pakai cara bayar lain, ya."
                        .to_owned(),
                )
            }
            WalletError::Unsure(_) => Self::ExternalService(err.to_string()),
        }
    }
}

pub type WalletResult<T> = Result<T, WalletError>;

#[derive(Debug, Clone)]
pub struct CreateWalletAccountInput {
    pub external_ref: String,
    pub name: String,
    pub phone: String,
    pub email: String,
    pub redirect_url: String,
}

#[derive(Debug, Clone)]
pub struct WalletOtpInput {
    pub external_ref: String,
    pub reference_no: String,
    pub otp: String,
    pub device_id: String,
}

#[derive(Debug, Clone)]
pub struct WalletBinding {
    pub link_id: Option<String>,
    /// Halaman persetujuan DOKU yang dibuka pelanggan di browser.
    pub consent_url: String,
}

#[derive(Debug, Clone)]
pub struct UnbindWalletInput {
    pub external_ref: String,
    pub link_id: String,
    pub device_id: String,
    pub phone: String,
}

/// Sengaja tidak menurunkan `Debug` agar token tidak ikut tercetak di log.
#[derive(Clone)]
pub struct CustomerToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalletOp {
    Auth,
    Capture,
    Void,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalletOpStatus {
    Done {
        reference_no: Option<String>,
    },
    /// Gagal atau dibatalkan: pasti tidak dijalankan.
    Failed,
    /// DOKU tidak mengenal nomornya; bisa jadi permintaannya masih di jalan.
    NotFound,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct WalletHoldCommand {
    /// Nomor perintah ini sendiri.
    pub external_ref: String,
    /// Nomor tahanan yang diambil atau dilepas.
    pub hold_ref: String,
    pub hold_reference_no: String,
    pub amount_rp: i64,
    pub title: String,
}

#[async_trait]
pub trait WalletProvider: Send + Sync {
    /// DOKU mengirim OTP ke HP pelanggan. Mengembalikan nomor referensi DOKU.
    async fn create_account(&self, input: CreateWalletAccountInput) -> WalletResult<String>;
    /// Mengembalikan halaman pembuatan PIN bila OTP-nya untuk membuat akun.
    async fn verify_otp(&self, input: WalletOtpInput) -> WalletResult<Option<String>>;
    async fn bind(
        &self,
        external_ref: &str,
        doku_account_id: &str,
        redirect_url: &str,
    ) -> WalletResult<WalletBinding>;
    /// Setelah ini DOKU meminta OTP lewat `verify_otp`. Mengembalikan nomor referensi DOKU.
    async fn unbind(&self, input: UnbindWalletInput) -> WalletResult<String>;
    async fn token_from_auth_code(&self, auth_code: &str) -> WalletResult<CustomerToken>;
    async fn token_from_refresh(&self, refresh_token: &str) -> WalletResult<CustomerToken>;
    /// Tautan yang masih aktif bisa memberi authCode baru tanpa pelanggan.
    async fn auth_code_for(&self, doku_account_id: &str) -> WalletResult<String>;

    async fn balance(&self, token: &str) -> WalletResult<i64>;
    /// Mengembalikan nomor referensi DOKU untuk tahanan itu.
    async fn hold(&self, external_ref: &str, amount_rp: i64, token: &str) -> WalletResult<String>;
    /// Sekali ambil; sisa tahanan kembali ke pelanggan.
    async fn capture(&self, input: WalletHoldCommand, token: &str) -> WalletResult<()>;
    async fn void(&self, input: WalletHoldCommand, token: &str) -> WalletResult<()>;
    async fn status(&self, external_ref: &str, op: WalletOp) -> WalletOpStatus;
}

pub struct DokuWalletClient {
    snap: SnapClient,
    merchant_id: String,
    aes_key: String,
    amount_as_object: bool,
}

impl DokuWalletClient {
    /// `None` bila fitur DOKU Wallet tidak dinyalakan.
    pub fn from_config(config: &DokuConfig) -> AppResult<Option<Self>> {
        let Some(wallet) = &config.wallet else {
            return Ok(None);
        };
        Ok(Some(Self {
            snap: SnapClient::new(config, &wallet.private_key_pem)?,
            merchant_id: config.client_id.clone(),
            aes_key: wallet.aes_key.clone(),
            amount_as_object: wallet.amount_as_object,
        }))
    }

    /// Dokumentasi auth/capture menulis `amount` sebagai teks, berbeda dari API SNAP DOKU lain.
    fn amount(&self, amount_rp: i64) -> Value {
        let value = format!("{amount_rp}.00");
        if self.amount_as_object {
            json!({ "value": value, "currency": "IDR" })
        } else {
            Value::String(value)
        }
    }

    async fn call(&self, path: &str, body: Value, token: Option<&str>) -> WalletResult<Value> {
        read_reply(self.snap.post(path, &body, token).await)
    }

    async fn customer_token(&self, body: Value) -> WalletResult<CustomerToken> {
        let res = read_reply(
            self.snap
                .token_post("/authorization/v1/access-token/b2b2c", &body)
                .await,
        )?;
        let access_token = text(&res, "accessToken");
        if access_token.is_empty() {
            return Err(WalletError::Unsure("token pelanggan kosong".to_owned()));
        }
        let limit = Utc::now() + Duration::seconds(CUSTOMER_TOKEN_SECS);
        let stated = DateTime::parse_from_rfc3339(&text(&res, "accessTokenExpiryTime"))
            .map_or(limit, |at| at.with_timezone(&Utc));
        Ok(CustomerToken {
            access_token,
            refresh_token: Some(text(&res, "refreshToken")).filter(|t| !t.is_empty()),
            expires_at: stated.min(limit),
        })
    }
}

fn text(body: &Value, key: &str) -> String {
    body[key].as_str().unwrap_or_default().trim().to_owned()
}

/// Hanya penolakan yang dijawab DOKU sendiri dengan kodenya yang dianggap pasti.
fn read_reply(reply: AppResult<SnapReply>) -> WalletResult<Value> {
    let reply = reply.map_err(|err| WalletError::Unsure(err.to_string()))?;
    let (http, code) = (reply.http_status, reply.code.as_str());
    let well_formed = code.len() == 7 && code.starts_with(&http.to_string());
    if http == 200 && well_formed && code.ends_with("00") {
        return Ok(reply.body);
    }
    // 409 = nomor sudah pernah dipakai: bisa jadi sudah berhasil, wajib cek status.
    let definite = (400..500).contains(&http)
        && !matches!(http, 408 | 409 | 429)
        && code != "4044318"
        && well_formed;
    if definite {
        Err(WalletError::Rejected {
            code: reply.code,
            message: reply.message,
        })
    } else {
        Err(WalletError::Unsure(reply.summary()))
    }
}

/// `authCode` DOKU: base64 dari AES/ECB/PKCS5 dengan Secret Key sebagai kunci.
fn decrypt_auth_code(cipher_text: &str, key: &str) -> Option<String> {
    let mut data = BASE64.decode(cipher_text).ok()?;
    if data.is_empty() || data.len() % AES_BLOCK != 0 {
        return None;
    }
    let key = key.as_bytes();
    match key.len() {
        16 => decrypt_blocks(&Aes128::new_from_slice(key).ok()?, &mut data),
        24 => decrypt_blocks(&Aes192::new_from_slice(key).ok()?, &mut data),
        32 => decrypt_blocks(&Aes256::new_from_slice(key).ok()?, &mut data),
        _ => return None,
    }
    let pad = usize::from(*data.last()?);
    if !(1..=AES_BLOCK).contains(&pad) {
        return None;
    }
    let (plain, padding) = data.split_at(data.len() - pad);
    if padding.iter().any(|b| usize::from(*b) != pad) {
        return None;
    }
    String::from_utf8(plain.to_vec())
        .ok()
        .filter(|code| !code.is_empty())
}

fn decrypt_blocks(cipher: &impl BlockDecrypt, data: &mut [u8]) {
    for block in data.as_chunks_mut::<AES_BLOCK>().0 {
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
    }
}

#[async_trait]
impl WalletProvider for DokuWalletClient {
    async fn create_account(&self, input: CreateWalletAccountInput) -> WalletResult<String> {
        let res = self
            .call(
                "/snap-adapter/b2b/v1.0/registration-account-creation",
                json!({
                    "partnerReferenceNo": input.external_ref,
                    "name": input.name,
                    "phoneNo": input.phone,
                    "email": input.email,
                    "redirectUrl": input.redirect_url,
                }),
                None,
            )
            .await?;
        Ok(text(&res, "referenceNo"))
    }

    async fn verify_otp(&self, input: WalletOtpInput) -> WalletResult<Option<String>> {
        let res = self
            .call(
                "/snap-adapter/b2b/v1.0/otp-verification",
                json!({
                    "originalPartnerReferenceNo": input.external_ref,
                    "originalReferenceNo": input.reference_no,
                    "otp": input.otp,
                    "additionalInfo": { "deviceId": input.device_id },
                }),
                None,
            )
            .await?;
        let url = text(&res, "qparamsURL");
        if url.is_empty() {
            return Ok(None);
        }
        let joiner = if url.contains('?') { '&' } else { '?' };
        Ok(Some(format!("{url}{joiner}action=action")))
    }

    async fn bind(
        &self,
        external_ref: &str,
        doku_account_id: &str,
        redirect_url: &str,
    ) -> WalletResult<WalletBinding> {
        let res = self
            .call(
                "/snap-adapter/b2b/v1.0/registration-account-binding",
                json!({
                    "partnerReferenceNo": external_ref,
                    "redirectUrl": redirect_url,
                    "successParams": { "accountId": doku_account_id },
                    "merchantId": self.merchant_id,
                }),
                None,
            )
            .await?;
        let url = text(&res, "redirectUrl");
        Ok(WalletBinding {
            link_id: Some(text(&res, "linkId")).filter(|id| !id.is_empty()),
            consent_url: if url.is_empty() {
                text(&res, "webRedirectUrl")
            } else {
                url
            },
        })
    }

    async fn unbind(&self, input: UnbindWalletInput) -> WalletResult<String> {
        let res = self
            .call(
                "/snap-adapter/b2b/v1.0/registration-account-unbinding",
                json!({
                    "partnerReferenceNo": input.external_ref,
                    "linkId": input.link_id,
                    "merchantId": self.merchant_id,
                    "additionalInfo": {
                        "deviceId": input.device_id,
                        "channel": "mobile",
                        "phoneNo": input.phone,
                    },
                }),
                None,
            )
            .await?;
        Ok(text(&res, "referenceNo"))
    }

    async fn token_from_auth_code(&self, auth_code: &str) -> WalletResult<CustomerToken> {
        self.customer_token(json!({ "grantType": "authorization_code", "authCode": auth_code }))
            .await
    }

    /// Tidak tertulis di dokumentasi DOKU; bentuknya mengikuti standar SNAP BI.
    async fn token_from_refresh(&self, refresh_token: &str) -> WalletResult<CustomerToken> {
        self.customer_token(json!({ "grantType": "refresh_token", "refreshToken": refresh_token }))
            .await
    }

    async fn auth_code_for(&self, doku_account_id: &str) -> WalletResult<String> {
        let res = self
            .call(
                "/snap-adapter/b2b/v1.0/registration-account-inquiry",
                json!({
                    "partnerReferenceNo": Uuid::new_v4().to_string(),
                    "additionalInfo": { "accountId": doku_account_id },
                }),
                None,
            )
            .await?;
        decrypt_auth_code(&text(&res["additionalInfo"], "authCode"), &self.aes_key).ok_or_else(
            || WalletError::Rejected {
                code: "AUTHCODE".to_owned(),
                message: "authCode tidak bisa dibuka".to_owned(),
            },
        )
    }

    async fn balance(&self, token: &str) -> WalletResult<i64> {
        let res = self
            .call(
                "/snap-adapter/b2b2c/v1.0/balance-inquiry",
                json!({ "partnerReferenceNo": Uuid::new_v4().to_string() }),
                Some(token),
            )
            .await?;
        let info = res["accountInfo"].get(0).unwrap_or(&res["accountInfo"]);
        parse_amount_rp(&info["amount"])
            .ok_or_else(|| WalletError::Unsure("saldo tidak terbaca".to_owned()))
    }

    async fn hold(&self, external_ref: &str, amount_rp: i64, token: &str) -> WalletResult<String> {
        let res = self
            .call(
                "/dw/b2b2c/v1.0/auth/payment",
                json!({
                    "partnerReferenceNo": external_ref,
                    "merchantId": self.merchant_id,
                    "amount": self.amount(amount_rp),
                }),
                Some(token),
            )
            .await?;
        Ok(text(&res, "referenceNo"))
    }

    async fn capture(&self, input: WalletHoldCommand, token: &str) -> WalletResult<()> {
        self.call(
            "/dw/b2b2c/v1.0/auth/capture",
            json!({
                "originalReferenceNo": input.hold_reference_no,
                "originalPartnerReferenceNo": input.hold_ref,
                "merchantId": self.merchant_id,
                "partnerCaptureNo": input.external_ref,
                "captureAmount": self.amount(input.amount_rp),
                "title": input.title,
                "lastCapture": true,
            }),
            Some(token),
        )
        .await
        .map(|_| ())
    }

    async fn void(&self, input: WalletHoldCommand, token: &str) -> WalletResult<()> {
        self.call(
            "/dw/b2b2c/v1.0/auth/void",
            json!({
                "originalReferenceNo": input.hold_reference_no,
                "originalPartnerReferenceNo": input.hold_ref,
                "merchantId": self.merchant_id,
                "partnerVoidNo": input.external_ref,
                "reason": input.title,
            }),
            Some(token),
        )
        .await
        .map(|_| ())
    }

    async fn status(&self, external_ref: &str, op: WalletOp) -> WalletOpStatus {
        let service_code = match op {
            WalletOp::Auth => "63",
            WalletOp::Capture => "65",
            WalletOp::Void => "67",
        };
        let res = self
            .call(
                "/dw/b2b/v1.0/debit/status",
                json!({
                    "originalPartnerReferenceNo": external_ref,
                    "merchantId": self.merchant_id,
                    "serviceCode": service_code,
                }),
                None,
            )
            .await;
        match res {
            Ok(body) => match text(&body, "latestTransactionStatus").as_str() {
                "00" => WalletOpStatus::Done {
                    reference_no: Some(text(&body, "originalReferenceNo"))
                        .filter(|r| !r.is_empty()),
                },
                "05" | "06" => WalletOpStatus::Failed,
                "07" => WalletOpStatus::NotFound,
                _ => WalletOpStatus::Unknown,
            },
            Err(err) if err.is_case("404", "01") => WalletOpStatus::NotFound,
            Err(err) if err.is_case("404", "04") => WalletOpStatus::Failed,
            Err(_) => WalletOpStatus::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(http_status: u16, code: &str) -> AppResult<SnapReply> {
        Ok(SnapReply {
            http_status,
            code: code.to_owned(),
            message: String::new(),
            body: json!({}),
        })
    }

    #[test]
    fn only_dokus_own_refusal_counts_as_certain() {
        assert!(read_reply(reply(200, "2006300")).is_ok());
        for (http, code) in [
            (200, ""),
            (200, "2006301"),
            (202, "2026300"),
            (400, ""),
            (403, "Forbidden"),
            (404, "4044318"),
            (409, "4096301"),
            (500, "5006300"),
            (504, "5046300"),
        ] {
            assert!(
                matches!(read_reply(reply(http, code)), Err(WalletError::Unsure(_))),
                "{http} {code}"
            );
        }
        let short = read_reply(reply(403, "4036314")).unwrap_err();
        assert!(short.insufficient_funds() && !short.token_invalid());
        assert!(
            read_reply(reply(401, "4016301"))
                .unwrap_err()
                .token_invalid()
        );
        assert!(matches!(
            read_reply(Err(AppError::ExternalService("timeout".to_owned()))),
            Err(WalletError::Unsure(_))
        ));
    }

    #[test]
    fn auth_code_is_opened_like_dokus_java_example() {
        // printf 'auth-code-123' | openssl enc -aes-128-ecb -K <hex "0123456789abcdef"> -base64
        let sealed = "gmFFxuFigrzRur3aokSidg==";
        assert_eq!(
            decrypt_auth_code(sealed, "0123456789abcdef").as_deref(),
            Some("auth-code-123")
        );
        assert_eq!(decrypt_auth_code(sealed, "fedcba9876543210"), None);
        assert_eq!(decrypt_auth_code(sealed, "pendek"), None);
        assert_eq!(decrypt_auth_code("bukan base64!", "0123456789abcdef"), None);
    }
}
