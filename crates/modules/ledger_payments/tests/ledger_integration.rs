#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use adapters::{
    LocalSimulatorPaymentProvider, build_snap_symmetric_string_to_sign, sign_snap_hmac_sha512,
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
use shared::AppConfig;
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tokio::sync::Barrier;
use tower::ServiceExt;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");
const TEST_WEBHOOK_SECRET: &str = "mintol-test-doku-secret-2026";

async fn setup_app() -> (Router, PgPool, JwtKeys) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib tersedia");

    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();

    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let orders_svc = Arc::new(OrdersService {
        pool: pool.clone(),
        catalog: CatalogService { pool: pool.clone() },
    });
    let ledger_svc = Arc::new(LedgerService {
        pool: pool.clone(),
        payment: Arc::new(LocalSimulatorPaymentProvider {
            webhook_secret: TEST_WEBHOOK_SECRET.to_owned(),
        }),
    });

    let app = Router::new().nest(
        "/v1",
        router(ledger_svc, jwt.clone()).merge(orders_dispatch::router(orders_svc, jwt.clone())),
    );

    (app, pool, jwt)
}

async fn call_json(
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

async fn call_signed_webhook(app: &Router, payload: &Value) -> (StatusCode, Value) {
    let raw_bytes = serde_json::to_vec(payload).unwrap();
    let ts = Utc::now().to_rfc3339();
    let sts = build_snap_symmetric_string_to_sign("POST", "/v1/webhooks/doku", "", &raw_bytes, &ts);
    let sig = sign_snap_hmac_sha512(TEST_WEBHOOK_SECRET, &sts).unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/webhooks/doku")
        .header("content-type", "application/json")
        .header("X-TIMESTAMP", ts)
        .header("X-SIGNATURE", sig)
        .body(Body::from(raw_bytes))
        .unwrap();

    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (st, val)
}

async fn seed_mitra_with_bank(pool: &PgPool, cooldown_active: bool) -> (Uuid, Uuid) {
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
            ARRAY['ac_cleaning'], ARRAY['cuci-ac-split'], ARRAY[1,2,3,4,5,6,7], 0, 23, TRUE,
            '3171010', ST_SetSRID(ST_MakePoint(106.7989, -6.2442), 4326), NOW()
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

async fn seed_order_awaiting_payment(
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
            "district_code": "3171010",
            "lat": -6.2442,
            "lng": 106.7989,
            "visit_date": Utc::now().date_naive().to_string(),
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
    for body in [json!({}), json!({})] {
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

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn doku_webhook_3x_parallel_idempotent_append_only_tip_payout_and_reconcile() {
    let (app, pool, jwt) = setup_app().await;
    let (mitra_acc, mitra_id) = seed_mitra_with_bank(&pool, false).await;
    let (mitra_cd_acc, mitra_cd_id) = seed_mitra_with_bank(&pool, true).await;

    let (order_id, _cust_id, cust_tok, locked_total_rp) =
        seed_order_awaiting_payment(&app, &pool, &jwt, mitra_acc, mitra_id).await;

    // Seed juga order untuk mitra cooldown agar saldo > 50k dan bisa diuji penahanan 24 jam
    let (order_cd_id, _, cust_cd_tok, locked_cd_rp) =
        seed_order_awaiting_payment(&app, &pool, &jwt, mitra_cd_acc, mitra_cd_id).await;

    // 1. Checkout QRIS default
    let (st_pay, inv) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_id}/pay"),
        Some(&cust_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_pay, StatusCode::CREATED);
    assert_eq!(inv["method"], "QRIS");
    let external_ref = inv["external_ref"].as_str().unwrap().to_owned();
    let inv_id = Uuid::parse_str(inv["id"].as_str().unwrap()).unwrap();

    // 2. Signature palsu wajib ditolak 401 Unauthorized
    let bad_wh = Request::builder()
        .method(Method::POST)
        .uri("/v1/webhooks/doku")
        .header("content-type", "application/json")
        .header("X-TIMESTAMP", Utc::now().to_rfc3339())
        .header("X-SIGNATURE", "tampered-signature")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "external_ref": external_ref,
                "paid_amount_rp": locked_total_rp,
                "status": "SUCCESS"
            }))
            .unwrap(),
        ))
        .unwrap();
    let bad_res = app.clone().oneshot(bad_wh).await.unwrap();
    assert_eq!(bad_res.status(), StatusCode::UNAUTHORIZED);

    // 3. Luncurkan 3x webhook duplikat secara PARALEL tepat di Barrier
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::with_capacity(3);
    let wh_payload = json!({
        "external_ref": external_ref,
        "paid_amount_rp": locked_total_rp,
        "status": "SUCCESS"
    });

    for _ in 0..3 {
        let app_c = app.clone();
        let b = Arc::clone(&barrier);
        let p = wh_payload.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            call_signed_webhook(&app_c, &p).await
        }));
    }

    let mut fresh_count = 0_usize;
    for h in handles {
        let (st, res) = h.await.unwrap();
        assert_eq!(st, StatusCode::OK);
        if res["already_processed"] == false {
            fresh_count += 1;
        }
    }
    assert_eq!(fresh_count, 1, "Tepat 1 webhook memproses mutasi ledger");

    let journal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ledger_payments.ledger_journals WHERE reference_id = $1",
    )
    .bind(inv_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(journal_count, 1);

    // Pastikan trigger append-only memblokir UPDATE / DELETE di ledger_entries
    let entry_id: Uuid =
        sqlx::query_scalar("SELECT id FROM ledger_payments.ledger_entries LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    let mutate_res =
        sqlx::query("UPDATE ledger_payments.ledger_entries SET debit_rp = 999 WHERE id = $1")
            .bind(entry_id)
            .execute(&pool)
            .await;
    assert!(
        mutate_res.is_err(),
        "Trigger DB wajib memblokir UPDATE pada ledger_entries"
    );

    // 4. Tip Rp25.000 sukarela 100% masuk dompet mitra
    let (st_tip, tip_inv) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_id}/tip"),
        Some(&cust_tok),
        Some(json!({ "amount_rp": 25_000 })),
    )
    .await;
    assert_eq!(st_tip, StatusCode::CREATED);
    let (st_tip_wh, _) = call_signed_webhook(
        &app,
        &json!({
            "external_ref": tip_inv["external_ref"],
            "paid_amount_rp": 25_000,
            "status": "SUCCESS"
        }),
    )
    .await;
    assert_eq!(st_tip_wh, StatusCode::OK);

    // Bayar juga order milik mitra cooldown
    let (st_p_cd, inv_cd) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_cd_id}/pay"),
        Some(&cust_cd_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_p_cd, StatusCode::CREATED);
    let (st_wh_cd, _) = call_signed_webhook(
        &app,
        &json!({
            "external_ref": inv_cd["external_ref"],
            "paid_amount_rp": locked_cd_rp,
            "status": "SUCCESS"
        }),
    )
    .await;
    assert_eq!(st_wh_cd, StatusCode::OK);

    // Cek wallet mitra sehat: 92.000 (share cuci ac 100k) + 25.000 (tip) = 117.000
    let mitra_tok = jwt.sign_access_token(mitra_acc, "MITRA", "mitra").unwrap();
    let (st_w, wallet) = call_json(
        &app,
        Method::GET,
        "/v1/mitra/wallet",
        Some(&mitra_tok),
        None,
    )
    .await;
    assert_eq!(st_w, StatusCode::OK);
    assert_eq!(wallet["available_balance_rp"], 117_000);
    assert_eq!(wallet["payout_cooldown_active"], false);

    // 5. Batch payout BI-Fast oleh Admin: mitra_cd wajib di-skip karena cooldown 24 jam!
    let admin_tok = jwt
        .sign_access_token(Uuid::new_v4(), "ADMIN", "admin")
        .unwrap();
    let today = Utc::now().date_naive();
    let (st_batch, batch) = call_json(
        &app,
        Method::POST,
        "/v1/admin/payout-batches",
        Some(&admin_tok),
        Some(json!({
            "period_start": today.to_string(),
            "period_end": today.to_string(),
            "min_payout_rp": 50_000
        })),
    )
    .await;
    assert_eq!(st_batch, StatusCode::CREATED);
    let batch_id = batch["id"].as_str().unwrap();
    let items = batch["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|it| it["mitra_id"] == mitra_id.to_string())
    );
    assert!(
        !items
            .iter()
            .any(|it| it["mitra_id"] == mitra_cd_id.to_string())
    );

    let (st_proc, proc_res) = call_json(
        &app,
        Method::POST,
        &format!("/v1/admin/payout-batches/{batch_id}/process"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_proc, StatusCode::OK);
    assert_eq!(proc_res["status"], "COMPLETED");

    // Saldo mitra sehat berkurang jadi Rp0 setelah payout
    let (st_w2, wallet2) = call_json(
        &app,
        Method::GET,
        "/v1/mitra/wallet",
        Some(&mitra_tok),
        None,
    )
    .await;
    assert_eq!(st_w2, StatusCode::OK);
    assert_eq!(wallet2["available_balance_rp"], 0);

    // 6. Rekonsiliasi harian wajib sehat (`unbalanced_journals == 0` dan `clearing_discrepancy_rp == 0`)
    let (st_rec, rec) = call_json(
        &app,
        Method::GET,
        "/v1/admin/reconciliation",
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_rec, StatusCode::OK);
    assert_eq!(rec["unbalanced_journals"], 0);
    assert_eq!(rec["clearing_discrepancy_rp"], 0);
    assert_eq!(rec["healthy"], true);
}
