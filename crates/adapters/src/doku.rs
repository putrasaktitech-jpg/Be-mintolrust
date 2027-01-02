//! Adapter DOKU.
//! - Pembayaran masuk: **DOKU Checkout** (non-SNAP, tanda tangan `HMAC-SHA256` dengan Secret Key).
//! - Pencairan mitra: **Kirim DOKU** (SNAP, token B2B `SHA256withRSA` + `HMAC-SHA512`).

use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, FixedOffset, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use hmac::{Hmac, Mac};
use ring::{rand::SystemRandom, rsa::KeyPair as RsaKeyPair, signature::RSA_PKCS1_SHA256};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};
use shared::{AppError, AppResult, DokuConfig};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::PaymentProvider;

pub const PROVIDER: &str = "doku";
pub const SIMULATOR_PROVIDER: &str = "simulator";
pub const CHECKOUT_DUE_MINUTES: i64 = 60;

const CHECKOUT_PATH: &str = "/checkout/v1/payment";
const TOKEN_PATH: &str = "/authorization/v1/access-token/b2b";
const BANK_INQUIRY_PATH: &str = "/snap/v1.1/emoney/bank-account-inquiry";
const TRANSFER_PATH: &str = "/snap/v1.1/emoney/transfer-bank";
/// Path resmi cek status Kirim DOKU (memang bernama `qr-mpm-status` di dokumentasi DOKU).
const TRANSFER_STATUS_PATH: &str = "/snap/v1.1/qr/qr-mpm-status";
const TRANSFER_SERVICE_CODE: &str = "43";
const BIFAST_CHANNEL_CODE: &str = "11";
const SENDER_COUNTRY: &str = "ID";
const VA_CHANNELS: [&str; 10] = [
    "VIRTUAL_ACCOUNT_BCA",
    "VIRTUAL_ACCOUNT_BANK_MANDIRI",
    "VIRTUAL_ACCOUNT_BANK_SYARIAH_MANDIRI",
    "VIRTUAL_ACCOUNT_BRI",
    "VIRTUAL_ACCOUNT_BNI",
    "VIRTUAL_ACCOUNT_BANK_PERMATA",
    "VIRTUAL_ACCOUNT_BANK_CIMB",
    "VIRTUAL_ACCOUNT_BANK_DANAMON",
    "VIRTUAL_ACCOUNT_BTN",
    "VIRTUAL_ACCOUNT_DOKU",
];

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
    pub checkout_url: Option<String>,
    pub va_number: Option<String>,
    pub qr_string: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentInquiryStatus {
    Paid,
    Pending,
    Expired,
    Refunded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaymentInquiry {
    pub status: PaymentInquiryStatus,
    /// Nominal menurut DOKU; `None` bila penyedia tidak menyebutkannya.
    pub amount_rp: Option<i64>,
}

/// Header notifikasi HTTP DOKU (non-SNAP).
#[derive(Debug, Clone)]
pub struct NotificationHeaders {
    pub client_id: String,
    pub request_id: String,
    pub request_timestamp: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentNotification {
    pub external_ref: String,
    pub amount_rp: i64,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct BankAccountInput {
    pub bank_code: String,
    pub account_number: String,
    pub holder_name: String,
    pub amount_rp: i64,
}

#[derive(Debug, Clone)]
pub struct BankAccountInquiry {
    pub session_id: String,
    pub holder_name: String,
    pub fee_rp: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct DisbursementInput {
    pub external_ref: String,
    pub bank_code: String,
    pub account_number: String,
    pub holder_name: String,
    pub beneficiary_phone: String,
    pub amount_rp: i64,
    pub session_id: String,
}

/// Hasil transfer. `Pending` berarti BELUM PASTI: dana mungkin sudah terkirim,
/// jadi dilarang mengirim ulang sebelum statusnya dicek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisbursementOutcome {
    Settled { provider_ref: Option<String> },
    Pending { reason: String },
    Rejected { reason: String },
}

#[derive(Debug, Clone)]
pub struct DisbursementStatusInput {
    pub external_ref: String,
    pub bank_code: String,
    pub account_number: String,
}

/// Kunci privat RSA merchant, menerima PEM PKCS#8 (`PRIVATE KEY`) maupun PKCS#1 (`RSA PRIVATE KEY`).
pub fn parse_rsa_private_key(private_key_pem: &str) -> AppResult<RsaKeyPair> {
    let parsed = if private_key_pem.contains("BEGIN RSA PRIVATE KEY") {
        RsaKeyPair::from_der(&decode_pem_block(private_key_pem, "RSA PRIVATE KEY")?)
    } else {
        RsaKeyPair::from_pkcs8(&decode_pem_block(private_key_pem, "PRIVATE KEY")?)
    };
    parsed.map_err(|err| AppError::Internal(format!("DOKU_PRIVATE_KEY_PEM tidak valid: {err}")))
}

/// Signature asimetris SNAP (`SHA256withRSA`, base64) untuk meminta token B2B.
pub fn sign_snap_rsa_sha256(key_pair: &RsaKeyPair, payload: &str) -> AppResult<String> {
    let mut sig = vec![0_u8; key_pair.public().modulus_len()];
    key_pair
        .sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            payload.as_bytes(),
            &mut sig,
        )
        .map_err(|_| AppError::Internal("Gagal menandatangani payload SNAP DOKU.".to_owned()))?;
    Ok(BASE64.encode(sig))
}

/// Signature simetris SNAP (`HMAC-SHA512`, base64).
pub fn sign_snap_hmac_sha512(secret: &str, string_to_sign: &str) -> AppResult<String> {
    let mut mac = Hmac::<Sha512>::new_from_slice(secret.as_bytes())
        .map_err(|_| AppError::Internal("Secret HMAC DOKU tidak valid.".to_owned()))?;
    mac.update(string_to_sign.as_bytes());
    Ok(BASE64.encode(mac.finalize().into_bytes()))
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

/// Komponen tanda tangan non-SNAP. `body = None` untuk metode GET (tanpa baris `Digest`).
fn non_snap_components(
    client_id: &str,
    request_id: &str,
    timestamp: &str,
    target: &str,
    body: Option<&[u8]>,
) -> String {
    let mut raw = format!(
        "Client-Id:{client_id}\nRequest-Id:{request_id}\nRequest-Timestamp:{timestamp}\nRequest-Target:{target}"
    );
    if let Some(bytes) = body {
        raw.push_str("\nDigest:");
        raw.push_str(&BASE64.encode(Sha256::digest(bytes)));
    }
    raw
}

fn non_snap_mac(secret: &str, components: &str) -> AppResult<Hmac<Sha256>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| AppError::Internal("Secret DOKU tidak valid.".to_owned()))?;
    mac.update(components.as_bytes());
    Ok(mac)
}

pub fn sign_non_snap(
    client_id: &str,
    secret: &str,
    request_id: &str,
    timestamp: &str,
    target: &str,
    body: Option<&[u8]>,
) -> AppResult<String> {
    let components = non_snap_components(client_id, request_id, timestamp, target, body);
    let mac = non_snap_mac(secret, &components)?;
    Ok(format!(
        "HMACSHA256={}",
        BASE64.encode(mac.finalize().into_bytes())
    ))
}

/// Verifikasi waktu-konstan tanda tangan notifikasi DOKU.
fn verify_non_snap(
    client_id: &str,
    secret: &str,
    target: &str,
    headers: &NotificationHeaders,
    body: &[u8],
) -> AppResult<()> {
    if headers.client_id != client_id {
        return Err(AppError::Unauthorized);
    }
    let given = headers
        .signature
        .trim()
        .strip_prefix("HMACSHA256=")
        .and_then(|b64| BASE64.decode(b64).ok())
        .ok_or(AppError::Unauthorized)?;
    let components = non_snap_components(
        client_id,
        &headers.request_id,
        &headers.request_timestamp,
        target,
        Some(body),
    );
    non_snap_mac(secret, &components)?
        .verify_slice(&given)
        .map_err(|_| AppError::Unauthorized)
}

/// Membaca nominal DOKU (`150000`, `20000.00`, `"20000.00"`) tanpa pernah membulatkan pecahan.
pub(crate) fn parse_amount_rp(raw: &Value) -> Option<i64> {
    // DOKU menulis nominal sebagai angka, teks, atau objek `{ "value": "2500.00" }`.
    let raw = raw.get("value").unwrap_or(raw);
    let text = match raw {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let (whole, fraction) = text.split_once('.').unwrap_or((text.as_str(), ""));
    if !fraction.chars().all(|c| c == '0') {
        return None;
    }
    whole.parse::<i64>().ok().filter(|v| *v >= 0)
}

fn parse_notification(body: &[u8]) -> AppResult<PaymentNotification> {
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| AppError::Validation("Payload notifikasi DOKU tidak valid.".to_owned()))?;
    let external_ref = val["order"]["invoice_number"]
        .as_str()
        .filter(|s| !s.is_empty());
    match (external_ref, parse_amount_rp(&val["order"]["amount"])) {
        (Some(reference), Some(amount_rp)) => Ok(PaymentNotification {
            external_ref: reference.to_owned(),
            amount_rp,
            status: val["transaction"]["status"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_uppercase(),
        }),
        _ => Err(AppError::Validation(
            "Notifikasi DOKU tidak memuat nomor invoice atau nominal.".to_owned(),
        )),
    }
}

/// Mengubah kode/nama bank menjadi kode BI 3 digit yang diminta DOKU.
#[must_use]
pub fn normalize_bank_code(raw: &str) -> Option<&'static str> {
    const BANKS: [(&str, &str); 28] = [
        ("BRI", "002"),
        ("MANDIRI", "008"),
        ("BNI", "009"),
        ("DANAMON", "011"),
        ("PERMATA", "013"),
        ("BCA", "014"),
        ("MAYBANK", "016"),
        ("PANIN", "019"),
        ("CIMB", "022"),
        ("UOB", "023"),
        ("OCBC", "028"),
        ("DBS", "046"),
        ("BJB", "110"),
        ("BANK DKI", "111"),
        ("MUAMALAT", "147"),
        ("SINARMAS", "153"),
        ("BTN", "200"),
        ("BTPN", "213"),
        ("MEGA", "426"),
        ("BUKOPIN", "441"),
        ("BSI", "451"),
        ("NEO", "490"),
        ("BLU", "501"),
        ("SEABANK", "535"),
        ("JAGO", "542"),
        ("SUPERBANK", "562"),
        ("ALLO", "567"),
        ("BNC", "490"),
    ];
    let wanted = raw.trim().to_ascii_uppercase();
    // Aplikasi memakai kode seperti `ID_BCA`.
    let wanted = wanted.strip_prefix("ID_").unwrap_or(&wanted);
    BANKS
        .iter()
        .find(|(name, code)| *name == wanted || *code == wanted)
        .map(|(_, code)| *code)
}

/// Mencocokkan nama pemilik rekening (mengabaikan kapital, spasi & tanda baca).
#[must_use]
pub fn holder_names_match(expected: &str, actual: &str) -> bool {
    let clean = |raw: &str| -> String {
        raw.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_uppercase)
            .collect()
    };
    let (a, b) = (clean(expected), clean(actual));
    // Sebagian bank memotong nama panjang; terima bila salah satu awalan yang lain (min. 10 huruf).
    !a.is_empty()
        && (a == b || (a.len().min(b.len()) >= 10 && (a.starts_with(&b) || b.starts_with(&a))))
}

fn split_name(full: &str) -> (String, String) {
    let mut parts = full.split_whitespace();
    let first = parts.next().unwrap_or("-").to_owned();
    let rest = parts.collect::<Vec<_>>().join(" ");
    let last = if rest.is_empty() { first.clone() } else { rest };
    (first, last)
}

fn wib() -> AppResult<FixedOffset> {
    FixedOffset::east_opt(7 * 3600)
        .ok_or_else(|| AppError::Internal("Offset WIB tidak valid.".to_owned()))
}

fn utc_timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn snap_timestamp() -> AppResult<String> {
    Ok(Utc::now()
        .with_timezone(&wib()?)
        .to_rfc3339_opts(SecondsFormat::Secs, false))
}

/// `expired_date` Checkout berformat `yyyyMMddHHmmss` pada zona UTC+7.
fn parse_checkout_expiry(raw: Option<&str>) -> AppResult<DateTime<Utc>> {
    let parsed = raw
        .and_then(|v| NaiveDateTime::parse_from_str(v, "%Y%m%d%H%M%S").ok())
        .and_then(|naive| wib().ok()?.from_local_datetime(&naive).single());
    Ok(parsed.map_or_else(
        || Utc::now() + chrono::Duration::minutes(CHECKOUT_DUE_MINUTES),
        |dt| dt.with_timezone(&Utc),
    ))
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

pub(crate) struct SnapReply {
    pub(crate) http_status: u16,
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) body: Value,
}

impl SnapReply {
    pub(crate) fn summary(&self) -> String {
        format!("{} {} {}", self.http_status, self.code, self.message)
    }
}

/// Mengartikan balasan Transfer Bank sesuai tabel kode Kirim DOKU.
/// Semua yang tidak secara tegas gagal dianggap `Pending` agar dana tidak pernah dikirim dua kali.
fn classify_transfer(reply: &SnapReply) -> DisbursementOutcome {
    let http_class = reply.http_status;
    if http_class == 200 && reply.code == "2004300" {
        return DisbursementOutcome::Settled {
            provider_ref: reply.body["referenceNo"].as_str().map(ToOwned::to_owned),
        };
    }
    // 409 = referensi/sesi sudah pernah diproses: bisa jadi SUDAH berhasil, wajib cek status.
    // 429/408 dan 5xx juga tidak membuktikan transfer batal.
    let definite_failure =
        (400..500).contains(&http_class) && !matches!(http_class, 408 | 409 | 429);
    if definite_failure && !reply.code.is_empty() {
        DisbursementOutcome::Rejected {
            reason: reply.summary(),
        }
    } else {
        DisbursementOutcome::Pending {
            reason: reply.summary(),
        }
    }
}

/// Klien API SNAP DOKU (token B2B RSA + tanda tangan HMAC), dipakai Kirim DOKU dan DOKU Wallet.
pub(crate) struct SnapClient {
    client: reqwest::Client,
    base_url: String,
    client_id: String,
    secret_key: String,
    key_pair: RsaKeyPair,
    cached_token: Mutex<Option<(String, Instant)>>,
}

impl SnapClient {
    pub(crate) fn new(config: &DokuConfig, private_key_pem: &str) -> AppResult<Self> {
        Ok(Self {
            client: build_http_client()?,
            base_url: config.base_url.trim_end_matches('/').to_owned(),
            client_id: config.client_id.clone(),
            secret_key: config.secret_key.clone(),
            key_pair: parse_rsa_private_key(private_key_pem)?,
            cached_token: Mutex::new(None),
        })
    }

    /// Endpoint token (B2B dan B2B2C) ditandatangani dengan kunci RSA, bukan HMAC.
    pub(crate) async fn token_post(&self, path: &str, body: &Value) -> AppResult<SnapReply> {
        let timestamp = utc_timestamp();
        let signature =
            sign_snap_rsa_sha256(&self.key_pair, &format!("{}|{timestamp}", self.client_id))?;
        let res = self
            .client
            .post(format!("{}{path}", self.base_url))
            .header("X-CLIENT-KEY", &self.client_id)
            .header("X-TIMESTAMP", &timestamp)
            .header("X-SIGNATURE", signature)
            .json(body)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("Token DOKU gagal: {e}")))?;
        Ok(read_snap_reply(res).await)
    }

    async fn b2b_token(&self) -> AppResult<String> {
        let mut cached = self.cached_token.lock().await;
        if let Some((token, valid_until)) = cached.as_ref()
            && Instant::now() < *valid_until
        {
            return Ok(token.clone());
        }

        let reply = self
            .token_post(
                TOKEN_PATH,
                &serde_json::json!({ "grantType": "client_credentials" }),
            )
            .await?;
        let val = &reply.body;
        let token = val["accessToken"]
            .as_str()
            .filter(|t| (200..300).contains(&reply.http_status) && !t.is_empty())
            .ok_or_else(|| {
                AppError::ExternalService(format!("Token DOKU ditolak: {}", reply.summary()))
            })?
            .to_owned();
        let ttl_secs = val["expiresIn"]
            .as_u64()
            .or_else(|| val["expiresIn"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(900);
        let valid_for = Duration::from_secs(ttl_secs.saturating_sub(60));
        *cached = Some((token.clone(), Instant::now() + valid_for));
        Ok(token)
    }

    /// `customer_token` diisi untuk perintah atas nama pelanggan (B2B2C).
    pub(crate) async fn post(
        &self,
        path: &str,
        body: &Value,
        customer_token: Option<&str>,
    ) -> AppResult<SnapReply> {
        let token = self.b2b_token().await?;
        let timestamp = snap_timestamp()?;
        let raw = serde_json::to_vec(body)
            .map_err(|e| AppError::Internal(format!("Serialisasi DOKU gagal: {e}")))?;
        let to_sign = build_snap_symmetric_string_to_sign("POST", path, &token, &raw, &timestamp);
        let signature = sign_snap_hmac_sha512(&self.secret_key, &to_sign)?;
        // X-EXTERNAL-ID wajib numerik dan unik per hari.
        let external_id = format!("{:020}", Uuid::new_v4().as_u128() % 10_u128.pow(20));

        let mut request = self
            .client
            .post(format!("{}{path}", self.base_url))
            .bearer_auth(&token)
            .header("X-TIMESTAMP", timestamp)
            .header("X-SIGNATURE", signature)
            .header("X-PARTNER-ID", &self.client_id)
            .header("X-EXTERNAL-ID", external_id)
            .header("CHANNEL-ID", "H2H")
            .header("Content-Type", "application/json");
        if let Some(customer) = customer_token {
            request = request.header("Authorization-Customer", format!("Bearer {customer}"));
        }
        let res = request
            .body(raw)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("DOKU {path} gagal: {e}")))?;
        let reply = read_snap_reply(res).await;
        if reply.http_status == 401 {
            *self.cached_token.lock().await = None;
        }
        Ok(reply)
    }
}

async fn read_snap_reply(res: reqwest::Response) -> SnapReply {
    let http_status = res.status().as_u16();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    let text = |key: &str| body[key].as_str().unwrap_or_default().trim().to_owned();
    SnapReply {
        http_status,
        code: text("responseCode"),
        message: text("responseMessage"),
        body,
    }
}

fn build_http_client() -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| AppError::Internal(format!("Gagal membuat HTTP client DOKU: {e}")))
}

struct PayoutContext {
    snap: SnapClient,
    sender_name: String,
    sender_phone: String,
    sender_id_number: String,
    sender_id_type: String,
}

pub struct DokuClient {
    client: reqwest::Client,
    base_url: String,
    client_id: String,
    secret_key: String,
    notification_path: String,
    payout: Option<PayoutContext>,
}

impl DokuClient {
    pub fn new(config: &DokuConfig) -> AppResult<Self> {
        let payout = match &config.payout {
            Some(p) => Some(PayoutContext {
                snap: SnapClient::new(config, &p.private_key_pem)?,
                sender_name: p.sender_name.clone(),
                sender_phone: p.sender_phone.clone(),
                sender_id_number: p.sender_id_number.clone(),
                sender_id_type: p.sender_id_type.clone(),
            }),
            None => None,
        };
        Ok(Self {
            client: build_http_client()?,
            base_url: config.base_url.trim_end_matches('/').to_owned(),
            client_id: config.client_id.clone(),
            secret_key: config.secret_key.clone(),
            notification_path: config.notification_path.clone(),
            payout,
        })
    }

    fn payout_context(&self) -> AppResult<&PayoutContext> {
        self.payout.as_ref().ok_or_else(|| {
            AppError::Conflict(
                "Pencairan belum aktif: data Kirim DOKU (kunci privat & data pengirim) belum diisi."
                    .to_owned(),
            )
        })
    }
}

#[async_trait]
impl PaymentProvider for DokuClient {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    fn payout_enabled(&self) -> bool {
        self.payout.is_some()
    }

    async fn create_checkout(&self, input: CreateCheckoutInput) -> AppResult<CheckoutResult> {
        let channels: Vec<&str> = if input.method == "VA" {
            VA_CHANNELS.to_vec()
        } else {
            vec!["QRIS"]
        };
        let raw = serde_json::to_vec(&serde_json::json!({
            "order": {
                "amount": input.amount_rp,
                "invoice_number": input.external_ref,
                "currency": "IDR",
            },
            "payment": {
                "payment_due_date": CHECKOUT_DUE_MINUTES,
                "payment_method_types": channels,
            },
            "customer": { "name": input.customer_name },
        }))
        .map_err(|e| AppError::Internal(format!("Serialisasi checkout DOKU gagal: {e}")))?;

        let request_id = Uuid::new_v4().to_string();
        let timestamp = utc_timestamp();
        let signature = sign_non_snap(
            &self.client_id,
            &self.secret_key,
            &request_id,
            &timestamp,
            CHECKOUT_PATH,
            Some(&raw),
        )?;
        let res = self
            .client
            .post(format!("{}{CHECKOUT_PATH}", self.base_url))
            .header("Client-Id", &self.client_id)
            .header("Request-Id", request_id)
            .header("Request-Timestamp", timestamp)
            .header("Signature", signature)
            .header("Content-Type", "application/json")
            .body(raw)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("DOKU Checkout gagal: {e}")))?;
        let http_status = res.status();
        let val: Value = res.json().await.unwrap_or(Value::Null);
        let payment = &val["response"]["payment"];
        let checkout_url = payment["url"]
            .as_str()
            .filter(|u| http_status.is_success() && u.starts_with("https://"))
            .ok_or_else(|| {
                AppError::ExternalService(format!(
                    "DOKU Checkout ditolak: {http_status} {}",
                    val["error_messages"]
                ))
            })?;

        Ok(CheckoutResult {
            external_ref: input.external_ref,
            provider: PROVIDER.to_owned(),
            method: input.method,
            checkout_url: Some(checkout_url.to_owned()),
            va_number: None,
            qr_string: None,
            expires_at: parse_checkout_expiry(payment["expired_date"].as_str())?,
        })
    }

    fn verify_notification(
        &self,
        headers: &NotificationHeaders,
        body: &[u8],
    ) -> AppResult<PaymentNotification> {
        verify_non_snap(
            &self.client_id,
            &self.secret_key,
            &self.notification_path,
            headers,
            body,
        )?;
        parse_notification(body)
    }

    async fn inquire_payment(&self, external_ref: &str) -> AppResult<PaymentInquiry> {
        let path = format!("/orders/v1/status/{external_ref}");
        let request_id = Uuid::new_v4().to_string();
        let timestamp = utc_timestamp();
        let signature = sign_non_snap(
            &self.client_id,
            &self.secret_key,
            &request_id,
            &timestamp,
            &path,
            None,
        )?;
        let res = self
            .client
            .get(format!("{}{path}", self.base_url))
            .header("Client-Id", &self.client_id)
            .header("Request-Id", request_id)
            .header("Request-Timestamp", timestamp)
            .header("Signature", signature)
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("Cek status DOKU gagal: {e}")))?;
        // 404: pelanggan belum memilih kanal pembayaran sehingga transaksi belum tercatat.
        if res.status().as_u16() == 404 {
            return Ok(PaymentInquiry {
                status: PaymentInquiryStatus::Pending,
                amount_rp: None,
            });
        }
        if !res.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "Cek status DOKU mengembalikan {}",
                res.status()
            )));
        }
        let val: Value = res.json().await.map_err(|e| {
            AppError::ExternalService(format!("Respons status DOKU tidak valid: {e}"))
        })?;
        // FAILED/TIMEOUT menurut DOKU belum final: pelanggan masih bisa mencoba lagi.
        let status = match val["transaction"]["status"].as_str().unwrap_or_default() {
            "SUCCESS" => PaymentInquiryStatus::Paid,
            "EXPIRED" => PaymentInquiryStatus::Expired,
            "REFUNDED" => PaymentInquiryStatus::Refunded,
            _ => PaymentInquiryStatus::Pending,
        };
        Ok(PaymentInquiry {
            status,
            amount_rp: parse_amount_rp(&val["order"]["amount"]),
        })
    }

    async fn inquire_bank_account(&self, input: BankAccountInput) -> AppResult<BankAccountInquiry> {
        let sender = self.payout_context()?;
        let reply = sender
            .snap
            .post(
                BANK_INQUIRY_PATH,
                &serde_json::json!({
                    "partnerReferenceNo": Uuid::new_v4().simple().to_string(),
                    "customerNumber": sender.sender_phone,
                    "beneficiaryAccountNumber": input.account_number,
                    "amount": { "value": format!("{}.00", input.amount_rp), "currency": "IDR" },
                    "additionalInfo": {
                        "beneficiaryBankCode": input.bank_code,
                        "beneficiaryAccountName": input.holder_name,
                        "senderCountryCode": SENDER_COUNTRY,
                        "channelCode": BIFAST_CHANNEL_CODE,
                    }
                }),
                None,
            )
            .await?;
        let body = &reply.body;
        match (
            body["sessionId"].as_str(),
            body["beneficiaryAccountName"].as_str(),
        ) {
            (Some(session_id), Some(holder_name)) if reply.http_status == 200 => {
                Ok(BankAccountInquiry {
                    session_id: session_id.to_owned(),
                    holder_name: holder_name.to_owned(),
                    fee_rp: parse_amount_rp(&body["additionalInfo"]["feeAmount"]),
                })
            }
            _ => Err(AppError::ExternalService(format!(
                "Cek rekening DOKU gagal: {}",
                reply.summary()
            ))),
        }
    }

    async fn disburse(&self, input: DisbursementInput) -> AppResult<DisbursementOutcome> {
        let sender = self.payout_context()?;
        let (ben_first, ben_last) = split_name(&input.holder_name);
        let (sender_first, sender_last) = split_name(&sender.sender_name);
        let reply = sender
            .snap
            .post(
                TRANSFER_PATH,
                &serde_json::json!({
                    "partnerReferenceNo": input.external_ref,
                    "customerNumber": sender.sender_phone,
                    "beneficiaryAccountNumber": input.account_number,
                    "beneficiaryBankCode": input.bank_code,
                    "amount": { "value": format!("{}.00", input.amount_rp), "currency": "IDR" },
                    "sessionId": input.session_id,
                    "additionalInfo": {
                        "beneficiaryFirstName": ben_first,
                        "beneficiaryLastName": ben_last,
                        "beneficiaryPhoneNumber": input.beneficiary_phone.trim_start_matches('+'),
                        "beneficiaryAccountName": input.holder_name,
                        "senderCountryCode": SENDER_COUNTRY,
                        "senderFirstName": sender_first,
                        "senderLastName": sender_last,
                        "senderPersonalId": sender.sender_id_number,
                        "senderPersonalIdType": sender.sender_id_type,
                        "channelCode": BIFAST_CHANNEL_CODE,
                        "remark": "Pencairan Mitra Mintol",
                    }
                }),
                None,
            )
            .await?;
        Ok(classify_transfer(&reply))
    }

    async fn inquire_disbursement(
        &self,
        input: DisbursementStatusInput,
    ) -> AppResult<DisbursementOutcome> {
        let reply = self
            .payout_context()?
            .snap
            .post(
                TRANSFER_STATUS_PATH,
                &serde_json::json!({
                    "originalPartnerReferenceNo": input.external_ref,
                    "serviceCode": TRANSFER_SERVICE_CODE,
                    "beneficiaryAccountNumber": input.account_number,
                    "beneficiaryBankCode": input.bank_code,
                }),
                None,
            )
            .await?;
        let status = reply.body["latestTransactionStatus"]
            .as_str()
            .unwrap_or_default();
        Ok(match (reply.http_status, status) {
            (200, "00") => DisbursementOutcome::Settled {
                provider_ref: reply.body["originalReferenceNo"]
                    .as_str()
                    .map(ToOwned::to_owned),
            },
            (200, "04" | "06") => DisbursementOutcome::Rejected {
                reason: format!("status DOKU {status}"),
            },
            _ => DisbursementOutcome::Pending {
                reason: reply.summary(),
            },
        })
    }
}

/// Simulator pembayaran Rp0 untuk development & tes otomatis. Tidak pernah dipakai di production.
#[derive(Clone)]
pub struct LocalSimulatorPaymentProvider {
    pub webhook_secret: String,
}

pub const SIMULATOR_CLIENT_ID: &str = "MINTOL-SIMULATOR";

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
        SIMULATOR_PROVIDER
    }

    fn payout_enabled(&self) -> bool {
        true
    }

    async fn create_checkout(&self, input: CreateCheckoutInput) -> AppResult<CheckoutResult> {
        let suffix = input.order_id.as_u128() % 10_000_000_000;
        let is_va = input.method == "VA";
        Ok(CheckoutResult {
            checkout_url: Some(format!(
                "https://simulator.invalid/checkout/{}",
                input.external_ref
            )),
            va_number: is_va.then(|| format!("88808{suffix:010}")),
            qr_string: (!is_va).then(|| {
                format!(
                    "000201010212MINTOLQRIS{}RP{}",
                    input.external_ref, input.amount_rp
                )
            }),
            external_ref: input.external_ref,
            provider: SIMULATOR_PROVIDER.to_owned(),
            method: input.method,
            expires_at: Utc::now() + chrono::Duration::minutes(CHECKOUT_DUE_MINUTES),
        })
    }

    fn verify_notification(
        &self,
        headers: &NotificationHeaders,
        body: &[u8],
    ) -> AppResult<PaymentNotification> {
        verify_non_snap(
            SIMULATOR_CLIENT_ID,
            &self.webhook_secret,
            "/v1/webhooks/doku",
            headers,
            body,
        )?;
        parse_notification(body)
    }

    async fn inquire_payment(&self, _external_ref: &str) -> AppResult<PaymentInquiry> {
        Ok(PaymentInquiry {
            status: PaymentInquiryStatus::Paid,
            amount_rp: None,
        })
    }

    async fn inquire_bank_account(&self, input: BankAccountInput) -> AppResult<BankAccountInquiry> {
        Ok(BankAccountInquiry {
            session_id: Uuid::new_v4().simple().to_string(),
            holder_name: input.holder_name,
            fee_rp: None,
        })
    }

    async fn disburse(&self, input: DisbursementInput) -> AppResult<DisbursementOutcome> {
        Ok(DisbursementOutcome::Settled {
            provider_ref: Some(input.external_ref),
        })
    }

    async fn inquire_disbursement(
        &self,
        input: DisbursementStatusInput,
    ) -> AppResult<DisbursementOutcome> {
        Ok(DisbursementOutcome::Settled {
            provider_ref: Some(input.external_ref),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_snap_digest_matches_doku_format_and_get_omits_digest() {
        let post = non_snap_components("MCH-1", "req-1", "2020-08-11T08:45:42Z", "/a", Some(b"{}"));
        assert_eq!(
            post,
            "Client-Id:MCH-1\nRequest-Id:req-1\nRequest-Timestamp:2020-08-11T08:45:42Z\nRequest-Target:/a\nDigest:RBNvo1WzZ4oRRq0W9+hknpT7T8If536DEMBg9hyq/4o="
        );
        let get = non_snap_components("MCH-1", "req-1", "2020-08-11T08:45:42Z", "/a", None);
        assert!(!get.contains("Digest"));
    }

    #[test]
    fn notification_signature_rejects_tampered_body_and_foreign_client() {
        let sim = LocalSimulatorPaymentProvider::default();
        let body = br#"{"order":{"invoice_number":"INV-1","amount":20000.00},"transaction":{"status":"SUCCESS"}}"#;
        let ts = "2026-12-10T01:00:00Z";
        let mut headers = NotificationHeaders {
            client_id: SIMULATOR_CLIENT_ID.to_owned(),
            request_id: "r-1".to_owned(),
            request_timestamp: ts.to_owned(),
            signature: sign_non_snap(
                SIMULATOR_CLIENT_ID,
                &sim.webhook_secret,
                "r-1",
                ts,
                "/v1/webhooks/doku",
                Some(body),
            )
            .unwrap(),
        };
        let parsed = sim.verify_notification(&headers, body).unwrap();
        assert_eq!(parsed.amount_rp, 20_000);
        assert_eq!(parsed.external_ref, "INV-1");

        let tampered = br#"{"order":{"invoice_number":"INV-1","amount":1},"transaction":{"status":"SUCCESS"}}"#;
        assert!(sim.verify_notification(&headers, tampered).is_err());
        headers.client_id = "LAIN".to_owned();
        assert!(sim.verify_notification(&headers, body).is_err());
    }

    #[test]
    fn amounts_never_round_fractions() {
        assert_eq!(parse_amount_rp(&serde_json::json!(150_000)), Some(150_000));
        assert_eq!(
            parse_amount_rp(&serde_json::json!("20000.00")),
            Some(20_000)
        );
        assert_eq!(parse_amount_rp(&serde_json::json!("20000.50")), None);
        assert_eq!(parse_amount_rp(&serde_json::json!("-5")), None);
        assert_eq!(parse_amount_rp(&Value::Null), None);
    }

    #[test]
    fn ambiguous_transfer_replies_are_never_treated_as_failed_or_settled() {
        let reply = |http_status: u16, code: &str| SnapReply {
            http_status,
            code: code.to_owned(),
            message: String::new(),
            body: Value::Null,
        };
        let pending = [
            (202, "2024300"),
            (500, "5004300"),
            (504, "5044300"),
            (409, "4094301"),
            (200, ""),
            (400, ""),
        ];
        for (http, code) in pending {
            assert!(
                matches!(
                    classify_transfer(&reply(http, code)),
                    DisbursementOutcome::Pending { .. }
                ),
                "{http} {code}"
            );
        }
        assert!(matches!(
            classify_transfer(&reply(200, "2004300")),
            DisbursementOutcome::Settled { .. }
        ));
        assert!(matches!(
            classify_transfer(&reply(403, "4034314")),
            DisbursementOutcome::Rejected { .. }
        ));
    }

    #[test]
    fn bank_codes_and_holder_names_are_normalized() {
        assert_eq!(normalize_bank_code(" bca "), Some("014"));
        assert_eq!(normalize_bank_code("014"), Some("014"));
        assert_eq!(normalize_bank_code("BANK FIKTIF"), None);
        assert!(holder_names_match("Budi Santoso", "BUDI  SANTOSO"));
        assert!(holder_names_match("Budi Santoso Wijaya", "BUDI SANTOSO WI"));
        assert!(!holder_names_match("Budi Santoso", "SITI AMINAH"));
        assert!(!holder_names_match("Budi", "BUDIMAN"));
    }
}
