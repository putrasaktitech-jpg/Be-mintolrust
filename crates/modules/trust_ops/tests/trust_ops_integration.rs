#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use adapters::{R2ObjectStorage, ResilientAiProvider};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use identity::JwtKeys;
use serde_json::{Value, json};
use shared::AppConfig;
use sqlx::{migrate::Migrator, postgres::PgPoolOptions};
use tower::ServiceExt;
use trust_ops::{StorageBuckets, TrustOpsService, router};
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

async fn setup_app() -> (axum::Router, JwtKeys) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib ada");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();

    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let svc = Arc::new(TrustOpsService {
        pool,
        storage: Arc::new(R2ObjectStorage::new(
            "https://test-account.r2.cloudflarestorage.com",
            "TEST_AK",
            "TEST_SK",
        )),
        ai: Arc::new(ResilientAiProvider::new(None)),
        buckets: StorageBuckets {
            kyc_bucket: "mintol-private-kyc".to_owned(),
            media_bucket: "mintol-job-media".to_owned(),
        },
    });

    (
        axum::Router::new().nest("/v1", router(svc, jwt.clone())),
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
async fn public_config_returns_v1_flags() {
    let (app, _) = setup_app().await;
    let (st, val) = call_json(&app, Method::GET, "/v1/config", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        val["configs"]["v1_feature_flags"]["v2_wallet_enabled"],
        false
    );
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn ktp_presign_confirm_and_anti_idor_signed_url() {
    let (app, jwt) = setup_app().await;
    let owner_id = Uuid::new_v4();
    let stranger_id = Uuid::new_v4();
    let admin_id = Uuid::new_v4();

    let owner_tok = jwt.sign_access_token(owner_id, "MITRA", "mitra").unwrap();
    let stranger_tok = jwt
        .sign_access_token(stranger_id, "CUSTOMER", "customer")
        .unwrap();
    let admin_tok = jwt
        .sign_access_token(admin_id, "OPS_MITRA", "admin")
        .unwrap();

    // 1. Reject oversized > 5 MB
    let (st_big, _) = call_json(
        &app,
        Method::POST,
        "/v1/uploads/presign",
        Some(&owner_tok),
        Some(json!({
            "purpose": "KTP",
            "content_type": "image/jpeg",
            "size_bytes": 6_000_000
        })),
    )
    .await;
    assert_eq!(st_big, StatusCode::BAD_REQUEST);

    // 2. Presign KTP ke bucket privat
    let (st, res) = call_json(
        &app,
        Method::POST,
        "/v1/uploads/presign",
        Some(&owner_tok),
        Some(json!({
            "purpose": "KTP",
            "content_type": "image/jpeg",
            "size_bytes": 250_000
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["bucket"], "mintol-private-kyc");
    assert!(
        res["upload_url"]
            .as_str()
            .unwrap()
            .contains("X-Amz-Signature=")
    );
    let media_id = res["media_id"].as_str().unwrap();

    // 3. Orang lain ditolak saat confirm atau download KTP (Anti-IDOR)
    let (st_stranger_conf, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/uploads/{media_id}/confirm"),
        Some(&stranger_tok),
        None,
    )
    .await;
    assert_eq!(st_stranger_conf, StatusCode::FORBIDDEN);

    let (st_stranger_url, _) = call_json(
        &app,
        Method::GET,
        &format!("/v1/uploads/{media_id}/url"),
        Some(&stranger_tok),
        None,
    )
    .await;
    assert_eq!(st_stranger_url, StatusCode::FORBIDDEN);

    // 4. Pemilik bisa confirm dan download via signed URL; admin OPS_MITRA juga bisa
    let (st_own_conf, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/uploads/{media_id}/confirm"),
        Some(&owner_tok),
        None,
    )
    .await;
    assert_eq!(st_own_conf, StatusCode::OK);

    let (st_own_url, url_res) = call_json(
        &app,
        Method::GET,
        &format!("/v1/uploads/{media_id}/url"),
        Some(&owner_tok),
        None,
    )
    .await;
    assert_eq!(st_own_url, StatusCode::OK);
    assert!(
        url_res["signed_url"]
            .as_str()
            .unwrap()
            .contains("X-Amz-Signature=")
    );

    let (st_adm_url, _) = call_json(
        &app,
        Method::GET,
        &format!("/v1/uploads/{media_id}/url"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_adm_url, StatusCode::OK);
}
