use adapters::{PlaceHit, RoadRoute};
use axum::{Json, extract::State};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use shared::{AppResult, LatLng};

use super::{AppApi, AppQuery, orders::invalid};

const SEARCH_CACHE_SECS: u64 = 600;
const ROUTE_CACHE_SECS: u64 = 180;
/// Jalan kota sekitar 1,28 kali garis lurus, ditempuh pada 24 km/jam.
const ROAD_FACTOR: f64 = 1.28;
const CITY_METERS_PER_SECOND: f64 = 6.67;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteQuery {
    from_lat: f64,
    from_lng: f64,
    to_lat: f64,
    to_lng: f64,
}

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
    lat: Option<f64>,
    lng: Option<f64>,
}

#[derive(Serialize)]
pub struct PlacesView {
    items: Vec<PlaceHit>,
}

pub async fn route(
    State(state): State<AppApi>,
    AppQuery(query): AppQuery<RouteQuery>,
) -> AppResult<Json<RoadRoute>> {
    let from = LatLng {
        lat: query.from_lat,
        lng: query.from_lng,
    };
    let to = LatLng {
        lat: query.to_lat,
        lng: query.to_lng,
    };
    if !from.is_in_indonesia() || !to.is_in_indonesia() {
        return Err(invalid("Titik peta tidak valid."));
    }
    let key = format!(
        "app:route:{:.4},{:.4}:{:.4},{:.4}",
        from.lat, from.lng, to.lat, to.lng
    );
    if let Some(route) = cached(&state, &key).await {
        return Ok(Json(route));
    }
    match state.maps.route(from, to).await {
        Ok(route) => {
            remember(&state, &key, &route, ROUTE_CACHE_SECS).await;
            Ok(Json(route))
        }
        Err(err) => {
            tracing::warn!(error = %err, "rute jalan gagal, memakai garis lurus");
            let distance = from.distance_meters(to) * ROAD_FACTOR;
            Ok(Json(RoadRoute {
                coordinates: vec![from, to],
                distance_meters: distance.round() as i64,
                duration_seconds: ((distance / CITY_METERS_PER_SECOND).round() as i64).max(60),
                source: "fallback".to_owned(),
            }))
        }
    }
}

/// Kosong bila layanannya gagal: aplikasi punya pencarian cadangan sendiri.
pub async fn search(
    State(state): State<AppApi>,
    AppQuery(query): AppQuery<SearchQuery>,
) -> AppResult<Json<PlacesView>> {
    let text = query.q.trim().to_lowercase();
    if !(2..=120).contains(&text.chars().count()) {
        return Ok(Json(PlacesView { items: Vec::new() }));
    }
    let near = query
        .lat
        .zip(query.lng)
        .map(|(lat, lng)| LatLng { lat, lng })
        .filter(|at| at.is_in_indonesia());
    let around = near.map_or_else(String::new, |at| format!("{:.2},{:.2}", at.lat, at.lng));
    let key = format!("app:places:{text}:{around}");
    if let Some(items) = cached(&state, &key).await {
        return Ok(Json(PlacesView { items }));
    }
    let items = match state.maps.search(&text, near).await {
        Ok(items) => items,
        Err(err) => {
            tracing::warn!(error = %err, "pencarian alamat gagal");
            Vec::new()
        }
    };
    if !items.is_empty() {
        remember(&state, &key, &items, SEARCH_CACHE_SECS).await;
    }
    Ok(Json(PlacesView { items }))
}

async fn cached<T: DeserializeOwned>(state: &AppApi, key: &str) -> Option<T> {
    let mut redis = state.identity.redis.clone();
    let raw: Option<String> = redis.get(key).await.ok()?;
    serde_json::from_str(&raw?).ok()
}

async fn remember<T: Serialize>(state: &AppApi, key: &str, value: &T, seconds: u64) {
    let mut redis = state.identity.redis.clone();
    if let Ok(raw) = serde_json::to_string(value) {
        let saved: Result<(), redis::RedisError> = redis.set_ex(key, raw, seconds).await;
        if let Err(err) = saved {
            tracing::warn!(error = %err, "cache peta gagal disimpan");
        }
    }
}
