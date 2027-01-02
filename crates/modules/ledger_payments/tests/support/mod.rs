#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::sync::Arc;

use adapters::{
    LocalSimulatorPaymentProvider, PaymentProvider, SIMULATOR_CLIENT_ID, sign_non_snap,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use catalog_pricing::CatalogService;
use chrono::{Duration, Utc};
use identity::JwtKeys;
use ledger_payments::{LedgerService, router};
use orders_dispatch::OrdersService;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

pub const TEST_WEBHOOK_SECRET: &str = "mintol-test-doku-secret-2026";

pub fn today_wib() -> String {
    (Utc::now() + Duration::hours(7)).date_naive().to_string()
}

pub fn finance_token(jwt: &JwtKeys) -> String {
    jwt.sign_access_token(Uuid::new_v4(), "FINANCE", "admin")
        .unwrap()
}

/// Aplikasi uji di atas database milik tes itu sendiri dengan penyedia pembayaran pilihan.
pub fn build_app(
    pool: &PgPool,
    payment: Arc<dyn PaymentProvider>,
) -> (Router, LedgerService, JwtKeys) {
    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let orders = Arc::new(OrdersService {
        pool: pool.clone(),
        catalog: CatalogService { pool: pool.clone() },
    });
    let ledger = LedgerService {
        pool: pool.clone(),
        payment,
    };
    let app = Router::new().nest(
        "/v1",
        router(Arc::new(ledger.clone()), jwt.clone())
            .merge(orders_dispatch::router(orders, jwt.clone())),
    );
    (app, ledger, jwt)
}

pub fn simulator() -> LocalSimulatorPaymentProvider {
    LocalSimulatorPaymentProvider {
        webhook_secret: TEST_WEBHOOK_SECRET.to_owned(),
    }
}

pub async fn call_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = if let Some(b) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };

    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (st, val)
}

pub async fn send_webhook(
    app: &Router,
    external_ref: &str,
    amount_rp: i64,
    status: &str,
) -> (StatusCode, Value) {
    let raw_bytes = serde_json::to_vec(&json!({
        "service": { "id": "QRIS" },
        "order": { "invoice_number": external_ref, "amount": amount_rp },
        "transaction": { "status": status },
    }))
    .unwrap();
    let ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let request_id = Uuid::new_v4().to_string();
    let signature = sign_non_snap(
        SIMULATOR_CLIENT_ID,
        TEST_WEBHOOK_SECRET,
        &request_id,
        &ts,
        "/v1/webhooks/doku",
        Some(&raw_bytes),
    )
    .unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/webhooks/doku")
        .header("content-type", "application/json")
        .header("Client-Id", SIMULATOR_CLIENT_ID)
        .header("Request-Id", request_id)
        .header("Request-Timestamp", ts)
        .header("Signature", signature)
        .body(Body::from(raw_bytes))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (
        st,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
    )
}

pub async fn seed_mitra_with_bank(pool: &PgPool, cooldown_active: bool) -> (Uuid, Uuid) {
    // Layanan contoh dengan harga tetap untuk tes; di produksi keduanya tidak dijual.
    sqlx::query(
        "UPDATE catalog_pricing.services SET is_active = TRUE
         WHERE code IN ('cuci-ac-split', 'inspeksi-ac')",
    )
    .execute(pool)
    .await
    .unwrap();
    let acc_id = Uuid::new_v4();
    let mitra_id = Uuid::new_v4();
    let suffix = mitra_id.as_u128() % 900_000_000;
    let phone = format!("+6283{suffix:09}");

    sqlx::query(
        "INSERT INTO partner.mitras (
            id, phone_e164, account_id, name, gender, status, quality_score,
            categories, services, work_days, work_start, work_end, is_online,
            district_code, current_location, last_selfie_at
         ) VALUES (
            $1, $2, $3, 'Mitra Ledger', 'L', 'ACTIVE', 100,
            ARRAY['servis-ac'], '{}', ARRAY[1,2,3,4,5,6,7], 0, 23, TRUE,
            '31.74.07', ST_SetSRID(ST_MakePoint(106.7989, -6.2442), 4326), NOW()
         )",
    )
    .bind(mitra_id)
    .bind(phone)
    .bind(acc_id)
    .execute(pool)
    .await
    .unwrap();

    let cooldown_until = if cooldown_active {
        Utc::now() + Duration::hours(23)
    } else {
        Utc::now() - Duration::hours(2)
    };

    sqlx::query(
        "INSERT INTO partner.mitra_bank_accounts (
            mitra_id, bank_code, account_number, holder_name, status, is_active, payout_cooldown_until
         ) VALUES ($1, 'BCA', '1234567890', 'Mitra Ledger', 'VERIFIED', TRUE, $2)",
    )
    .bind(mitra_id)
    .bind(cooldown_until)
    .execute(pool)
    .await
    .unwrap();

    (acc_id, mitra_id)
}

pub async fn seed_order_awaiting_payment(
    app: &Router,
    pool: &PgPool,
    jwt: &JwtKeys,
    mitra_acc: Uuid,
    mitra_id: Uuid,
) -> (Uuid, Uuid, String, i64) {
    let customer_id = Uuid::new_v4();
    let cust_tok = jwt
        .sign_access_token(customer_id, "CUSTOMER", "customer")
        .unwrap();
    let mitra_tok = jwt.sign_access_token(mitra_acc, "MITRA", "mitra").unwrap();

    let (st_ord, ord) = call_json(
        app,
        Method::POST,
        "/v1/customer/orders",
        Some(&cust_tok),
        Some(json!({
            "service_code": "cuci-ac-split",
            "variant_code": "0.5-1pk",
            "units": 1,
            "preferred_mitra_id": mitra_id,
            "district_code": "31.74.07",
            "lat": -6.2442,
            "lng": 106.7989,
            "visit_date": today_wib(),
            "visit_slot": "ASAP"
        })),
    )
    .await;
    assert_eq!(st_ord, StatusCode::CREATED);
    let order_id = Uuid::parse_str(ord["id"].as_str().unwrap()).unwrap();
    let locked_total_rp = ord["locked_total_rp"].as_i64().unwrap();
    let pin = ord["start_code_4digit"].as_str().unwrap().to_owned();

    let offer_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM orders_dispatch.order_offers WHERE order_id = $1 AND mitra_id = $2",
    )
    .bind(order_id)
    .bind(mitra_id)
    .fetch_one(pool)
    .await
    .unwrap();

    let (st_acc, _) = call_json(
        app,
        Method::POST,
        &format!("/v1/mitra/offers/{offer_id}/accept"),
        Some(&mitra_tok),
        None,
    )
    .await;
    assert_eq!(st_acc, StatusCode::OK);

    // ASSIGNED -> ON_THE_WAY -> ARRIVED -> BEFORE PHOTO -> IN_PROGRESS -> AFTER PHOTO -> AWAITING_PAYMENT
    for body in [json!({}), json!({ "lat": -6.2442, "lng": 106.7989 })] {
        let (st, _) = call_json(
            app,
            Method::POST,
            &format!("/v1/mitra/jobs/{order_id}/advance"),
            Some(&mitra_tok),
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let (st_p1, _) = call_json(
        app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/photos"),
        Some(&mitra_tok),
        Some(json!({ "kind": "BEFORE", "slot": "1", "r2_key": format!("jobs/{order_id}/b.jpg") })),
    )
    .await;
    assert_eq!(st_p1, StatusCode::OK);

    let (st_inprog, _) = call_json(
        app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({ "start_code_4digit": pin })),
    )
    .await;
    assert_eq!(st_inprog, StatusCode::OK);

    let (st_p2, _) = call_json(
        app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/photos"),
        Some(&mitra_tok),
        Some(json!({ "kind": "AFTER", "slot": "1", "r2_key": format!("jobs/{order_id}/a.jpg") })),
    )
    .await;
    assert_eq!(st_p2, StatusCode::OK);

    let (st_done, _) = call_json(
        app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_done, StatusCode::OK);

    (order_id, customer_id, cust_tok, locked_total_rp)
}
