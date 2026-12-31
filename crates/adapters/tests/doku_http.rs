#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Menguji `DokuClient` lewat HTTP sungguhan ke server DOKU tiruan: format permintaan,
//! tanda tangan, dan cara setiap balasan ditafsirkan.

use std::{
    process::Command,
    sync::{Arc, Mutex},
};

use adapters::{
    BankAccountInput, CreateCheckoutInput, DisbursementInput, DisbursementOutcome,
    DisbursementStatusInput, DokuClient, DokuWalletClient, PaymentInquiryStatus, PaymentProvider,
    WalletError, WalletHoldCommand, WalletOp, WalletOpStatus, WalletProvider, sign_non_snap,
};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use serde_json::{Value, json};
use shared::{DokuConfig, DokuPayoutConfig, DokuWalletConfig};
use uuid::Uuid;

const CLIENT_ID: &str = "BRN-TEST-001";
const SECRET: &str = "SK-test";

#[derive(Clone)]
struct Recorded {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
struct Mock {
    reply: Arc<Mutex<(u16, Value)>>,
    seen: Arc<Mutex<Vec<Recorded>>>,
}

async fn handle(
    State(mock): State<Mock>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    let path = uri.path().to_owned();
    mock.seen.lock().unwrap().push(Recorded {
        method,
        path: path.clone(),
        headers,
        body: body.to_vec(),
    });
    if path.ends_with("/access-token/b2b") {
        let token = json!({ "responseCode": "2007300", "accessToken": "tok-1", "expiresIn": 900 });
        return (StatusCode::OK, token.to_string());
    }
    let (status, reply) = mock.reply.lock().unwrap().clone();
    (StatusCode::from_u16(status).unwrap(), reply.to_string())
}

fn throwaway_rsa_key() -> String {
    let out = Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ])
        .output()
        .expect("openssl diperlukan untuk membuat kunci uji sekali pakai");
    String::from_utf8(out.stdout).unwrap()
}

async fn start() -> (Mock, DokuClient) {
    let (mock, config) = start_mock().await;
    let client = DokuClient::new(&config).unwrap();
    (mock, client)
}

async fn start_mock() -> (Mock, DokuConfig) {
    let mock = Mock::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(handle).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let private_key_pem = throwaway_rsa_key();
    let config = DokuConfig {
        base_url,
        client_id: CLIENT_ID.to_owned(),
        secret_key: SECRET.to_owned(),
        notification_path: "/v1/webhooks/doku".to_owned(),
        payout: Some(DokuPayoutConfig {
            private_key_pem: private_key_pem.clone(),
            sender_name: "PT Mintol Uji".to_owned(),
            sender_phone: "6281200000000".to_owned(),
            sender_id_number: "3171000000000001".to_owned(),
            sender_id_type: "KTP".to_owned(),
        }),
        wallet: Some(DokuWalletConfig {
            private_key_pem,
            aes_key: "0123456789abcdef".to_owned(),
            amount_as_object: false,
            public_url: "https://api.uji.test".to_owned(),
            app_return_url: "krayo://saldo".to_owned(),
        }),
    };
    (mock, config)
}

fn header(record: &Recorded, name: &str) -> String {
    record
        .headers
        .get(name)
        .expect("header wajib tidak dikirim")
        .to_str()
        .unwrap()
        .to_owned()
}

fn assert_signed(record: &Recorded, with_body: bool) {
    let expected = sign_non_snap(
        CLIENT_ID,
        SECRET,
        &header(record, "Request-Id"),
        &header(record, "Request-Timestamp"),
        &record.path,
        with_body.then_some(record.body.as_slice()),
    )
    .unwrap();
    assert_eq!(header(record, "Signature"), expected);
}

#[tokio::test]
async fn checkout_request_is_signed_and_payment_page_is_returned() {
    let (mock, client) = start().await;
    let input = || CreateCheckoutInput {
        external_ref: "MTLORD123".to_owned(),
        order_id: Uuid::new_v4(),
        amount_rp: 110_000,
        method: "QRIS".to_owned(),
        customer_name: "Pelanggan".to_owned(),
    };
    *mock.reply.lock().unwrap() = (
        200,
        json!({
            "message": ["SUCCESS"],
            "response": { "payment": {
                "url": "https://sandbox.doku.com/checkout/link/abc",
                "expired_date": "20300101120000"
            }}
        }),
    );
    let checkout = client.create_checkout(input()).await.unwrap();
    assert_eq!(
        checkout.checkout_url.as_deref(),
        Some("https://sandbox.doku.com/checkout/link/abc")
    );
    // Jam DOKU adalah WIB (UTC+7).
    assert_eq!(
        checkout.expires_at.to_rfc3339(),
        "2030-01-01T05:00:00+00:00"
    );

    let seen = mock.seen.lock().unwrap()[0].clone();
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("POST", "/checkout/v1/payment")
    );
    assert_signed(&seen, true);
    let body: Value = serde_json::from_slice(&seen.body).unwrap();
    assert_eq!(body["order"]["amount"], 110_000);
    assert_eq!(body["order"]["invoice_number"], "MTLORD123");
    assert_eq!(body["payment"]["payment_method_types"], json!(["QRIS"]));

    *mock.reply.lock().unwrap() = (400, json!({ "error_messages": ["INVALID"] }));
    assert!(client.create_checkout(input()).await.is_err());
}

#[tokio::test]
async fn payment_status_is_only_paid_when_doku_says_success() {
    let (mock, client) = start().await;
    let reply = |status: &str| {
        (
            200,
            json!({ "order": { "amount": 110_000 }, "transaction": { "status": status } }),
        )
    };
    for (body, expected) in [
        (reply("SUCCESS"), PaymentInquiryStatus::Paid),
        (reply("EXPIRED"), PaymentInquiryStatus::Expired),
        (reply("FAILED"), PaymentInquiryStatus::Pending),
        (reply("STATUS_BARU"), PaymentInquiryStatus::Pending),
        ((404, json!({})), PaymentInquiryStatus::Pending),
    ] {
        *mock.reply.lock().unwrap() = body;
        let result = client.inquire_payment("MTLORD123").await.unwrap();
        assert_eq!(result.status, expected);
    }
    *mock.reply.lock().unwrap() = (500, json!({}));
    assert!(client.inquire_payment("MTLORD123").await.is_err());
    let seen = mock.seen.lock().unwrap()[0].clone();
    assert_eq!(seen.path, "/orders/v1/status/MTLORD123");
    assert_signed(&seen, false);
}

#[tokio::test]
async fn transfer_replies_are_classified_without_ever_assuming_success_or_failure() {
    let (mock, client) = start().await;
    *mock.reply.lock().unwrap() = (
        200,
        json!({
            "responseCode": "2004200", "sessionId": "sesi-1",
            "beneficiaryAccountName": "BUDI SANTOSO",
            "additionalInfo": { "feeAmount": { "value": "2500.00", "currency": "IDR" } }
        }),
    );
    let account = client
        .inquire_bank_account(BankAccountInput {
            bank_code: "014".to_owned(),
            account_number: "1234567890".to_owned(),
            holder_name: "Budi Santoso".to_owned(),
            amount_rp: 92_000,
        })
        .await
        .unwrap();
    assert_eq!(account.holder_name, "BUDI SANTOSO");
    assert_eq!(account.fee_rp, Some(2_500));

    for (status, code, expected) in [
        (200, "2004300", "settled"),
        (202, "2024300", "pending"),
        (409, "4094301", "pending"),
        (500, "5004301", "pending"),
        (504, "5044300", "pending"),
        (403, "4034314", "rejected"),
        (400, "4004301", "rejected"),
    ] {
        *mock.reply.lock().unwrap() = (
            status,
            json!({ "responseCode": code, "responseMessage": "x", "referenceNo": "R-1" }),
        );
        let outcome = client
            .disburse(DisbursementInput {
                external_ref: "PO-1".to_owned(),
                bank_code: "014".to_owned(),
                account_number: "1234567890".to_owned(),
                holder_name: "Budi Santoso".to_owned(),
                beneficiary_phone: "+6281234567890".to_owned(),
                amount_rp: 92_000,
                session_id: account.session_id.clone(),
            })
            .await
            .unwrap();
        let actual = match outcome {
            DisbursementOutcome::Settled { .. } => "settled",
            DisbursementOutcome::Pending { .. } => "pending",
            DisbursementOutcome::Rejected { .. } => "rejected",
        };
        assert_eq!(actual, expected, "kode {code}");
    }

    for (latest, settled) in [("00", true), ("03", false)] {
        *mock.reply.lock().unwrap() = (
            200,
            json!({ "responseCode": "2004700", "latestTransactionStatus": latest }),
        );
        let outcome = client
            .inquire_disbursement(DisbursementStatusInput {
                external_ref: "PO-1".to_owned(),
                bank_code: "014".to_owned(),
                account_number: "1234567890".to_owned(),
            })
            .await
            .unwrap();
        assert_eq!(
            matches!(outcome, DisbursementOutcome::Settled { .. }),
            settled
        );
    }

    let seen = mock.seen.lock().unwrap().clone();
    let tokens = seen
        .iter()
        .filter(|r| r.path.ends_with("/access-token/b2b"))
        .count();
    assert_eq!(tokens, 1, "token dipakai ulang selama masih berlaku");
    let transfer = seen
        .iter()
        .find(|r| r.path.ends_with("/transfer-bank"))
        .unwrap();
    assert!(
        header(transfer, "X-EXTERNAL-ID")
            .chars()
            .all(|c| c.is_ascii_digit())
    );
    assert_eq!(header(transfer, "X-PARTNER-ID"), CLIENT_ID);
    let body: Value = serde_json::from_slice(&transfer.body).unwrap();
    assert_eq!(body["partnerReferenceNo"], "PO-1");
    assert_eq!(body["sessionId"], "sesi-1");
    assert_eq!(body["amount"]["value"], "92000.00");
}

#[tokio::test]
async fn wallet_commands_carry_the_customer_token_and_exact_amounts() {
    let (mock, config) = start_mock().await;
    let wallet = DokuWalletClient::from_config(&config).unwrap().unwrap();
    let set = |status: u16, body: Value| *mock.reply.lock().unwrap() = (status, body);
    let last = || mock.seen.lock().unwrap().last().unwrap().clone();

    set(
        200,
        json!({ "responseCode": "2007400", "accessToken": "cust-1", "refreshToken": "r-1",
                "accessTokenExpiryTime": "2020-01-01T00:00:00+07:00" }),
    );
    let token = wallet.token_from_auth_code("kode").await.unwrap();
    assert_eq!(token.access_token, "cust-1");
    assert!(token.expires_at.timestamp() < 1_600_000_000);
    let seen = last();
    assert_eq!(seen.path, "/authorization/v1/access-token/b2b2c");
    assert!(!header(&seen, "X-SIGNATURE").is_empty());

    set(
        200,
        json!({ "responseCode": "2006300", "referenceNo": "R-1" }),
    );
    let reference = wallet.hold("DWH-1", 110_000, "cust-1").await.unwrap();
    assert_eq!(reference, "R-1");
    let seen = last();
    assert_eq!(seen.path, "/dw/b2b2c/v1.0/auth/payment");
    assert_eq!(header(&seen, "Authorization"), "Bearer tok-1");
    assert_eq!(header(&seen, "Authorization-Customer"), "Bearer cust-1");
    let body: Value = serde_json::from_slice(&seen.body).unwrap();
    assert_eq!(body["amount"], "110000.00");
    assert_eq!(body["merchantId"], CLIENT_ID);

    let capture = WalletHoldCommand {
        external_ref: "DWC-1".to_owned(),
        hold_ref: "DWH-1".to_owned(),
        hold_reference_no: "R-1".to_owned(),
        amount_rp: 25_000,
        title: "Pesanan".to_owned(),
    };
    wallet.capture(capture.clone(), "cust-1").await.unwrap();
    let body: Value = serde_json::from_slice(&last().body).unwrap();
    assert_eq!(body["captureAmount"], "25000.00");
    assert_eq!(body["originalPartnerReferenceNo"], "DWH-1");
    assert_eq!(body["originalReferenceNo"], "R-1");
    assert_eq!(body["partnerCaptureNo"], "DWC-1");
    assert_eq!(body["lastCapture"], true);

    set(504, json!({ "responseCode": "5046500" }));
    assert!(matches!(
        wallet.capture(capture, "cust-1").await,
        Err(WalletError::Unsure(_))
    ));

    for (status, reply, expected) in [
        (
            200,
            json!({ "responseCode": "2005500", "latestTransactionStatus": "00" }),
            WalletOpStatus::Done { reference_no: None },
        ),
        (
            200,
            json!({ "responseCode": "2005500", "latestTransactionStatus": "03" }),
            WalletOpStatus::Unknown,
        ),
        (
            200,
            json!({ "responseCode": "2005500", "latestTransactionStatus": "06" }),
            WalletOpStatus::Failed,
        ),
        (
            404,
            json!({ "responseCode": "4045501" }),
            WalletOpStatus::NotFound,
        ),
        (500, json!({}), WalletOpStatus::Unknown),
    ] {
        set(status, reply);
        assert_eq!(wallet.status("DWC-1", WalletOp::Capture).await, expected);
    }
    let body: Value = serde_json::from_slice(&last().body).unwrap();
    assert_eq!(body["serviceCode"], "65");

    set(
        200,
        json!({ "responseCode": "2001100",
                "accountInfo": [{ "amount": { "value": "250000.00", "currency": "IDR" } }] }),
    );
    assert_eq!(wallet.balance("cust-1").await.unwrap(), 250_000);
}
