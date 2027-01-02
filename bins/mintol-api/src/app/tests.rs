use std::sync::Arc;

use adapters::{
    LocalMockEkycProvider, LocalMockObjectStorage, LocalSimulatorPaymentProvider, LogOtpSender,
    LogPushProvider, OpenMapsClient, ResilientAiProvider,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use catalog_pricing::CatalogService;
use identity::{IdentityConfig, IdentityService, JwtKeys, OtpRateLimitConfig};
use ledger_payments::LedgerService;
use orders_dispatch::OrdersService;
use partner::PartnerService;
use realtime_comms::{RealtimeHub, RealtimeService};
use serde_json::{Value, json};
use shared::AppConfig;
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;
use trust_ops::{StorageBuckets, TrustOpsService};
use uuid::Uuid;

use super::{AppApi, Links, PublicConfig, link_router, router};

pub(super) struct Phone {
    app: Router,
    pub api: AppApi,
    pub pool: PgPool,
    number: String,
    partner_number: String,
    stranger_number: String,
}

pub(super) struct Session {
    pub access: String,
    pub account_id: Uuid,
    signed_in: Value,
}

fn random_number() -> String {
    format!(
        "0{}",
        81_000_000_000 + Uuid::new_v4().as_u128() % 1_000_000_000
    )
}

/// Server aplikasi lengkap dengan penyedia luar tiruan; nomor-nomor ini masuk dengan 123456.
async fn build_api(pool: &PgPool, redis_url: String, numbers: [&str; 3]) -> AppApi {
    let client = redis::Client::open(redis_url).unwrap();
    let redis = redis::aio::ConnectionManager::new(client.clone())
        .await
        .unwrap();
    let pool = pool.clone();
    AppApi {
        orders: Arc::new(OrdersService {
            pool: pool.clone(),
            catalog: CatalogService { pool: pool.clone() },
        }),
        ledger: Arc::new(LedgerService {
            pool: pool.clone(),
            payment: Arc::new(LocalSimulatorPaymentProvider::default()),
        }),
        wallet: None,
        partner: Arc::new(PartnerService {
            pool: pool.clone(),
            ekyc: Arc::new(LocalMockEkycProvider),
            storage: Arc::new(LocalMockObjectStorage),
            kyc_bucket: "kyc".to_owned(),
            nik_encryption_secret: "test-nik-secret".to_owned(),
        }),
        trust_ops: Arc::new(TrustOpsService {
            pool: pool.clone(),
            storage: Arc::new(LocalMockObjectStorage),
            ai: Arc::new(ResilientAiProvider::new(None)),
            buckets: StorageBuckets {
                kyc_bucket: "kyc".to_owned(),
                media_bucket: "media".to_owned(),
            },
        }),
        realtime: Arc::new(RealtimeService {
            pool: pool.clone(),
            hub: RealtimeHub::new(client, redis.clone()),
            push: Arc::new(LogPushProvider),
        }),
        maps: Arc::new(OpenMapsClient::from_env().unwrap()),
        links: Arc::new(Links::new("test-pepper")),
        config: Arc::new(PublicConfig::from_env(false)),
        identity: Arc::new(IdentityService {
            pool,
            redis,
            jwt: JwtKeys::generate_ephemeral().unwrap(),
            otp_sender: Arc::new(LogOtpSender),
            config: IdentityConfig {
                otp_pepper: "test-pepper".to_owned(),
                demo_login_phones: numbers.map(|n| n.replacen('0', "+62", 1)).to_vec(),
                enforce_device_integrity: true,
                rate_limit: OtpRateLimitConfig {
                    max_requests_per_ip: i64::MAX,
                    ..OtpRateLimitConfig::default()
                },
            },
        }),
    }
}

impl Phone {
    pub async fn new() -> Self {
        let config = AppConfig::from_env().unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect(&config.database_url.expect("DATABASE_URL wajib ada"))
            .await
            .unwrap();
        crate::MIGRATOR.run(&pool).await.unwrap();
        let (number, partner_number) = (random_number(), random_number());
        let stranger_number = random_number();
        let redis_url = config.redis_url.expect("REDIS_URL wajib ada");
        let api = build_api(
            &pool,
            redis_url,
            [&number, &partner_number, &stranger_number],
        )
        .await;
        Self {
            app: router(api.clone()).merge(link_router(api.clone())),
            api,
            pool,
            number,
            partner_number,
            stranger_number,
        }
    }

    /// HP kedua di server yang sama.
    pub fn other(&self) -> Self {
        Self {
            app: self.app.clone(),
            api: self.api.clone(),
            pool: self.pool.clone(),
            number: self.partner_number.clone(),
            partner_number: self.number.clone(),
            stranger_number: self.stranger_number.clone(),
        }
    }

    /// HP orang lain lagi, dengan nomor ketiga.
    pub fn stranger(&self) -> Self {
        Self {
            number: self.stranger_number.clone(),
            ..self.other()
        }
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        access: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let (status, bytes) = self
            .send(method, path, access, body.to_string().into_bytes())
            .await;
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Isi permintaan dan balasan apa adanya, untuk berkas dan halaman web.
    pub async fn send(
        &self,
        method: Method,
        path: &str,
        access: Option<&str>,
        body: Vec<u8>,
    ) -> (StatusCode, Vec<u8>) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(token) = access {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        self.respond(request.body(Body::from(body)).unwrap()).await
    }

    /// Permintaan soal uang, yang wajib membawa PIN.
    pub async fn call_with_pin(
        &self,
        path: &str,
        access: &str,
        pin: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {access}"))
            .header("x-pin", pin)
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, bytes) = self.respond(request).await;
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn respond(&self, request: Request<Body>) -> (StatusCode, Vec<u8>) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, bytes.to_vec())
    }

    async fn request_code(&self, audience: &str) -> i64 {
        let body = json!({ "phone": self.number, "audience": audience });
        let (status, sent) = self
            .call(Method::POST, "/auth/otp/request", None, body)
            .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        sent["resendAfterSeconds"].as_i64().unwrap()
    }

    pub async fn login(&self, audience: &str) -> Session {
        self.request_code(audience).await;
        let body = json!({ "phone": self.number, "audience": audience, "code": "123456" });
        let (status, signed_in) = self
            .call(Method::POST, "/auth/otp/verify", None, body)
            .await;
        assert_eq!(status, StatusCode::OK, "{signed_in}");
        Session {
            access: signed_in["accessToken"].as_str().unwrap().to_owned(),
            account_id: signed_in["user"]["id"].as_str().unwrap().parse().unwrap(),
            signed_in,
        }
    }
}

fn home(address_line: &str) -> Value {
    json!({
        "label": "Rumah", "contactName": "Wati", "addressLine": address_line,
        "addressNote": "Pagar hijau", "districtCode": "31.74.01",
        "location": { "lat": -6.226, "lng": 106.858 }
    })
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn customer_logs_in_and_agrees_to_terms() {
    let phone = Phone::new().await;
    assert!((55..=60).contains(&phone.request_code("customer").await));
    // Meminta lagi selama jeda bukan kesalahan: aplikasi melanjutkan hitung mundurnya.
    let session = phone.login("customer").await;
    let user = &session.signed_in["user"];
    assert_eq!(user["phoneNumber"], phone.number.replacen('0', "62", 1));
    assert_eq!(user["role"], "CUSTOMER");
    assert_eq!(user["name"], Value::Null);
    assert_eq!(user["termsAccepted"], false);
    assert!(user.get("mitraStatus").is_none());
    let access = Some(session.access.as_str());

    let outdated = json!({ "kinds": ["TERMS"], "version": "2020-01-01" });
    let (status, _) = phone
        .call(Method::POST, "/consents", access, outdated)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let agree =
        json!({ "kinds": ["TERMS", "MARKETING"], "version": identity::legal::LEGAL_VERSION });
    let (_, state) = phone.call(Method::POST, "/consents", access, agree).await;
    assert_eq!(state["termsAccepted"], true);
    let (_, state) = phone
        .call(Method::DELETE, "/consents/MARKETING", access, Value::Null)
        .await;
    assert_eq!(state["accepted"].as_object().unwrap().len(), 1);
    let (status, _) = phone
        .call(Method::DELETE, "/consents/TERMS", access, Value::Null)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, me) = phone
        .call(
            Method::PATCH,
            "/me",
            access,
            json!({ "name": "  Wati   Sari " }),
        )
        .await;
    assert_eq!(me["name"], "Wati Sari");
    assert_eq!(me["termsAccepted"], true);

    // Nomor yang sama di aplikasi mitra: belum terdaftar, dan tidak ikut kena jeda pelanggan.
    let mitra = phone.login("mitra").await;
    assert_eq!(mitra.signed_in["user"]["role"], "MITRA");
    assert_eq!(mitra.signed_in["user"]["mitraStatus"], "REGISTERING");
    assert_eq!(mitra.account_id, session.account_id);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn pin_login_only_works_on_a_phone_that_used_otp() {
    let phone = Phone::new().await;
    let session = phone.login("customer").await;
    let access = Some(session.access.as_str());
    let device = &session.signed_in["deviceToken"];

    let (_, status) = phone.call(Method::GET, "/pin", access, Value::Null).await;
    assert_eq!(status, json!({ "set": false, "lockedUntil": null }));
    let new_pin = json!({ "pin": "294817" });
    let (status, _) = phone
        .call(Method::POST, "/pin", access, new_pin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = phone.call(Method::POST, "/pin", access, new_pin).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let known = json!({ "phone": phone.number, "deviceToken": device });
    let (_, body) = phone
        .call(Method::POST, "/pin/available", None, known)
        .await;
    assert_eq!(body["pin"], true);
    for other in [Value::Null, json!("token-hp-lain")] {
        let body = json!({
            "phone": phone.number, "pin": "294817", "audience": "customer", "deviceToken": other
        });
        let (status, _) = phone.call(Method::POST, "/pin/login", None, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let login = |pin: &str| json!({ "phone": phone.number, "pin": pin, "audience": "customer", "deviceToken": device });
    let (status, body) = phone
        .call(Method::POST, "/pin/login", None, login("111112"))
        .await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::FORBIDDEN, &json!("PIN_WRONG"))
    );
    let (status, tokens) = phone
        .call(Method::POST, "/pin/login", None, login("294817"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let by_pin = tokens["accessToken"].as_str();
    let (status, _) = phone.call(Method::GET, "/me", by_pin, Value::Null).await;
    assert_eq!(status, StatusCode::OK);

    phone.request_code("customer").await;
    let reset = json!({ "code": "123456", "pin": "738201" });
    let (status, _) = phone.call(Method::POST, "/pin/reset", access, reset).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = phone
        .call(Method::POST, "/pin/login", None, login("738201"))
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn addresses_keep_one_default_and_belong_to_their_owner() {
    let phone = Phone::new().await;
    let session = phone.login("customer").await;
    let access = Some(session.access.as_str());
    let list = "/customer/addresses";

    let (status, first) = phone
        .call(Method::POST, list, access, home("Jl. Melati No. 5"))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["isDefault"], true);
    assert_eq!(first["province"]["code"], "31");
    assert_eq!(first["location"], json!({ "lat": -6.226, "lng": 106.858 }));
    assert_eq!(first["accessNote"], Value::Null);

    let mut again = home("Jl. Melati No. 5");
    again["contactName"] = json!("Sari");
    let (_, same) = phone.call(Method::POST, list, access, again).await;
    assert_eq!(
        (&same["id"], &same["contactName"]),
        (&first["id"], &json!("Sari"))
    );

    let (_, office) = phone
        .call(Method::POST, list, access, home("Jl. Kenanga No. 9"))
        .await;
    let office_path = format!("{list}/{}", office["id"].as_str().unwrap());
    let (_, updated) = phone
        .call(
            Method::PATCH,
            &office_path,
            access,
            json!({ "label": "Kantor", "location": null }),
        )
        .await;
    assert_eq!(updated["location"], Value::Null);
    assert_eq!(updated["addressNote"], "Pagar hijau");
    let (status, _) = phone
        .call(
            Method::PATCH,
            &office_path,
            access,
            json!({ "addressLine": "Jl. Melati No. 5" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (_, _) = phone
        .call(
            Method::POST,
            &format!("{office_path}/default"),
            access,
            Value::Null,
        )
        .await;
    let (_, rows) = phone.call(Method::GET, list, access, Value::Null).await;
    let defaults: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["isDefault"].clone())
        .collect();
    assert_eq!(defaults, [json!(true), json!(false)]);

    for (field, bad) in [
        ("districtCode", json!("99.99.99")),
        ("location", json!({ "lat": 1.35, "lng": 203.8 })),
        ("contactName", json!("A")),
    ] {
        let mut body = home("Jl. Baru No. 1");
        body[field] = bad;
        let (status, _) = phone.call(Method::POST, list, access, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
    }

    let stranger = Phone::new().await;
    let other = stranger.login("customer").await;
    for method in [Method::PATCH, Method::DELETE] {
        let (status, _) = stranger
            .call(method, &office_path, Some(&other.access), json!({}))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    let (status, _) = phone
        .call(Method::DELETE, &office_path, access, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, rows) = phone.call(Method::GET, list, access, Value::Null).await;
    assert_eq!(rows[0]["isDefault"], true);

    for i in 0..9 {
        let (status, _) = phone
            .call(Method::POST, list, access, home(&format!("Jl. Nomor {i}")))
            .await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, _) = phone
        .call(Method::POST, list, access, home("Jl. Kesebelas"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn account_with_running_order_cannot_be_deleted() {
    let phone = Phone::new().await;
    let session = phone.login("customer").await;
    let access = Some(session.access.as_str());
    phone
        .call(
            Method::POST,
            "/customer/addresses",
            access,
            home("Jl. Melati No. 5"),
        )
        .await;
    sqlx::query(
        "INSERT INTO orders_dispatch.orders
             (code, customer_id, service_code, price_per_unit_rp, status, subtotal_rp, app_fee_rp,
              partner_commission_rp, locked_total_rp, start_code_4digit, district_code, location,
              visit_date, visit_slot, search_expires_at)
         VALUES ($1, $2, 'ac_cuci', 75000, 'SEARCHING', 75000, 7500, 6000, 82500, '1234', '31.74.01',
                 ST_SetSRID(ST_MakePoint(106.8, -6.2), 4326)::geography, CURRENT_DATE, 'ASAP', NOW())",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(session.account_id)
    .execute(&phone.pool)
    .await
    .unwrap();

    let (status, body) = phone.call(Method::DELETE, "/me", access, Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    sqlx::query("UPDATE orders_dispatch.orders SET status = 'COMPLETED' WHERE customer_id = $1")
        .bind(session.account_id)
        .execute(&phone.pool)
        .await
        .unwrap();
    let (status, _) = phone.call(Method::DELETE, "/me", access, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM identity.customer_addresses WHERE account_id = $1)
              + (SELECT COUNT(*) FROM identity.trusted_devices WHERE account_id = $1)",
    )
    .bind(session.account_id)
    .fetch_one(&phone.pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
}

/// Foto KTP belum bisa dihapus otomatis, jadi server tidak boleh mengaku akun mitra sudah terhapus.
#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn mitra_account_is_not_silently_half_deleted() {
    let phone = Phone::new().await;
    let session = phone.login("mitra").await;
    let access = Some(session.access.as_str());
    sqlx::query(
        "INSERT INTO partner.mitras (phone_e164, account_id, name, status)
         VALUES ($1, $2, 'Budi', 'ACTIVE')",
    )
    .bind(phone.number.replacen('0', "+62", 1))
    .bind(session.account_id)
    .execute(&phone.pool)
    .await
    .unwrap();
    let (_, me) = phone.call(Method::GET, "/me", access, Value::Null).await;
    assert_eq!(
        (&me["name"], &me["mitraStatus"]),
        (&json!("Budi"), &json!("ACTIVE"))
    );
    let (status, _) = phone.call(Method::DELETE, "/me", access, Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn public_data_is_served_without_login_and_unknown_paths_explain_themselves() {
    let phone = Phone::new().await;
    for path in [
        "/config",
        "/catalog/provinces",
        "/catalog/provinces/31/regencies",
        "/catalog/regencies/31.74/districts",
        "/catalog/ac-types",
    ] {
        let (status, body) = phone.call(Method::GET, path, None, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(!body.is_null(), "{path}");
    }
    // Angka ini dipakai aplikasi menghitung total, jadi harus cocok dengan kalkulator server.
    let (_, fee) = phone
        .call(Method::GET, "/catalog/app-fee", None, Value::Null)
        .await;
    assert_eq!(
        fee,
        json!({
            "percentBps": 1_000, "largeFrom": 1_000_000, "largePercentBps": 500,
            "minAmount": 5_000, "roundTo": 1_000
        })
    );
    let (status, body) = phone
        .call(Method::GET, "/customer/plus", None, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["message"], "Fitur ini belum tersedia.");
    let (status, body) = phone
        .call(Method::POST, "/auth/refresh", None, json!({}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["message"].is_string());
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn catalog_shows_only_services_on_sale() {
    let phone = Phone::new().await;
    let (status, services) = phone
        .call(Method::GET, "/catalog/customer-services", None, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{services}");
    let services = services.as_array().unwrap();
    assert_eq!(services.len(), 34);
    let ac = &services[0];
    assert_eq!(
        (&ac["category"], &ac["variants"][0]["price"]),
        (&json!("ac"), &json!(75_000))
    );
    assert!(!ac["includes"].as_array().unwrap().is_empty(), "{ac}");
    // Layanan contoh dari masa awal tidak ikut dijual walau tes lain mengaktifkannya.
    assert!(services.iter().all(|s| s["id"] != "cuci-ac-split"));

    let (_, categories) = phone
        .call(Method::GET, "/catalog/categories", None, Value::Null)
        .await;
    let paused = categories.as_array().unwrap().iter();
    let massage = paused.clone().find(|c| c["id"] == "pijat").unwrap();
    assert_eq!(massage["open"], false);

    let mitra = phone.login("mitra").await;
    let (status, _) = phone
        .call(
            Method::GET,
            "/customer/services",
            Some(&mitra.access),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
