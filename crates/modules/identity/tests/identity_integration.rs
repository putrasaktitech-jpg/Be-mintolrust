#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use adapters::OtpSender;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use identity::{IdentityConfig, IdentityService, JwtKeys, OtpRateLimitConfig, router};
use serde_json::{Value, json};
use shared::{AppConfig, AppError, AppResult};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

struct CaptureOtpSender {
    last_code: Arc<Mutex<Option<(String, String)>>>,
}

#[async_trait::async_trait]
impl OtpSender for CaptureOtpSender {
    fn provider_name(&self) -> &'static str {
        "capture_test"
    }

    async fn send_otp(&self, phone_e164: &str, code: &str) -> AppResult<()> {
        let mut guard = self.last_code.lock().unwrap();
        *guard = Some((phone_e164.to_owned(), code.to_owned()));
        Ok(())
    }
}

async fn setup_test_service(
    enforce_cooldown: bool,
    enforce_integrity: bool,
    demo_phones: Vec<String>,
) -> (axum::Router, PgPool, Arc<Mutex<Option<(String, String)>>>) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib ada");
    let redis_url = config.redis_url.expect("REDIS_URL wajib ada");

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();

    let redis_client = redis::Client::open(redis_url.as_str()).unwrap();
    let redis = redis::aio::ConnectionManager::new(redis_client)
        .await
        .unwrap();

    let captured = Arc::new(Mutex::new(None));
    let otp_sender = Arc::new(CaptureOtpSender {
        last_code: Arc::clone(&captured),
    });

    let service = Arc::new(IdentityService {
        pool: pool.clone(),
        redis,
        jwt: JwtKeys::generate_ephemeral().unwrap(),
        otp_sender,
        config: IdentityConfig {
            otp_pepper: "test-pepper".to_owned(),
            demo_login_phones: demo_phones,
            enforce_device_integrity: enforce_integrity,
            rate_limit: OtpRateLimitConfig {
                window_secs: 600,
                max_requests_per_window: 3,
                max_requests_per_ip: 3,
                enforce_resend_cooldown: enforce_cooldown,
            },
        },
    });

    let app = axum::Router::new().nest("/v1", router(service));
    (app, pool, captured)
}

fn unique_phone() -> String {
    let suffix = (Uuid::new_v4().as_u128() % 900_000_000) + 100_000_000;
    format!("+6289{suffix}")
}

async fn call_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    ip: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-forwarded-for", ip);

    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }

    let req = if let Some(json_body) = body {
        builder = builder.header("content-type", "application/json");
        builder
            .body(Body::from(serde_json::to_vec(&json_body).unwrap()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };

    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let val = if bytes.is_empty() {
        json!(null)
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
    };
    (status, val)
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn otp_request_and_verify_issues_eddsa_jwt_and_refresh_token() {
    let (app, _pool, captured) = setup_test_service(true, false, vec![]).await;
    let phone = unique_phone();
    let ip = format!("10.1.0.{}", Uuid::new_v4().as_u128() % 250 + 1);
    let dev = format!("dev-{}", Uuid::new_v4());

    let (st, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "device_id": dev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (_, code) = captured.lock().unwrap().clone().unwrap();
    let (st, tokens) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "code": code })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(tokens["access_token"].as_str().unwrap().len() > 20);
    assert!(tokens["refresh_token"].as_str().unwrap().len() > 20);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn otp_wrong_5_times_burns_challenge_and_blocks_6th_attempt() {
    let (app, _pool, captured) = setup_test_service(true, false, vec![]).await;
    let phone = unique_phone();
    let ip = format!("10.2.0.{}", Uuid::new_v4().as_u128() % 250 + 1);
    let dev = format!("dev-{}", Uuid::new_v4());

    let (st, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "device_id": dev })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, valid_code) = captured.lock().unwrap().clone().unwrap();
    let wrong_code = if valid_code == "000000" {
        "999999"
    } else {
        "000000"
    };

    for _ in 0..5 {
        let (st_bad, _) = call_json(
            &app,
            Method::POST,
            "/v1/auth/otp/verify",
            None,
            &ip,
            Some(json!({ "phone": phone, "audience": "customer", "code": wrong_code })),
        )
        .await;
        assert_eq!(st_bad, StatusCode::BAD_REQUEST);
    }

    // Percobaan ke-6 memakai kode yang sebenarnya benar tetap ditolak karena challenge sudah hangus
    let (st_6th, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "code": valid_code })),
    )
    .await;
    assert_eq!(st_6th, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn otp_rate_limit_blocks_4th_request_by_same_ip() {
    let (app, _pool, _captured) = setup_test_service(false, false, vec![]).await;
    let ip = format!(
        "10.3.{}.{}",
        Uuid::new_v4().as_u128() % 200 + 1,
        Uuid::new_v4().as_u128() % 200 + 1
    );

    for i in 0..3 {
        let (st, _) = call_json(
            &app,
            Method::POST,
            "/v1/auth/otp/request",
            None,
            &ip,
            Some(json!({
                "phone": unique_phone(),
                "audience": "customer",
                "device_id": format!("dev-{i}-{}", Uuid::new_v4())
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let (st_4th, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({
            "phone": unique_phone(),
            "audience": "customer",
            "device_id": format!("dev-4-{}", Uuid::new_v4())
        })),
    )
    .await;
    assert_eq!(st_4th, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn otp_rate_limit_blocks_4th_request_by_same_device_id() {
    let (app, _pool, _captured) = setup_test_service(false, false, vec![]).await;
    let shared_dev = format!("shared-dev-{}", Uuid::new_v4());

    for i in 0..3 {
        let (st, _) = call_json(
            &app,
            Method::POST,
            "/v1/auth/otp/request",
            None,
            &format!("10.4.{i}.1"),
            Some(json!({
                "phone": unique_phone(),
                "audience": "customer",
                "device_id": shared_dev
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let (st_4th, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        "10.4.9.1",
        Some(json!({
            "phone": unique_phone(),
            "audience": "customer",
            "device_id": shared_dev
        })),
    )
    .await;
    assert_eq!(st_4th, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn otp_resend_cooldown_blocks_immediate_second_request() {
    let (app, _pool, _captured) = setup_test_service(true, false, vec![]).await;
    let phone = unique_phone();

    let (st1, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        "10.5.0.1",
        Some(json!({ "phone": phone, "audience": "customer", "device_id": "dev-cd-1" })),
    )
    .await;
    assert_eq!(st1, StatusCode::OK);

    let (st2, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        "10.5.0.2",
        Some(json!({ "phone": phone, "audience": "customer", "device_id": "dev-cd-2" })),
    )
    .await;
    assert_eq!(st2, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn otp_device_integrity_enforced_rejects_missing_token() {
    let (app, _pool, _captured) = setup_test_service(true, true, vec![]).await;
    let (st, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        "10.6.0.1",
        Some(json!({ "phone": unique_phone(), "audience": "customer", "device_id": "dev-int" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn refresh_token_rotation_succeeds_and_reuse_revokes_entire_family() {
    let (app, _pool, captured) = setup_test_service(true, false, vec![]).await;
    let phone = unique_phone();
    let ip = format!("10.7.0.{}", Uuid::new_v4().as_u128() % 250 + 1);

    let (st, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "mitra", "device_id": format!("dev-{}", Uuid::new_v4()) })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, code) = captured.lock().unwrap().clone().unwrap();

    let (st, t1) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "mitra", "code": code })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let r1 = t1["refresh_token"].as_str().unwrap().to_owned();

    // Rotasi normal: r1 -> r2
    let (st_rot, t2) = call_json(
        &app,
        Method::POST,
        "/v1/auth/refresh",
        None,
        &ip,
        Some(json!({ "refresh_token": r1 })),
    )
    .await;
    assert_eq!(st_rot, StatusCode::OK);
    let r2 = t2["refresh_token"].as_str().unwrap().to_owned();
    assert_ne!(r1, r2);

    // Balasan rotasi hilang di jalan: r1 diulang, r2 yang belum terpakai dibatalkan
    let (st_retry, t3) = refresh(&app, &ip, &r1).await;
    assert_eq!(st_retry, StatusCode::OK);
    let r3 = t3["refresh_token"].as_str().unwrap().to_owned();

    // Token yang sudah dibatalkan dipakai lagi -> pencurian: r3 yang masih hidup ikut dicabut
    assert_eq!(refresh(&app, &ip, &r2).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(refresh(&app, &ip, &r3).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(refresh(&app, &ip, &r1).await.0, StatusCode::UNAUTHORIZED);
}

async fn refresh(app: &axum::Router, ip: &str, token: &str) -> (StatusCode, Value) {
    call_json(
        app,
        Method::POST,
        "/v1/auth/refresh",
        None,
        ip,
        Some(json!({ "refresh_token": token })),
    )
    .await
}

/// Meminta OTP, mengembalikan `(nomor, ip, kode yang benar)`.
async fn request_code(
    app: &axum::Router,
    captured: &Mutex<Option<(String, String)>>,
) -> (String, String, String) {
    let phone = unique_phone();
    let ip = Uuid::new_v4().to_string();
    let (status, _) = call_json(
        app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "device_id": ip })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, code) = captured.lock().unwrap().clone().unwrap();
    (phone, ip, code)
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn parallel_otp_guesses_cannot_exceed_five_attempts() {
    let (app, pool, captured) = setup_test_service(false, false, vec![]).await;
    let (phone, ip, code) = request_code(&app, &captured).await;
    let wrong = if code == "000000" { "999999" } else { "000000" };

    let mut guesses = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let (app, ip) = (app.clone(), ip.clone());
        let body = json!({ "phone": phone, "audience": "customer", "code": wrong });
        guesses.spawn(async move {
            call_json(
                &app,
                Method::POST,
                "/v1/auth/otp/verify",
                None,
                &ip,
                Some(body),
            )
            .await
            .0
        });
    }
    let results = guesses.join_all().await;
    assert!(results.iter().all(|s| *s == StatusCode::BAD_REQUEST));

    let attempts: i32 =
        sqlx::query_scalar("SELECT attempts FROM identity.otp_challenges WHERE phone_e164 = $1")
            .bind(&phone)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(attempts, 5);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn one_otp_code_opens_only_one_session() {
    let (app, _pool, captured) = setup_test_service(false, false, vec![]).await;
    let (phone, ip, code) = request_code(&app, &captured).await;
    let verify = || {
        call_json(
            &app,
            Method::POST,
            "/v1/auth/otp/verify",
            None,
            &ip,
            Some(json!({ "phone": phone, "audience": "customer", "code": code })),
        )
    };
    let ((a, _), (b, _), (c, _)) = tokio::join!(verify(), verify(), verify());
    let opened = [a, b, c].iter().filter(|s| **s == StatusCode::OK).count();
    assert_eq!(opened, 1);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn existing_pin_needs_old_pin_and_parallel_guesses_lock_it() {
    let (app, _pool, captured) = setup_test_service(false, false, vec![]).await;
    let (phone, ip, code) = request_code(&app, &captured).await;
    let (_, tokens) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "code": code })),
    )
    .await;
    let access = tokens["access_token"].as_str().unwrap().to_owned();
    let post = |path: &'static str, body: Value| {
        let (app, access, ip) = (app.clone(), access.clone(), ip.clone());
        async move { call_json(&app, Method::POST, path, Some(&access), &ip, Some(body)).await }
    };

    let (status, _) = post("/v1/pin", json!({ "pin": "123456" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post("/v1/pin", json!({ "pin": "294817" })).await;
    assert_eq!(status, StatusCode::OK);

    // Sesi yang dicuri tidak boleh mengganti PIN tanpa tahu PIN lama
    let (status, _) = post("/v1/pin", json!({ "pin": "555123" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let wrong_old = json!({ "pin": "555123", "current_pin": "111222" });
    let (status, body) = post("/v1/pin", wrong_old).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::FORBIDDEN, &json!("PIN_WRONG"))
    );
    let change = json!({ "pin": "555123", "current_pin": "294817" });
    assert_eq!(post("/v1/pin", change).await.0, StatusCode::OK);

    let mut guesses = tokio::task::JoinSet::new();
    for _ in 0..12 {
        guesses.spawn(post("/v1/pin/login", json!({ "pin": "000001" })));
    }
    let results = guesses.join_all().await;
    let compared = results
        .iter()
        .filter(|(s, _)| *s == StatusCode::FORBIDDEN)
        .count();
    assert_eq!(compared, 4, "tebakan ke-5 mengunci, sisanya ditolak");
    let (status, _) = post("/v1/pin/login", json!({ "pin": "555123" })).await;
    assert_eq!(status, StatusCode::LOCKED);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn pin_argon2id_set_verify_and_locks_after_5_wrong_attempts() {
    let (app, _pool, captured) = setup_test_service(true, false, vec![]).await;
    let phone = unique_phone();
    let ip = format!("10.8.0.{}", Uuid::new_v4().as_u128() % 250 + 1);

    let _ = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "device_id": format!("dev-{}", Uuid::new_v4()) })),
    )
    .await;
    let (_, code) = captured.lock().unwrap().clone().unwrap();
    let (_, tokens) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "code": code })),
    )
    .await;
    let access = tokens["access_token"].as_str().unwrap();

    let (st_set, _) = call_json(
        &app,
        Method::POST,
        "/v1/pin",
        Some(access),
        &ip,
        Some(json!({ "pin": "147258" })),
    )
    .await;
    assert_eq!(st_set, StatusCode::OK);

    let (st_ok, _) = call_json(
        &app,
        Method::POST,
        "/v1/pin/login",
        Some(access),
        &ip,
        Some(json!({ "pin": "147258" })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);

    for attempt in 1..=5 {
        let (st_wrong, _) = call_json(
            &app,
            Method::POST,
            "/v1/pin/login",
            Some(access),
            &ip,
            Some(json!({ "pin": "000000" })),
        )
        .await;
        if attempt < 5 {
            assert_eq!(st_wrong, StatusCode::FORBIDDEN);
        } else {
            assert_eq!(st_wrong, StatusCode::LOCKED);
        }
    }

    // Setelah terkunci, PIN yang benar sekalipun tetap ditolak sampai masa kunci habis
    let (st_locked, _) = call_json(
        &app,
        Method::POST,
        "/v1/pin/login",
        Some(access),
        &ip,
        Some(json!({ "pin": "147258" })),
    )
    .await;
    assert_eq!(st_locked, StatusCode::LOCKED);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn me_get_patch_and_uu_pdp_delete_anonymizes_and_revokes_sessions() {
    let (app, pool, captured) = setup_test_service(true, false, vec![]).await;
    let phone = unique_phone();
    let ip = format!("10.9.0.{}", Uuid::new_v4().as_u128() % 250 + 1);

    let _ = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "device_id": format!("dev-{}", Uuid::new_v4()) })),
    )
    .await;
    let (_, code) = captured.lock().unwrap().clone().unwrap();
    let (_, tokens) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "code": code })),
    )
    .await;
    let access = tokens["access_token"].as_str().unwrap();
    let refresh = tokens["refresh_token"].as_str().unwrap();

    let (st_patch, prof) = call_json(
        &app,
        Method::PATCH,
        "/v1/me",
        Some(access),
        &ip,
        Some(json!({ "name": "Budi Santoso" })),
    )
    .await;
    assert_eq!(st_patch, StatusCode::OK);
    assert_eq!(prof["name"], "Budi Santoso");

    let account_id = prof["id"].as_str().unwrap().parse().unwrap();
    identity::repo::anonymize_account_and_revoke_sessions(&pool, account_id)
        .await
        .unwrap();

    let (st_after, _) = call_json(&app, Method::GET, "/v1/me", Some(access), &ip, None).await;
    assert_eq!(st_after, StatusCode::FORBIDDEN);

    let (st_ref, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/refresh",
        None,
        &ip,
        Some(json!({ "refresh_token": refresh })),
    )
    .await;
    assert_eq!(st_ref, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn consents_accept_list_withdraw_and_devices_register_delete() {
    let (app, _pool, captured) = setup_test_service(true, false, vec![]).await;
    let phone = unique_phone();
    let ip = format!("10.10.0.{}", Uuid::new_v4().as_u128() % 250 + 1);

    let _ = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "device_id": format!("dev-{}", Uuid::new_v4()) })),
    )
    .await;
    let (_, code) = captured.lock().unwrap().clone().unwrap();
    let (_, tokens) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": phone, "audience": "customer", "code": code })),
    )
    .await;
    let access = tokens["access_token"].as_str().unwrap();

    let (st_c, _) = call_json(
        &app,
        Method::POST,
        "/v1/consents",
        Some(access),
        &ip,
        Some(json!({ "kind": "privacy_policy", "version": "2026-12" })),
    )
    .await;
    assert_eq!(st_c, StatusCode::OK);

    let (st_list, list) =
        call_json(&app, Method::GET, "/v1/consents", Some(access), &ip, None).await;
    assert_eq!(st_list, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);

    let (st_w, _) = call_json(
        &app,
        Method::DELETE,
        "/v1/consents/privacy_policy",
        Some(access),
        &ip,
        None,
    )
    .await;
    assert_eq!(st_w, StatusCode::NO_CONTENT);

    let push_tok = format!("fcm-{}", Uuid::new_v4());
    let (st_d1, _) = call_json(
        &app,
        Method::POST,
        "/v1/devices",
        Some(access),
        &ip,
        Some(json!({
            "push_token": push_tok,
            "platform": "android",
            "device_id": "dev-android-1",
            "integrity_token": "play-ok"
        })),
    )
    .await;
    assert_eq!(st_d1, StatusCode::OK);

    let (st_d2, _) = call_json(
        &app,
        Method::DELETE,
        &format!("/v1/devices/{push_tok}"),
        Some(access),
        &ip,
        None,
    )
    .await;
    assert_eq!(st_d2, StatusCode::NO_CONTENT);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn demo_login_phone_uses_static_otp_123456() {
    let demo_phone = unique_phone();
    let (app, _pool, _captured) = setup_test_service(true, false, vec![demo_phone.clone()]).await;
    let ip = format!("10.11.0.{}", Uuid::new_v4().as_u128() % 250 + 1);

    let (st, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(json!({ "phone": demo_phone, "audience": "customer", "device_id": "demo-dev" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st_v, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": demo_phone, "audience": "customer", "code": "123456" })),
    )
    .await;
    assert_eq!(st_v, StatusCode::OK);
}

// Pastikan error AppError tetap dipakai di crate test agar warning unused import tidak muncul
#[allow(dead_code)]
fn _check_error_type(_e: AppError) {}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn admin_login_only_works_for_registered_staff() {
    let (app, pool, captured) = setup_test_service(true, false, vec![]).await;
    let ip = format!("10.9.0.{}", Uuid::new_v4().as_u128() % 250 + 1);
    let request = |phone: &str| {
        json!({
            "phone": phone, "audience": "admin", "device_id": format!("dev-{}", Uuid::new_v4())
        })
    };

    // Orang luar mendapat balasan yang sama, tetapi tidak ada OTP terkirim dan akun tidak dibuat.
    let stranger = unique_phone();
    let (st, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(request(&stranger)),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(captured.lock().unwrap().is_none());

    let owner = unique_phone();
    identity::ensure_superadmin(&pool, &owner).await.unwrap();
    let (st, _) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/request",
        None,
        &ip,
        Some(request(&owner)),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, code) = captured.lock().unwrap().clone().unwrap();
    let (st, tokens) = call_json(
        &app,
        Method::POST,
        "/v1/auth/otp/verify",
        None,
        &ip,
        Some(json!({ "phone": owner, "audience": "admin", "code": code })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{tokens}");

    let created: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM identity.accounts WHERE phone_e164 = $1)")
            .bind(&stranger)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!created);
}
