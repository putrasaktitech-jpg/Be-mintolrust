#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use adapters::{EkycProvider, EkycVerifyInput, EkycVerifyResult, LocalMockObjectStorage};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use identity::{JwtKeys, crypto::hash_pin_argon2id};
use partner::{PartnerService, can_receive_payout, router};
use serde_json::{Value, json};
use shared::{AppConfig, AppResult};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

struct CountingEkycProvider {
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl EkycProvider for CountingEkycProvider {
    fn provider_name(&self) -> &'static str {
        "counting_mock_apicoid"
    }

    async fn verify_identity(&self, _input: EkycVerifyInput) -> AppResult<EkycVerifyResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(EkycVerifyResult {
            verified: true,
            provider_ref: format!("ref-{}", Uuid::new_v4()),
            reject_reason: None,
        })
    }
}

async fn setup_app() -> (axum::Router, PgPool, JwtKeys, Arc<AtomicUsize>) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib ada");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();

    let ekyc_calls = Arc::new(AtomicUsize::new(0));
    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let svc = Arc::new(PartnerService {
        pool: pool.clone(),
        ekyc: Arc::new(CountingEkycProvider {
            calls: Arc::clone(&ekyc_calls),
        }),
        storage: Arc::new(LocalMockObjectStorage),
        kyc_bucket: "mintol-private-kyc".to_owned(),
        nik_encryption_secret: "test-nik-secret".to_owned(),
    });

    (
        axum::Router::new().nest("/v1", router(svc, jwt.clone())),
        pool,
        jwt,
        ekyc_calls,
    )
}

/// Akun yang sudah masuk dengan nomor ini.
async fn account_with_phone(pool: &PgPool, phone: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO identity.accounts (phone_e164, name, role) VALUES ($1, '', 'MITRA') RETURNING id",
    )
    .bind(phone)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn unique_phone() -> String {
    let suffix = (Uuid::new_v4().as_u128() % 900_000_000) + 100_000_000;
    format!("+6287{suffix}")
}

fn unique_nik() -> String {
    let tail = (Uuid::new_v4().as_u128() % 900_000) + 100_000;
    format!("3171010508{tail}")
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
async fn import_krayo_mitras_is_idempotent_and_links_on_terms_accept() {
    let (app, pool, jwt, _) = setup_app().await;
    let admin_tok = jwt
        .sign_access_token(Uuid::new_v4(), "OPS_MITRA", "admin")
        .unwrap();
    let non_admin_tok = jwt
        .sign_access_token(Uuid::new_v4(), "MITRA", "mitra")
        .unwrap();

    let criova_id = format!("krayo-tech-{}", Uuid::new_v4());
    let phone = unique_phone();
    let payload = json!({
        "technicians": [{
            "criova_technician_id": criova_id,
            "phone": phone,
            "name": "Pak Agus AC",
            "gender": "L",
            "district_code": "31.74.07",
            "categories": ["servis-ac"],
            "services": ["cuci-ac-split"],
            "criova_profile_status": "VERIFIED"
        }]
    });

    // Non-admin ditolak 403
    let (st_forbidden, _) = call_json(
        &app,
        Method::POST,
        "/v1/admin/mitras/import-krayo",
        Some(&non_admin_tok),
        Some(payload.clone()),
    )
    .await;
    assert_eq!(st_forbidden, StatusCode::FORBIDDEN);

    // Import pertama: inserted = 1
    let (st_imp1, r1) = call_json(
        &app,
        Method::POST,
        "/v1/admin/mitras/import-krayo",
        Some(&admin_tok),
        Some(payload.clone()),
    )
    .await;
    assert_eq!(st_imp1, StatusCode::OK);
    assert_eq!(r1["inserted"], 1);
    assert_eq!(r1["updated"], 0);

    // Import ulang (idempoten): inserted = 0, updated = 1
    let (st_imp2, r2) = call_json(
        &app,
        Method::POST,
        "/v1/admin/mitras/import-krayo",
        Some(&admin_tok),
        Some(payload),
    )
    .await;
    assert_eq!(st_imp2, StatusCode::OK);
    assert_eq!(r2["inserted"], 0);
    assert_eq!(r2["updated"], 1);

    // Teknisi login dengan account baru & setuju S&K -> otomatis tertaut ke data Krayo!
    let mitra_account_id = account_with_phone(&pool, &phone).await;
    let mitra_tok = jwt
        .sign_access_token(mitra_account_id, "MITRA", "mitra")
        .unwrap();

    let (st_terms, linked) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/terms/accept",
        Some(&mitra_tok),
        Some(json!({ "phone": phone, "terms_version": "2026-12" })),
    )
    .await;
    assert_eq!(st_terms, StatusCode::OK);
    assert_eq!(linked["criova_technician_id"], criova_id);
    assert_eq!(linked["status"], "PENDING_REVIEW");
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn ekyc_skips_paid_provider_when_nik_invalid_or_duplicate() {
    let (app, pool, jwt, calls) = setup_app().await;
    let (phone1, phone2) = (unique_phone(), unique_phone());
    let m1_tok = jwt
        .sign_access_token(account_with_phone(&pool, &phone1).await, "MITRA", "mitra")
        .unwrap();
    let m2_tok = jwt
        .sign_access_token(account_with_phone(&pool, &phone2).await, "MITRA", "mitra")
        .unwrap();

    // 1. Format NIK salah -> ditolak lokal, api.co.id TIDAK dipanggil (calls = 0)
    let (st_bad_nik, _) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/registration",
        Some(&m1_tok),
        Some(json!({
            "phone": phone1,
            "name": "Teknisi Satu",
            "gender": "L",
            "district_code": "31.74.07",
            "categories": ["servis-ac"],
            "nik": "12345",
            "ktp_r2_key": "ktp/1.jpg",
            "selfie_r2_key": "selfie/1.jpg"
        })),
    )
    .await;
    assert_eq!(st_bad_nik, StatusCode::BAD_REQUEST);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 2. NIK valid -> memanggil e-KYC tepat 1x
    let shared_nik = unique_nik();
    let (st_ok, _) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/registration",
        Some(&m1_tok),
        Some(json!({
            "phone": phone1,
            "name": "Teknisi Satu",
            "gender": "L",
            "district_code": "31.74.07",
            "categories": ["servis-ac"],
            "nik": shared_nik,
            "ktp_r2_key": "ktp/1.jpg",
            "selfie_r2_key": "selfie/1.jpg"
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 3. Mitra ke-2 memakai NIK yang sama -> ditolak 409 Conflict, api.co.id TIDAK dipanggil ulang!
    let (st_dup, _) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/registration",
        Some(&m2_tok),
        Some(json!({
            "phone": phone2,
            "name": "Teknisi Dua",
            "gender": "L",
            "district_code": "31.74.07",
            "categories": ["servis-ac"],
            "nik": shared_nik,
            "ktp_r2_key": "ktp/2.jpg",
            "selfie_r2_key": "selfie/2.jpg"
        })),
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn bank_account_change_requires_pin_and_enforces_24h_payout_cooldown() {
    let (app, pool, jwt, _) = setup_app().await;
    let account_id = Uuid::new_v4();
    let phone = unique_phone();

    // Seed akun + PIN di `identity`
    sqlx::query("INSERT INTO identity.accounts (id, phone_e164, role) VALUES ($1, $2, 'MITRA')")
        .bind(account_id)
        .bind(&phone)
        .execute(&pool)
        .await
        .unwrap();

    let pin_hash = hash_pin_argon2id("246810").unwrap();
    sqlx::query("INSERT INTO identity.account_pins (account_id, argon2_hash) VALUES ($1, $2)")
        .bind(account_id)
        .bind(&pin_hash)
        .execute(&pool)
        .await
        .unwrap();

    let mitra_tok = jwt.sign_access_token(account_id, "MITRA", "mitra").unwrap();
    let (st_reg, reg) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/registration",
        Some(&mitra_tok),
        Some(json!({
            "phone": phone,
            "name": "Teknisi Bank",
            "gender": "L",
            "district_code": "31.74.07",
            "categories": ["servis-ac"],
            "nik": unique_nik(),
            "ktp_r2_key": "ktp/bank.jpg",
            "selfie_r2_key": "selfie/bank.jpg"
        })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK);
    let mitra_id = Uuid::parse_str(reg["id"].as_str().unwrap()).unwrap();

    // PIN salah -> ditolak 400
    let (st_bad_pin, _) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/work/payout-account",
        Some(&mitra_tok),
        Some(json!({
            "pin": "999999",
            "bank_code": "BCA",
            "account_number": "1234567890",
            "holder_name": "Teknisi Bank"
        })),
    )
    .await;
    assert_eq!(st_bad_pin, StatusCode::FORBIDDEN);

    // PIN benar -> tersimpan dengan status PENDING_REVIEW & cooldown 24 jam
    let (st_bank, bank) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/work/payout-account",
        Some(&mitra_tok),
        Some(json!({
            "pin": "246810",
            "bank_code": "BCA",
            "account_number": "1234567890",
            "holder_name": "Teknisi Bank"
        })),
    )
    .await;
    assert_eq!(st_bank, StatusCode::OK);
    assert_eq!(bank["status"], "PENDING_REVIEW");
    assert_eq!(bank["account_number_masked"], "******7890");

    // Payout ditolak selama masa cooldown 24 jam
    assert!(can_receive_payout(&pool, mitra_id).await.is_err());
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn selfie_fresh_required_before_going_online() {
    let (app, pool, jwt, _) = setup_app().await;
    let phone = unique_phone();
    let account_id = account_with_phone(&pool, &phone).await;
    let mitra_tok = jwt.sign_access_token(account_id, "MITRA", "mitra").unwrap();
    let admin_tok = jwt
        .sign_access_token(Uuid::new_v4(), "OPS_MITRA", "admin")
        .unwrap();

    let (_, reg) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/registration",
        Some(&mitra_tok),
        Some(json!({
            "phone": phone,
            "name": "Teknisi Online",
            "gender": "L",
            "district_code": "31.74.07",
            "categories": ["servis-ac"],
            "nik": unique_nik(),
            "ktp_r2_key": "ktp/on.jpg",
            "selfie_r2_key": "selfie/on.jpg"
        })),
    )
    .await;
    let mitra_id = reg["id"].as_str().unwrap();

    let (st_early, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/admin/mitras/{mitra_id}/approve"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_early, StatusCode::CONFLICT, "belum ada SKCK asli");
    let (st_skck, _) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/skck",
        Some(&mitra_tok),
        Some(json!({ "skck_r2_key": "skck/on.jpg", "is_receipt": false })),
    )
    .await;
    assert_eq!(st_skck, StatusCode::OK);

    // Admin aktifkan mitra
    let (st_app, _) = call_json(
        &app,
        Method::POST,
        &format!("/v1/admin/mitras/{mitra_id}/approve"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_app, StatusCode::OK);

    // Online tanpa swafoto segar -> ditolak 409
    let (st_no_selfie, _) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/online",
        Some(&mitra_tok),
        Some(json!({ "is_online": true, "lat": -6.2442, "lng": 106.7989 })),
    )
    .await;
    assert_eq!(st_no_selfie, StatusCode::FORBIDDEN);
    // S&K versi lama tidak cukup untuk mulai menerima pesanan.
    sqlx::query("UPDATE partner.mitras SET terms_version = $1 WHERE id = $2::uuid")
        .bind(partner::shift::MITRA_TERMS_VERSION)
        .bind(mitra_id)
        .execute(&pool)
        .await
        .unwrap();

    // Upload swafoto segar lalu online -> 200 OK
    let (st_s, _) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/selfie",
        Some(&mitra_tok),
        Some(json!({ "selfie_r2_key": "selfie/today.jpg" })),
    )
    .await;
    assert_eq!(st_s, StatusCode::OK);

    let (st_on, on_res) = call_json(
        &app,
        Method::POST,
        "/v1/mitra/online",
        Some(&mitra_tok),
        Some(json!({ "is_online": true, "lat": -6.2442, "lng": 106.7989 })),
    )
    .await;
    assert_eq!(st_on, StatusCode::OK);
    assert_eq!(on_res["is_online"], true);
}
