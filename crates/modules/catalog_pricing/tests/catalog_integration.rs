#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use catalog_pricing::{CatalogService, router};
use identity::JwtKeys;
use serde_json::{Value, json};
use shared::AppConfig;
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

async fn setup_app() -> (axum::Router, PgPool, JwtKeys) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib ada");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();

    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let svc = Arc::new(CatalogService { pool: pool.clone() });
    (
        axum::Router::new().nest("/v1", router(svc, jwt.clone())),
        pool,
        jwt,
    )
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
async fn catalog_services_categories_and_wilayah_search_work() {
    let (app, _, _) = setup_app().await;

    let (st_s, services) = call_json(&app, Method::GET, "/v1/catalog/services", None, None).await;
    assert_eq!(st_s, StatusCode::OK);
    assert!(services.as_array().unwrap().len() >= 2);

    let (st_c, cats) = call_json(&app, Method::GET, "/v1/catalog/categories", None, None).await;
    assert_eq!(st_c, StatusCode::OK);
    assert!(!cats.as_array().unwrap().is_empty());

    let (st_w, wilayah) = call_json(
        &app,
        Method::GET,
        "/v1/catalog/wilayah?q=Kec.%20Kebayoran%20Baru",
        None,
        None,
    )
    .await;
    assert_eq!(st_w, StatusCode::OK);
    assert_eq!(wilayah[0]["bps_code"], "3171010");
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn quote_calculates_multi_item_and_enforces_zero_loss_promo() {
    let (app, pool, _) = setup_app().await;

    // 1. Multi-item quote: 1x 0.5-1pk (100rb) + 1x 1.5-2pk (125rb) = subtotal 225rb, app_fee 22.5rb -> 247.5rb
    let (st, q) = call_json(
        &app,
        Method::POST,
        "/v1/customer/quote",
        None,
        Some(json!({
            "service_code": "cuci-ac-split",
            "items": [
                { "variant_code": "0.5-1pk", "units": 1 },
                { "variant_code": "1.5-2pk", "units": 1 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q["subtotal_rp"], 225_000);
    assert_eq!(q["app_fee_rp"], 22_500);
    assert_eq!(q["partner_commission_rp"], 18_000);
    assert_eq!(q["mitra_share_rp"], 207_000);
    assert_eq!(q["locked_total_rp"], 247_500);

    // 2. Promo Zero-Loss Guardrail check (insert temporary promo di transaksi test)
    let promo_code = format!("RUGI{}", &Uuid::new_v4().to_string()[..6]).to_uppercase();
    sqlx::query(
        "INSERT INTO catalog_pricing.promos
            (code, kind, value, max_discount_rp, monthly_budget_rp, min_net_margin_rp, max_discount_per_phone_monthly_rp)
         VALUES ($1, 'FIXED_RP', 25000, 25000, 500000, 5000, 50000)",
    )
    .bind(&promo_code)
    .execute(&pool)
    .await
    .unwrap();

    // Pada 1 unit 100rb: app_fee 10rb + komisi 8rb - garansi 1rb = net margin 17rb.
    // Diskon 25rb akan membuat margin negatif -> ditolak 409 Conflict!
    let (st_bad_promo, _) = call_json(
        &app,
        Method::POST,
        "/v1/customer/quote",
        None,
        Some(json!({
            "service_code": "cuci-ac-split",
            "variant_code": "0.5-1pk",
            "units": 1,
            "promo_code": promo_code
        })),
    )
    .await;
    assert_eq!(st_bad_promo, StatusCode::CONFLICT);
}
