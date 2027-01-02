#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use adapters::{LocalMockObjectStorage, ResilientAiProvider};
use async_trait::async_trait;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use chrono::Utc;
use identity::{JwtKeys, purge_expired_otps_and_sessions};
use orders_dispatch::{set_order_photo_ai_verdict, sweep_searching_orders};
use serde_json::{Value, json};
use shared::{AppConfig, AppResult};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tower::ServiceExt;
use trust_ops::{
    EventNotifier, StorageBuckets, TrustOpsService, WorkerDeps, process_next_outbox_event, router,
};
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

struct Silent;

#[async_trait]
impl EventNotifier for Silent {
    async fn notify(&self, _topic: &str, _payload: &Value) -> AppResult<()> {
        Ok(())
    }
}

async fn setup_worker() -> (Router, WorkerDeps, PgPool, JwtKeys) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib ada");
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();

    let storage = Arc::new(LocalMockObjectStorage);
    let ai = Arc::new(ResilientAiProvider::new(None));
    let svc = Arc::new(TrustOpsService {
        pool: pool.clone(),
        storage: Arc::clone(&storage) as Arc<dyn adapters::ObjectStorage>,
        ai: Arc::clone(&ai) as Arc<dyn adapters::AiVisionProvider>,
        buckets: StorageBuckets {
            kyc_bucket: "mintol-private-kyc".to_owned(),
            media_bucket: "mintol-job-media".to_owned(),
        },
    });
    let deps = WorkerDeps {
        pool: pool.clone(),
        ai,
        notifier: Arc::new(Silent),
        storage,
        media_bucket: "mintol-job-media".to_owned(),
    };
    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let app = Router::new().nest("/v1", router(svc, jwt.clone()));
    (app, deps, pool, jwt)
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn outbox_priority_queue_drains_critical_before_high_normal_low_and_checks_ai_proof() {
    let (_app, deps, pool, _jwt) = setup_worker().await;

    // Bersihkan sisa PENDING dari test lain agar urutan antrean deterministik
    sqlx::query("UPDATE trust_ops.outbox_events SET status = 'DONE' WHERE status IN ('PENDING', 'PROCESSING')")
        .execute(&pool)
        .await
        .unwrap();

    // Buat order & foto kerja agar topic AI_PROOF_CHECK memperbarui ai_verdict secara nyata
    let customer_id = Uuid::new_v4();
    let order_id = Uuid::new_v4();
    let order_code = format!("MNT-W{}", &order_id.to_string()[..6]);
    sqlx::query(
        "INSERT INTO orders_dispatch.orders (
            id, code, customer_id, service_code, variant_code, units, price_per_unit_rp,
            status, subtotal_rp, app_fee_rp, partner_commission_rp, promo_discount_rp,
            locked_total_rp, mitra_share_rp, start_code_4digit, district_code, location,
            visit_date, visit_slot, search_expires_at
         ) VALUES (
            $1, $2, $3, 'cuci-ac-split', '0.5-1pk', 1, 100000,
            'IN_PROGRESS', 100000, 10000, 8000, 0,
            110000, 92000, '1234', '31.74.07', ST_SetSRID(ST_MakePoint(106.7989, -6.2442), 4326)::geography,
            $4, 'ASAP', NOW() + INTERVAL '15 minutes'
         )",
    )
    .bind(order_id)
    .bind(order_code)
    .bind(customer_id)
    .bind(Utc::now().date_naive())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO orders_dispatch.order_photos (order_id, kind, slot, r2_key)
         VALUES ($1, 'AFTER', '1', 'after/proof.jpg')",
    )
    .bind(order_id)
    .execute(&pool)
    .await
    .unwrap();

    // Masukkan sengaja dari prioritas terendah ke tertinggi
    for (topic, priority, payload) in [
        ("TOPIC_LOW", "LOW", json!({})),
        ("TOPIC_NORMAL", "NORMAL", json!({})),
        ("TOPIC_HIGH", "HIGH", json!({})),
        (
            "AI_PROOF_CHECK",
            "CRITICAL",
            json!({ "order_id": order_id, "kind": "AFTER", "r2_key": "after/proof.jpg" }),
        ),
    ] {
        sqlx::query(
            "INSERT INTO trust_ops.outbox_events (topic, priority, payload_json, status)
             VALUES ($1, $2, $3, 'PENDING')",
        )
        .bind(topic)
        .bind(priority)
        .bind(payload)
        .execute(&pool)
        .await
        .unwrap();
    }

    let mut processed_order = Vec::new();
    while let Some(outcome) = process_next_outbox_event(&deps).await.unwrap() {
        if let Some(v) = outcome.ai_verdict {
            set_order_photo_ai_verdict(&pool, v.order_id, &v.kind, &v.verdict)
                .await
                .unwrap();
        }
        // Tes lain berbagi antrean yang sama; yang dinilai hanya urutan kiriman tes ini.
        if outcome.topic == "AI_PROOF_CHECK" || outcome.topic.starts_with("TOPIC_") {
            processed_order.push(outcome.topic);
        }
    }

    assert_eq!(
        processed_order,
        vec!["AI_PROOF_CHECK", "TOPIC_HIGH", "TOPIC_NORMAL", "TOPIC_LOW"]
    );

    let verdict: Option<String> = sqlx::query_scalar(
        "SELECT ai_verdict FROM orders_dispatch.order_photos WHERE order_id = $1 AND kind = 'AFTER'",
    )
    .bind(order_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(verdict.as_deref(), Some("PASS"));
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn customer_diagnosis_enforces_2_turns_and_sweeper_expires_stale_orders() {
    let (app, _deps, pool, jwt) = setup_worker().await;
    let customer_id = Uuid::new_v4();
    let tok = jwt
        .sign_access_token(customer_id, "CUSTOMER", "customer")
        .unwrap();

    // Turn 1
    let req1 = Request::builder()
        .method(Method::POST)
        .uri("/v1/customer/diagnosis")
        .header("authorization", format!("Bearer {tok}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({ "complaint": "AC ruang tamu bocor air" })).unwrap(),
        ))
        .unwrap();
    let res1 = app.clone().oneshot(req1).await.unwrap();
    assert_eq!(res1.status(), StatusCode::OK);
    let b1: Value =
        serde_json::from_slice(&to_bytes(res1.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(b1["recommended_service"], "inspeksi-ac");
    assert_eq!(b1["ai_turns"], 1);
    assert_eq!(b1["remaining_turns"], 1);
    let sid = b1["session_id"].as_str().unwrap();

    // Turn 2
    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/v1/customer/diagnosis")
        .header("authorization", format!("Bearer {tok}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "session_id": sid,
                "complaint": "Ya netes terus padahal rutin cuci"
            }))
            .unwrap(),
        ))
        .unwrap();
    let res2 = app.clone().oneshot(req2).await.unwrap();
    assert_eq!(res2.status(), StatusCode::OK);

    // Turn 3 wajib ditolak 409 Conflict (batas maksimal 2 giliran)
    let req3 = Request::builder()
        .method(Method::POST)
        .uri("/v1/customer/diagnosis")
        .header("authorization", format!("Bearer {tok}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "session_id": sid,
                "complaint": "Masih mau tanya lagi"
            }))
            .unwrap(),
        ))
        .unwrap();
    let res3 = app.oneshot(req3).await.unwrap();
    assert_eq!(res3.status(), StatusCode::CONFLICT);

    // Uji Order Search Expiry Sweeper + UU PDP retention job
    let stale_id = Uuid::new_v4();
    let stale_code = format!("MNT-S{}", &stale_id.to_string()[..6]);
    sqlx::query(
        "INSERT INTO orders_dispatch.orders (
            id, code, customer_id, service_code, variant_code, units, price_per_unit_rp,
            status, subtotal_rp, app_fee_rp, partner_commission_rp, promo_discount_rp,
            locked_total_rp, mitra_share_rp, start_code_4digit, district_code, location,
            visit_date, visit_slot, search_expires_at
         ) VALUES (
            $1, $2, $3, 'cuci-ac-split', '0.5-1pk', 1, 100000,
            'SEARCHING', 100000, 10000, 8000, 0,
            110000, 92000, '9999', '31.74.07', ST_SetSRID(ST_MakePoint(106.7989, -6.2442), 4326)::geography,
            $4, 'ASAP', NOW() - INTERVAL '5 minutes'
         )",
    )
    .bind(stale_id)
    .bind(stale_code)
    .bind(customer_id)
    .bind(Utc::now().date_naive())
    .execute(&pool)
    .await
    .unwrap();

    // Pencarian habis: pelanggan diminta memilih jam baru dulu, belum ditutup.
    let status = || async {
        sqlx::query_as::<_, (String, bool)>(
            "SELECT status, needs_slot_at IS NOT NULL FROM orders_dispatch.orders WHERE id = $1",
        )
        .bind(stale_id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    sweep_searching_orders(&pool).await.unwrap();
    assert_eq!(status().await, ("SEARCHING".to_owned(), true));

    // Tidak memilih dalam 24 jam: pesanan ditutup.
    sqlx::query("UPDATE orders_dispatch.orders SET search_expires_at = NOW() WHERE id = $1")
        .bind(stale_id)
        .execute(&pool)
        .await
        .unwrap();
    sweep_searching_orders(&pool).await.unwrap();
    assert_eq!(status().await, ("EXPIRED".to_owned(), true));

    let _ = purge_expired_otps_and_sessions(&pool).await.unwrap();
}
