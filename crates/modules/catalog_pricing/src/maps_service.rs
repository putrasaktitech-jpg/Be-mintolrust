use std::sync::Arc;

use adapters::{MapPlaceSuggestion, MapsProvider};
use redis::{AsyncCommands, aio::ConnectionManager};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use sqlx::PgPool;
use utoipa::ToSchema;

use crate::repo;

const CACHE_TTL_SEARCH_SECS: u64 = 3600;
const CACHE_TTL_REVERSE_SECS: u64 = 86_400;
const CACHE_TTL_ROUTE_SECS: u64 = 900;

#[derive(Clone)]
pub struct MapsProxyService {
    pub pool: PgPool,
    pub redis: ConnectionManager,
    pub maps: Arc<dyn MapsProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlaceSuggestionDto {
    pub place_id: String,
    pub description: String,
    pub district_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MapsSearchDto {
    pub items: Vec<PlaceSuggestionDto>,
    pub cached: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MapsReverseDto {
    pub address_line: String,
    pub district_name: Option<String>,
    pub district_bps_code: Option<String>,
    pub lat: f64,
    pub lng: f64,
    pub cached: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MapsRouteDto {
    pub distance_meters: i64,
    pub duration_seconds: i64,
    pub cached: bool,
}

impl MapsProxyService {
    pub async fn search_places(
        &self,
        query: &str,
        session_token: Option<&str>,
    ) -> AppResult<MapsSearchDto> {
        let trimmed = query.trim();
        if trimmed.len() < 2 {
            return Err(AppError::Validation(
                "Kata kunci pencarian alamat minimal 2 karakter.".to_owned(),
            ));
        }

        let norm_key = format!(
            "maps:search:{}",
            trimmed
                .to_ascii_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join("_")
        );

        let mut conn = self.redis.clone();
        if let Ok(Some(cached_json)) = conn.get::<_, Option<String>>(&norm_key).await
            && let Ok(items) = serde_json::from_str::<Vec<PlaceSuggestionDto>>(&cached_json)
        {
            return Ok(MapsSearchDto {
                items,
                cached: true,
            });
        }

        let raw_items: Vec<MapPlaceSuggestion> =
            self.maps.autocomplete(trimmed, session_token).await?;
        let items: Vec<PlaceSuggestionDto> = raw_items
            .into_iter()
            .map(|p| PlaceSuggestionDto {
                place_id: p.place_id,
                description: p.description,
                district_hint: p.district_hint,
            })
            .collect();

        if let Ok(payload) = serde_json::to_string(&items) {
            let _: Result<(), _> = conn.set_ex(&norm_key, payload, CACHE_TTL_SEARCH_SECS).await;
        }

        Ok(MapsSearchDto {
            items,
            cached: false,
        })
    }

    pub async fn reverse_geocode(&self, lat: f64, lng: f64) -> AppResult<MapsReverseDto> {
        validate_coords(lat, lng)?;

        let cache_key = format!("maps:rev:{lat:.4}:{lng:.4}");
        let mut conn = self.redis.clone();

        if let Ok(Some(cached_json)) = conn.get::<_, Option<String>>(&cache_key).await
            && let Ok(mut dto) = serde_json::from_str::<MapsReverseDto>(&cached_json)
        {
            dto.cached = true;
            return Ok(dto);
        }

        let res = self.maps.reverse_geocode(lat, lng).await?;
        let matched =
            repo::resolve_district(&self.pool, res.district_name.as_deref(), lat, lng).await?;

        let dto = MapsReverseDto {
            address_line: res.address_line,
            district_name: matched
                .as_ref()
                .map(|d| d.district.clone())
                .or(res.district_name),
            district_bps_code: matched.map(|d| d.bps_code),
            lat: res.lat,
            lng: res.lng,
            cached: false,
        };

        if let Ok(payload) = serde_json::to_string(&dto) {
            let _: Result<(), _> = conn
                .set_ex(&cache_key, payload, CACHE_TTL_REVERSE_SECS)
                .await;
        }

        Ok(dto)
    }

    pub async fn compute_route(
        &self,
        origin_lat: f64,
        origin_lng: f64,
        dest_lat: f64,
        dest_lng: f64,
    ) -> AppResult<MapsRouteDto> {
        validate_coords(origin_lat, origin_lng)?;
        validate_coords(dest_lat, dest_lng)?;

        let cache_key =
            format!("maps:route:{origin_lat:.4},{origin_lng:.4}:{dest_lat:.4},{dest_lng:.4}");
        let mut conn = self.redis.clone();

        if let Ok(Some(cached_json)) = conn.get::<_, Option<String>>(&cache_key).await
            && let Ok(mut dto) = serde_json::from_str::<MapsRouteDto>(&cached_json)
        {
            dto.cached = true;
            return Ok(dto);
        }

        let res = self
            .maps
            .compute_route(origin_lat, origin_lng, dest_lat, dest_lng)
            .await?;

        let dto = MapsRouteDto {
            distance_meters: res.distance_meters,
            duration_seconds: res.duration_seconds,
            cached: false,
        };

        if let Ok(payload) = serde_json::to_string(&dto) {
            let _: Result<(), _> = conn.set_ex(&cache_key, payload, CACHE_TTL_ROUTE_SECS).await;
        }

        Ok(dto)
    }
}

fn validate_coords(lat: f64, lng: f64) -> AppResult<()> {
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lng) {
        return Err(AppError::Validation(
            "Koordinat lintang/bujur tidak valid.".to_owned(),
        ));
    }
    Ok(())
}
