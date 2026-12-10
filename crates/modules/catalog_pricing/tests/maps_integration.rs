#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use adapters::{MapPlaceSuggestion, MapReverseResult, MapRouteResult, MapsProvider};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use catalog_pricing::{MapsProxyService, maps_router};
use serde_json::{Value, json};
use shared::{AppConfig, AppResult};
use sqlx::{migrate::Migrator, postgres::PgPoolOptions};
use tower::ServiceExt;
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

struct CountingMapsProvider {
    hits: Arc<AtomicUsize>,
    district_override: Option<String>,
}

#[async_trait::async_trait]
impl MapsProvider for CountingMapsProvider {
    fn provider_name(&self) -> &'static str {
        "counting_mock_gmaps"
    }

    async fn autocomplete(
        &self,
        query: &str,
        _session_token: Option<&str>,
    ) -> AppResult<Vec<MapPlaceSuggestion>> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(vec![MapPlaceSuggestion {
            place_id: "p1".to_owned(),
            description: format!("{query}, Jakarta"),
            district_hint: self.district_override.clone(),
        }])
    }

    async fn reverse_geocode(&self, lat: f64, lng: f64) -> AppResult<MapReverseResult> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(MapReverseResult {
            address_line: "Jl. Senopati No. 1, Jakarta Selatan".to_owned(),
            district_name: self.district_override.clone(),
            lat,
            lng,
        })
    }

    async fn compute_route(
        &self,
        _origin_lat: f64,
        _origin_lng: f64,
        _dest_lat: f64,
        _dest_lng: f64,
    ) -> AppResult<MapRouteResult> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        Ok(MapRouteResult {
            distance_meters: 4_250,
            duration_seconds: 720,
        })
    }
}

async fn setup_maps_app(
    district_override: Option<String>,
) -> (
    axum::Router,
    Arc<AtomicUsize>,
    redis::aio::ConnectionManager,
) {
    let config = AppConfig::from_env().unwrap();
    let db_url = config.database_url.expect("DATABASE_URL wajib ada");
    let redis_url = config.redis_url.expect("REDIS_URL wajib ada");

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&db_url)
        .await
        .unwrap();
    MIGRATOR.run(&pool).await.unwrap();

    let client = redis::Client::open(redis_url.as_str()).unwrap();
    let redis = redis::aio::ConnectionManager::new(client).await.unwrap();

    let hits = Arc::new(AtomicUsize::new(0));
    let svc = Arc::new(MapsProxyService {
        pool,
        redis: redis.clone(),
        maps: Arc::new(CountingMapsProvider {
            hits: Arc::clone(&hits),
            district_override,
        }),
    });

    (
        axum::Router::new().nest("/v1", maps_router(svc)),
        hits,
        redis,
    )
}

async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (st, val)
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn maps_second_request_served_from_redis_zero_google_hits() {
    let (app, hits, mut redis) = setup_maps_app(Some("Kec. Kebayoran Baru".to_owned())).await;
    let unique_q = format!("Senopati%20{}", &Uuid::new_v4().to_string()[..6]);

    // 1. Search pertama -> hit Google 1x, kedua -> Redis (cached = true, hit tetap 1)
    let (st1, r1) = get_json(&app, &format!("/v1/maps/search?q={unique_q}")).await;
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(r1["cached"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let (st2, r2) = get_json(&app, &format!("/v1/maps/search?q={unique_q}")).await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(r2["cached"], true);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 2. Reverse geocode: cek normalisasi "Kec. Kebayoran Baru" -> bps_code 3171010 + Redis cache!
    // Pakai variasi kecil koordinat unik agar test selalu fresh terhadap Redis
    let offset = (Uuid::new_v4().as_u128() % 900) as f64 / 1_000_000.0;
    let lat = -6.2442 + offset;
    let lng = 106.7989 + offset;

    let rev_key = format!("maps:rev:{lat:.4}:{lng:.4}");
    let route_key = format!("maps:route:{lat:.4},{lng:.4}:-6.2261,106.8510");
    let _: i64 = redis::cmd("DEL")
        .arg(&rev_key)
        .arg(&route_key)
        .query_async(&mut redis)
        .await
        .unwrap();

    let (st_rev1, rev1) = get_json(&app, &format!("/v1/maps/reverse?lat={lat}&lng={lng}")).await;
    assert_eq!(st_rev1, StatusCode::OK);
    assert_eq!(rev1["district_bps_code"], "3171010");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let (st_rev2, rev2) = get_json(&app, &format!("/v1/maps/reverse?lat={lat}&lng={lng}")).await;
    assert_eq!(st_rev2, StatusCode::OK);
    assert_eq!(rev2["cached"], true);
    assert_eq!(rev2["district_bps_code"], "3171010");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 3. Route caching
    let (st_rt1, rt1) = get_json(
        &app,
        &format!(
            "/v1/maps/route?origin_lat={lat}&origin_lng={lng}&dest_lat=-6.2261&dest_lng=106.8510"
        ),
    )
    .await;
    assert_eq!(st_rt1, StatusCode::OK);
    assert_eq!(rt1["cached"], false);
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    let (st_rt2, rt2) = get_json(
        &app,
        &format!(
            "/v1/maps/route?origin_lat={lat}&origin_lng={lng}&dest_lat=-6.2261&dest_lng=106.8510"
        ),
    )
    .await;
    assert_eq!(st_rt2, StatusCode::OK);
    assert_eq!(rt2["cached"], true);
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn reverse_geocode_falls_back_to_postgis_when_district_name_missing() {
    let (app, _, mut redis) = setup_maps_app(None).await;
    // Koordinat dekat Tebet (-6.2261, 106.8510) dengan variasi unik
    let offset = (Uuid::new_v4().as_u128() % 500) as f64 / 1_000_000.0;
    let lat = -6.2261 + offset;
    let lng = 106.8510 + offset;
    let rev_key = format!("maps:rev:{lat:.4}:{lng:.4}");
    let _: i64 = redis::cmd("DEL")
        .arg(&rev_key)
        .query_async(&mut redis)
        .await
        .unwrap();

    let (st, res) = get_json(&app, &format!("/v1/maps/reverse?lat={lat}&lng={lng}")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["district_bps_code"], "3171070");
    assert_eq!(res["district_name"], "Tebet");
}
