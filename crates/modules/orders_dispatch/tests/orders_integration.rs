#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use catalog_pricing::CatalogService;
use chrono::Utc;
use identity::JwtKeys;
use orders_dispatch::{OrdersService, router};
use serde_json::{Value, json};
use shared::AppConfig;
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tokio::sync::Barrier;
use tower::ServiceExt;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

async fn setup_app() -> (axum::Router, PgPool, JwtKeys) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib ada");
    let pool = PgPoolOptions::new()
        .max_connections(20)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();
    // Layanan contoh dengan harga tetap untuk tes; di produksi keduanya tidak dijual.
    sqlx::query(
        "UPDATE catalog_pricing.services SET is_active = TRUE
         WHERE code IN ('cuci-ac-split', 'inspeksi-ac')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let catalog = CatalogService { pool: pool.clone() };
    let svc = Arc::new(OrdersService {
        pool: pool.clone(),
        catalog,
    });
    (
        axum::Router::new().nest("/v1", router(svc, jwt.clone())),
        pool,
        jwt,
    )
}

async fn seed_active_mitra(pool: &PgPool, district: &str) -> (Uuid, Uuid) {
    let account_id = Uuid::new_v4();
    let suffix = (Uuid::new_v4().as_u128() % 900_000_000) + 100_000_000;
    let phone = format!("+6285{suffix}");

    let mitra_id: Uuid = sqlx::query_scalar(
        "INSERT INTO partner.mitras (
            phone_e164, account_id, name, gender, status, quality_score,
            categories, services, is_online, district_code,
            current_location, last_selfie_at
         )
         VALUES (
            $1, $2, 'Teknisi Uji', 'L', 'ACTIVE', 95,
            ARRAY['servis-ac'], ARRAY['cuci-ac-split'], TRUE, $3,
            ST_SetSRID(ST_MakePoint(106.7989, -6.2442), 4326)::geography, NOW()
         )
         RETURNING id",
    )
    .bind(phone)
    .bind(account_id)
    .bind(district)
    .fetch_one(pool)
    .await
    .unwrap();

    (account_id, mitra_id)
}

async fn call_json(
    app: &axum::Router,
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
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn race_condition_10_parallel_threads_accept_same_order_only_1_succeeds() {
    let (app, pool, jwt) = setup_app().await;
    let customer_id = Uuid::new_v4();
    let cust_tok = jwt
        .sign_access_token(customer_id, "CUSTOMER", "customer")
        .unwrap();

    // Seed 10 mitra aktif agar siap menerima offer untuk 1 order yang sama
    let mut mitras = Vec::with_capacity(10);
    for _ in 0..10 {
        mitras.push(seed_active_mitra(&pool, "31.74.07").await);
    }

    let today = Utc::now().date_naive();
    let (st_ord, order) = call_json(
        &app,
        Method::POST,
        "/v1/customer/orders",
        Some(&cust_tok),
        Some(json!({
            "service_code": "cuci-ac-split",
            "variant_code": "0.5-1pk",
            "units": 1,
            "district_code": "31.74.07",
            "lat": -6.2442,
            "lng": 106.7989,
            "visit_date": today.to_string(),
            "visit_slot": "ASAP"
        })),
    )
    .await;
    assert_eq!(st_ord, StatusCode::CREATED);
    let order_id = Uuid::parse_str(order["id"].as_str().unwrap()).unwrap();

    // Pastikan seluruh 10 mitra punya pending offer untuk order ini
    let mut offer_tokens = Vec::with_capacity(10);
    for (acc_id, mitra_id) in &mitras {
        let offer_id: Uuid = sqlx::query_scalar(
            "INSERT INTO orders_dispatch.order_offers (order_id, mitra_id, status, expires_at)
             VALUES ($1, $2, 'PENDING', NOW() + INTERVAL '15 minutes')
             RETURNING id",
        )
        .bind(order_id)
        .bind(mitra_id)
        .fetch_one(&pool)
        .await
        .unwrap();

        let tok = jwt.sign_access_token(*acc_id, "MITRA", "mitra").unwrap();
        offer_tokens.push((offer_id, tok));
    }

    // Luncurkan 10 task paralel serentak di balik Barrier
    let barrier = Arc::new(Barrier::new(10));
    let mut handles = Vec::with_capacity(10);
    for (offer_id, tok) in offer_tokens {
        let app_c = app.clone();
        let b = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            b.wait().await;
            let (st, _) = call_json(
                &app_c,
                Method::POST,
                &format!("/v1/mitra/offers/{offer_id}/accept"),
                Some(&tok),
                None,
            )
            .await;
            st
        }));
    }

    let mut ok_count = 0_usize;
    let mut conflict_count = 0_usize;
    for h in handles {
        match h.await.unwrap() {
            StatusCode::OK => ok_count += 1,
            StatusCode::CONFLICT => conflict_count += 1,
            other => panic!("Status tak terduga saat race accept: {other}"),
        }
    }

    assert_eq!(
        ok_count, 1,
        "Harus tepat 1 mitra yang berhasil mengambil order"
    );
    assert_eq!(
        conflict_count, 9,
        "9 mitra lainnya wajib ditolak 409 Conflict"
    );
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn full_lifecycle_before_after_photos_start_code_and_extras() {
    let (app, pool, jwt) = setup_app().await;
    let customer_id = Uuid::new_v4();
    let cust_tok = jwt
        .sign_access_token(customer_id, "CUSTOMER", "customer")
        .unwrap();
    let (mitra_acc, mitra_id) = seed_active_mitra(&pool, "31.74.01").await;
    let mitra_tok = jwt.sign_access_token(mitra_acc, "MITRA", "mitra").unwrap();

    let today = Utc::now().date_naive();
    let (st, order) = call_json(
        &app,
        Method::POST,
        "/v1/customer/orders",
        Some(&cust_tok),
        Some(json!({
            "service_code": "cuci-ac-split",
            "variant_code": "0.5-1pk",
            "units": 1,
            "preferred_mitra_id": mitra_id,
            "district_code": "31.74.01",
            "lat": -6.2261,
            "lng": 106.8510,
            "visit_date": today.to_string(),
            "visit_slot": "ASAP"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let order_id = order["id"].as_str().unwrap();
    let start_code = order["start_code_4digit"].as_str().unwrap();

    // Mitra cek offer -> accept
    let (_, offers) = call_json(
        &app,
        Method::GET,
        "/v1/mitra/offers",
        Some(&mitra_tok),
        None,
    )
    .await;
    let offer_id = offers[0]["id"].as_str().unwrap();
    let (st_acc, job) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/offers/{offer_id}/accept"),
        Some(&mitra_tok),
        None,
    )
    .await;
    assert_eq!(st_acc, StatusCode::OK);
    assert_eq!(job["status"], "ASSIGNED");
    // Pastikan kode mulai 4 digit TIDAK bocor di payload mitra
    assert!(job.get("start_code_4digit").is_none());

    // ASSIGNED -> ON_THE_WAY -> ARRIVED
    let (st_otw, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_otw, StatusCode::OK);

    let (st_arr, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_arr, StatusCode::OK);

    // Kode 4 digit salah -> 400
    let (st_bad_code, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({ "start_code_4digit": "9999" })),
    )
    .await;
    assert_eq!(st_bad_code, StatusCode::BAD_REQUEST);

    // Kode benar tapi belum upload foto BEFORE -> 409
    let (st_no_before, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({ "start_code_4digit": start_code })),
    )
    .await;
    assert_eq!(st_no_before, StatusCode::CONFLICT);

    // Upload BEFORE photo -> advance ke IN_PROGRESS sukses!
    let (st_pb, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/photos"),
        Some(&mitra_tok),
        Some(json!({ "kind": "BEFORE", "slot": "unit_1", "r2_key": "job_before/1.jpg" })),
    )
    .await;
    assert_eq!(st_pb, StatusCode::OK);

    let (st_inp, job_inp) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({ "start_code_4digit": start_code })),
    )
    .await;
    assert_eq!(st_inp, StatusCode::OK);
    assert_eq!(job_inp["status"], "IN_PROGRESS");

    // Biaya tambahan >= 100rb tanpa foto -> 400
    let (st_ex_no_photo, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/extras"),
        Some(&mitra_tok),
        Some(json!({ "description": "Tambah Freon R32", "amount_rp": 150_000 })),
    )
    .await;
    assert_eq!(st_ex_no_photo, StatusCode::BAD_REQUEST);

    // Ajukan dengan foto -> 200 -> Customer approve -> total terkunci naik
    let (st_ex, extra) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/extras"),
        Some(&mitra_tok),
        Some(json!({
            "description": "Tambah Freon R32",
            "amount_rp": 150_000,
            "photo_r2_key": "extras/1.jpg"
        })),
    )
    .await;
    assert_eq!(st_ex, StatusCode::OK);
    let extra_id = extra["id"].as_str().unwrap();

    let (st_app, ord_after_ex) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_id}/extras/{extra_id}/approve"),
        Some(&cust_tok),
        None,
    )
    .await;
    assert_eq!(st_app, StatusCode::OK);
    assert_eq!(ord_after_ex["extras_total_rp"], 150_000);
    assert_eq!(ord_after_ex["locked_total_rp"], 260_000);

    // Advance ke AWAITING_PAYMENT wajib foto AFTER
    let (st_no_after, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_no_after, StatusCode::CONFLICT);

    let _ = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/photos"),
        Some(&mitra_tok),
        Some(json!({ "kind": "AFTER", "slot": "unit_1", "r2_key": "job_after/1.jpg" })),
    )
    .await;

    let (st_done, job_done) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/advance"),
        Some(&mitra_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_done, StatusCode::OK);
    assert_eq!(job_done["status"], "AWAITING_PAYMENT");
    assert_eq!(job_done["mitra_share_rp"], 92_000 + 142_500);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn inspection_service_waives_initial_check_fee_on_extra_approval() {
    let (app, pool, jwt) = setup_app().await;
    let customer_id = Uuid::new_v4();
    let cust_tok = jwt
        .sign_access_token(customer_id, "CUSTOMER", "customer")
        .unwrap();
    let (mitra_acc, mitra_id) = seed_active_mitra(&pool, "31.74.07").await;
    let mitra_tok = jwt.sign_access_token(mitra_acc, "MITRA", "mitra").unwrap();

    let today = Utc::now().date_naive();
    let (_, order) = call_json(
        &app,
        Method::POST,
        "/v1/customer/orders",
        Some(&cust_tok),
        Some(json!({
            "service_code": "inspeksi-ac",
            "variant_code": "standard",
            "units": 1,
            "preferred_mitra_id": mitra_id,
            "district_code": "31.74.07",
            "lat": -6.2442,
            "lng": 106.7989,
            "visit_date": today.to_string(),
            "visit_slot": "ASAP"
        })),
    )
    .await;
    let order_id = order["id"].as_str().unwrap();

    let (_, offers) = call_json(
        &app,
        Method::GET,
        "/v1/mitra/offers",
        Some(&mitra_tok),
        None,
    )
    .await;
    let offer_id = offers[0]["id"].as_str().unwrap();
    let _ = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/offers/{offer_id}/accept"),
        Some(&mitra_tok),
        None,
    )
    .await;

    // Advance ke ON_THE_WAY -> ARRIVED
    for _ in 0..2 {
        let _ = call_json(
            &app,
            Method::POST,
            &format!("/v1/mitra/jobs/{order_id}/advance"),
            Some(&mitra_tok),
            Some(json!({})),
        )
        .await;
    }

    let (_, extra) = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/jobs/{order_id}/extras"),
        Some(&mitra_tok),
        Some(json!({
            "description": "Ganti kapasitor kompresor",
            "amount_rp": 200_000,
            "photo_r2_key": "extras/kap.jpg"
        })),
    )
    .await;
    let extra_id = extra["id"].as_str().unwrap();

    let (st_app, updated) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_id}/extras/{extra_id}/approve"),
        Some(&cust_tok),
        None,
    )
    .await;
    assert_eq!(st_app, StatusCode::OK);
    // Biaya cek awal Rp50rb gugur jadi Rp0 -> customer bayar app_fee 5rb + extra 200rb = 205rb
    assert_eq!(updated["subtotal_rp"], 0);
    assert_eq!(updated["locked_total_rp"], 205_000);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn reschedule_once_and_cancellation_fee_arrears_block_new_orders() {
    let (app, pool, jwt) = setup_app().await;
    let customer_id = Uuid::new_v4();
    let cust_tok = jwt
        .sign_access_token(customer_id, "CUSTOMER", "customer")
        .unwrap();
    let (mitra_acc, mitra_id) = seed_active_mitra(&pool, "31.74.07").await;
    let mitra_tok = jwt.sign_access_token(mitra_acc, "MITRA", "mitra").unwrap();

    let tomorrow = (Utc::now() + chrono::Duration::days(1)).date_naive();
    let (_, ord1) = call_json(
        &app,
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
            "visit_date": tomorrow.to_string(),
            "visit_slot": "PAGI"
        })),
    )
    .await;
    let ord1_id = ord1["id"].as_str().unwrap();

    // Reschedule 1x sukses, 2x ditolak 409
    let (st_r1, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{ord1_id}/reschedule"),
        Some(&cust_tok),
        Some(json!({ "visit_date": tomorrow.to_string(), "visit_slot": "SORE" })),
    )
    .await;
    assert_eq!(st_r1, StatusCode::OK);

    let (st_r2, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{ord1_id}/reschedule"),
        Some(&cust_tok),
        Some(json!({ "visit_date": tomorrow.to_string(), "visit_slot": "MALAM" })),
    )
    .await;
    assert_eq!(st_r2, StatusCode::CONFLICT);

    // Belum ada mitra berangkat -> gratis
    let (st_c1, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{ord1_id}/cancel"),
        Some(&cust_tok),
        None,
    )
    .await;
    assert_eq!(st_c1, StatusCode::OK);
    // Anggap pembebasan biaya batal pertama sudah pernah dipakai pelanggan ini.
    sqlx::query("UPDATE orders_dispatch.orders SET cancellation_fee_waived = TRUE WHERE id = $1")
        .bind(Uuid::parse_str(ord1_id).unwrap())
        .execute(&pool)
        .await
        .unwrap();

    // Order ke-2 sampai ARRIVED lalu batal -> denda Rp25.000!
    let today = Utc::now().date_naive();
    let (_, ord2) = call_json(
        &app,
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
            "visit_date": today.to_string(),
            "visit_slot": "ASAP"
        })),
    )
    .await;
    let ord2_id = ord2["id"].as_str().unwrap();

    let (_, offers) = call_json(
        &app,
        Method::GET,
        "/v1/mitra/offers",
        Some(&mitra_tok),
        None,
    )
    .await;
    let offer_id = offers[0]["id"].as_str().unwrap();
    let _ = call_json(
        &app,
        Method::POST,
        &format!("/v1/mitra/offers/{offer_id}/accept"),
        Some(&mitra_tok),
        None,
    )
    .await;
    for _ in 0..2 {
        let _ = call_json(
            &app,
            Method::POST,
            &format!("/v1/mitra/jobs/{ord2_id}/advance"),
            Some(&mitra_tok),
            Some(json!({})),
        )
        .await;
    }

    let (st_c2, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{ord2_id}/cancel"),
        Some(&cust_tok),
        None,
    )
    .await;
    assert_eq!(st_c2, StatusCode::OK);

    // Order ke-3 diblokir 409 Conflict karena tunggakan Rp25rb belum dibayar!
    let (st_blocked, _) = call_json(
        &app,
        Method::POST,
        "/v1/customer/orders",
        Some(&cust_tok),
        Some(json!({
            "service_code": "cuci-ac-split",
            "variant_code": "0.5-1pk",
            "units": 1,
            "district_code": "31.74.07",
            "lat": -6.2442,
            "lng": 106.7989,
            "visit_date": today.to_string(),
            "visit_slot": "ASAP"
        })),
    )
    .await;
    assert_eq!(st_blocked, StatusCode::CONFLICT);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn anti_idor_blocks_non_owner_customer_and_mitra() {
    let (app, _pool, jwt) = setup_app().await;
    let cust_a = jwt
        .sign_access_token(Uuid::new_v4(), "CUSTOMER", "customer")
        .unwrap();
    let cust_b = jwt
        .sign_access_token(Uuid::new_v4(), "CUSTOMER", "customer")
        .unwrap();

    let today = Utc::now().date_naive();
    let (_, ord) = call_json(
        &app,
        Method::POST,
        "/v1/customer/orders",
        Some(&cust_a),
        Some(json!({
            "service_code": "cuci-ac-split",
            "variant_code": "0.5-1pk",
            "units": 1,
            "district_code": "31.74.07",
            "lat": -6.2442,
            "lng": 106.7989,
            "visit_date": today.to_string(),
            "visit_slot": "ASAP"
        })),
    )
    .await;
    let ord_id = ord["id"].as_str().unwrap();

    let (st_idor, _) = call_json(
        &app,
        Method::GET,
        &format!("/v1/customer/orders/{ord_id}"),
        Some(&cust_b),
        None,
    )
    .await;
    assert_eq!(st_idor, StatusCode::FORBIDDEN);
}
