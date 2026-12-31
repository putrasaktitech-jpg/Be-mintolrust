#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{sync::Arc, time::Duration};

use adapters::LogPushProvider;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use catalog_pricing::CatalogService;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use identity::JwtKeys;
use orders_dispatch::OrdersService;
use realtime_comms::{RealtimeHub, RealtimeService, router};
use serde_json::{Value, json};
use shared::AppConfig;
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use tokio::net::TcpListener;
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMsg};
use tower::ServiceExt;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

async fn setup_nodes() -> (
    Router,
    Arc<RealtimeService>,
    Arc<RealtimeService>,
    PgPool,
    JwtKeys,
) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib tersedia");
    let redis_url = config.redis_url.expect("REDIS_URL wajib tersedia");

    let pool = PgPoolOptions::new()
        .max_connections(10)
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

    let redis_client = redis::Client::open(redis_url.as_str()).unwrap();
    let redis_mgr = redis::aio::ConnectionManager::new(redis_client.clone())
        .await
        .unwrap();

    let hub_a = RealtimeHub::new(redis_client.clone(), redis_mgr.clone());
    let ready_a = hub_a.spawn_pubsub_listener();

    let hub_b = RealtimeHub::new(redis_client, redis_mgr);
    let ready_b = hub_b.spawn_pubsub_listener();

    tokio::time::timeout(Duration::from_secs(5), ready_a)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), ready_b)
        .await
        .unwrap()
        .unwrap();

    let svc_a = Arc::new(RealtimeService {
        pool: pool.clone(),
        hub: hub_a,
        push: Arc::new(LogPushProvider),
    });
    let svc_b = Arc::new(RealtimeService {
        pool: pool.clone(),
        hub: hub_b,
        push: Arc::new(LogPushProvider),
    });

    let jwt = JwtKeys::generate_ephemeral().unwrap();
    let orders_svc = Arc::new(OrdersService {
        pool: pool.clone(),
        catalog: CatalogService { pool: pool.clone() },
    });

    let app_a = Router::new().nest(
        "/v1",
        router(Arc::clone(&svc_a), jwt.clone())
            .merge(orders_dispatch::router(orders_svc, jwt.clone())),
    );

    (app_a, svc_a, svc_b, pool, jwt)
}

async fn seed_order_with_assigned_mitra(
    app: &Router,
    pool: &PgPool,
    jwt: &JwtKeys,
) -> (Uuid, Uuid, Uuid, String, String) {
    let customer_id = Uuid::new_v4();
    let cust_tok = jwt
        .sign_access_token(customer_id, "CUSTOMER", "customer")
        .unwrap();

    let mitra_account_id = Uuid::new_v4();
    let mitra_id = Uuid::new_v4();
    let suffix = mitra_id.as_u128() % 900_000_000;
    let phone = format!("+6282{suffix:09}");
    let mitra_tok = jwt
        .sign_access_token(mitra_account_id, "MITRA", "mitra")
        .unwrap();

    sqlx::query(
        "INSERT INTO partner.mitras (
            id, phone_e164, account_id, name, gender, status, quality_score,
            categories, services, work_days, work_start, work_end, is_online,
            district_code, current_location, last_selfie_at
         ) VALUES (
            $1, $2, $3, 'Mitra Realtime', 'L', 'ACTIVE', 100,
            ARRAY['ac_cleaning'], ARRAY['cuci-ac-split'], ARRAY[1,2,3,4,5,6,7], 0, 23, TRUE,
            '31.74.07', ST_SetSRID(ST_MakePoint(106.7989, -6.2442), 4326), NOW()
         )",
    )
    .bind(mitra_id)
    .bind(phone)
    .bind(mitra_account_id)
    .execute(pool)
    .await
    .unwrap();

    let create_req = Request::builder()
        .method(Method::POST)
        .uri("/v1/customer/orders")
        .header("authorization", format!("Bearer {cust_tok}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "service_code": "cuci-ac-split",
                "variant_code": "0.5-1pk",
                "units": 1,
                "preferred_mitra_id": mitra_id,
                "district_code": "31.74.07",
                "lat": -6.2442,
                "lng": 106.7989,
                "visit_date": Utc::now().date_naive().to_string(),
                "visit_slot": "ASAP"
            }))
            .unwrap(),
        ))
        .unwrap();
    let create_res = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(create_res.status(), StatusCode::CREATED);
    let body_bytes = to_bytes(create_res.into_body(), 1024 * 1024).await.unwrap();
    let ord: Value = serde_json::from_slice(&body_bytes).unwrap();
    let order_id = Uuid::parse_str(ord["id"].as_str().unwrap()).unwrap();

    let offer_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM orders_dispatch.order_offers WHERE order_id = $1 AND mitra_id = $2",
    )
    .bind(order_id)
    .bind(mitra_id)
    .fetch_one(pool)
    .await
    .unwrap();

    let acc_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/mitra/offers/{offer_id}/accept"))
        .header("authorization", format!("Bearer {mitra_tok}"))
        .body(Body::empty())
        .unwrap();
    let acc_res = app.clone().oneshot(acc_req).await.unwrap();
    assert_eq!(acc_res.status(), StatusCode::OK);

    (order_id, customer_id, mitra_account_id, cust_tok, mitra_tok)
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn websocket_and_redis_pubsub_deliver_gps_and_masked_chat_across_nodes() {
    let (app_a, _svc_a, svc_b, pool, jwt) = setup_nodes().await;
    let (order_id, _customer_id, mitra_account_id, cust_tok, _mitra_tok) =
        seed_order_with_assigned_mitra(&app_a, &pool, &jwt).await;

    // Jalankan server WebSocket nyata pada node A
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app_a).await;
    });

    let ws_url = format!("ws://{addr}/v1/ws?token={cust_tok}");
    let (mut ws_stream, _) = connect_async(&ws_url).await.unwrap();

    // Terima pesan salam connected
    let first = ws_stream.next().await.unwrap().unwrap();
    let first_json: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(first_json["type"], "connected");

    // Customer subscribe room order via WebSocket
    ws_stream
        .send(WsMsg::Text(
            json!({ "action": "subscribe_order", "order_id": order_id })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

    let sub_ack = ws_stream.next().await.unwrap().unwrap();
    let sub_json: Value = serde_json::from_str(sub_ack.to_text().unwrap()).unwrap();
    assert_eq!(sub_json["type"], "subscribed");

    // Node B (instansi terpisah) mengirim update GPS & chat bernomor HP -> harus masuk via Redis Pub/Sub ke Node A WS
    let mitra_auth = identity::AuthUser {
        account_id: mitra_account_id,
        role: "MITRA".to_owned(),
        audience: "mitra".to_owned(),
    };
    svc_b
        .broadcast_gps(
            order_id,
            &mitra_auth,
            realtime_comms::service::GpsLocationInput {
                lat: -6.2401,
                lng: 106.8012,
                heading: Some(90.0),
                speed_kmh: Some(32.5),
            },
        )
        .await
        .unwrap();

    let gps_msg = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let gps_json: Value = serde_json::from_str(gps_msg.to_text().unwrap()).unwrap();
    assert_eq!(gps_json["type"], "gps_update");
    assert_eq!(gps_json["order_id"], order_id.to_string());

    let saved_msg = svc_b
        .send_chat_message(
            order_id,
            &mitra_auth,
            "Pak hubungi WA saya 0812-3456-7890 atau klik https://wa.me/628123",
        )
        .await
        .unwrap();
    assert!(saved_msg.contact_flagged);
    assert!(!saved_msg.body_masked.contains("0812"));
    assert!(!saved_msg.body_masked.contains("wa.me"));

    let chat_ws = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let chat_json: Value = serde_json::from_str(chat_ws.to_text().unwrap()).unwrap();
    assert_eq!(chat_json["type"], "chat_message");
    assert_eq!(chat_json["message"]["contact_flagged"], true);

    server_task.abort();
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn rest_chat_anti_idor_blocks_outsider_and_stores_notification() {
    let (app_a, svc_a, _svc_b, pool, jwt) = setup_nodes().await;
    let (order_id, customer_id, _mitra_account_id, cust_tok, mitra_tok) =
        seed_order_with_assigned_mitra(&app_a, &pool, &jwt).await;

    let outsider_tok = jwt
        .sign_access_token(Uuid::new_v4(), "CUSTOMER", "customer")
        .unwrap();

    // Pihak ketiga wajib diblokir 403
    let bad_req = Request::builder()
        .method(Method::GET)
        .uri(format!("/v1/orders/{order_id}/messages"))
        .header("authorization", format!("Bearer {outsider_tok}"))
        .body(Body::empty())
        .unwrap();
    let bad_res = app_a.clone().oneshot(bad_req).await.unwrap();
    assert_eq!(bad_res.status(), StatusCode::FORBIDDEN);

    // Mitra kirim pesan normal
    let post_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/orders/{order_id}/messages"))
        .header("authorization", format!("Bearer {mitra_tok}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({ "body": "Saya sedang menuju lokasi ya pak." })).unwrap(),
        ))
        .unwrap();
    let post_res = app_a.clone().oneshot(post_req).await.unwrap();
    assert_eq!(post_res.status(), StatusCode::CREATED);

    // Notifikasi customer tersimpan dan bisa dibaca + ditandai read
    let notif = svc_a
        .notify_account(
            customer_id,
            "customer",
            "Mitra sedang menuju lokasi",
            "Budi berangkat ke alamat Anda",
            "ORDER_ON_THE_WAY",
            json!({ "order_id": order_id }),
        )
        .await
        .unwrap();

    let read_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/notifications/{}/read", notif.id))
        .header("authorization", format!("Bearer {cust_tok}"))
        .body(Body::empty())
        .unwrap();
    let read_res = app_a.oneshot(read_req).await.unwrap();
    assert_eq!(read_res.status(), StatusCode::OK);
}
