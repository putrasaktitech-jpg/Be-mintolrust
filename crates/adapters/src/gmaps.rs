//! Adapter proxy Google Maps Platform (`E1-4`):
//! - Places Autocomplete (dengan session token)
//! - Reverse Geocoding
//! - Compute Routes (dengan FieldMask Essentials + hard timeout 5 detik)

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};

use crate::MapsProvider;

pub const PROVIDER: &str = "google_maps";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapPlaceSuggestion {
    pub place_id: String,
    pub description: String,
    pub district_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapReverseResult {
    pub address_line: String,
    pub district_name: Option<String>,
    pub lat: f64,
    pub lng: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapRouteResult {
    pub distance_meters: i64,
    pub duration_seconds: i64,
}

/// Adapter lokal tanpa kuota Google Maps (biaya Rp0 untuk development/test).
#[derive(Debug, Default, Clone)]
pub struct LocalMockMapsProvider;

#[async_trait]
impl MapsProvider for LocalMockMapsProvider {
    fn provider_name(&self) -> &'static str {
        "local_mock_maps"
    }

    async fn autocomplete(
        &self,
        query: &str,
        _session_token: Option<&str>,
    ) -> AppResult<Vec<MapPlaceSuggestion>> {
        let q = query.trim();
        Ok(vec![MapPlaceSuggestion {
            place_id: format!("mock-place-{}", q.len()),
            description: format!("{q}, Kebayoran Baru, Jakarta Selatan"),
            district_hint: Some("Kec. Kebayoran Baru".to_owned()),
        }])
    }

    async fn reverse_geocode(&self, lat: f64, lng: f64) -> AppResult<MapReverseResult> {
        Ok(MapReverseResult {
            address_line: format!("Titik Lokasi ({lat:.5}, {lng:.5}), Jakarta"),
            district_name: Some("Kec. Kebayoran Baru".to_owned()),
            lat,
            lng,
        })
    }

    async fn compute_route(
        &self,
        origin_lat: f64,
        origin_lng: f64,
        dest_lat: f64,
        dest_lng: f64,
    ) -> AppResult<MapRouteResult> {
        let approx_meters = haversine_meters(origin_lat, origin_lng, dest_lat, dest_lng);
        let duration_seconds = (approx_meters / 8).max(60); // ~28 km/jam rata-rata kota
        Ok(MapRouteResult {
            distance_meters: approx_meters,
            duration_seconds,
        })
    }
}

#[derive(Debug, Clone)]
pub struct GoogleMapsClient {
    client: reqwest::Client,
    api_key: String,
}

impl GoogleMapsClient {
    pub fn new(api_key: impl Into<String>) -> AppResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|err| AppError::Internal(format!("Gagal membuat HTTP client Maps: {err}")))?;

        Ok(Self {
            client,
            api_key: api_key.into(),
        })
    }
}

#[derive(Debug, Serialize)]
struct PlacesAutocompleteRequest<'a> {
    input: &'a str,
    #[serde(rename = "includedRegionCodes")]
    included_region_codes: [&'a str; 1],
    #[serde(rename = "sessionToken", skip_serializing_if = "Option::is_none")]
    session_token: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
struct PlacesAutocompleteResponse {
    suggestions: Option<Vec<PlaceSuggestionItem>>,
}

#[derive(Debug, Deserialize)]
struct PlaceSuggestionItem {
    #[serde(rename = "placePrediction")]
    place_prediction: Option<PlacePrediction>,
}

#[derive(Debug, Deserialize)]
struct PlacePrediction {
    #[serde(rename = "placeId")]
    place_id: Option<String>,
    text: Option<PlaceText>,
}

#[derive(Debug, Deserialize)]
struct PlaceText {
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GeocodeResponse {
    results: Option<Vec<GeocodeItem>>,
}

#[derive(Debug, Deserialize)]
struct GeocodeItem {
    formatted_address: Option<String>,
    address_components: Option<Vec<AddressComponent>>,
}

#[derive(Debug, Deserialize)]
struct AddressComponent {
    long_name: String,
    types: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ComputeRoutesRequest {
    origin: WaypointLocation,
    destination: WaypointLocation,
    #[serde(rename = "travelMode")]
    travel_mode: &'static str,
}

#[derive(Debug, Serialize)]
struct WaypointLocation {
    location: LatLngWrapper,
}

#[derive(Debug, Serialize)]
struct LatLngWrapper {
    #[serde(rename = "latLng")]
    lat_lng: LatLngValue,
}

#[derive(Debug, Serialize)]
struct LatLngValue {
    latitude: f64,
    longitude: f64,
}

#[derive(Debug, Deserialize)]
struct ComputeRoutesResponse {
    routes: Option<Vec<ComputedRoute>>,
}

#[derive(Debug, Deserialize)]
struct ComputedRoute {
    #[serde(rename = "distanceMeters")]
    distance_meters: Option<i64>,
    duration: Option<String>,
}

#[async_trait]
impl MapsProvider for GoogleMapsClient {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    async fn autocomplete(
        &self,
        query: &str,
        session_token: Option<&str>,
    ) -> AppResult<Vec<MapPlaceSuggestion>> {
        let resp = self
            .client
            .post("https://places.googleapis.com/v1/places:autocomplete")
            .header("X-Goog-Api-Key", &self.api_key)
            .header(
                "X-Goog-FieldMask",
                "suggestions.placePrediction.placeId,suggestions.placePrediction.text.text",
            )
            .json(&PlacesAutocompleteRequest {
                input: query,
                included_region_codes: ["id"],
                session_token,
            })
            .send()
            .await
            .map_err(|err| AppError::ExternalService(format!("Google Places API gagal: {err}")))?;

        if !resp.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "Google Places API status {}",
                resp.status()
            )));
        }

        let body: PlacesAutocompleteResponse = resp.json().await.map_err(|err| {
            AppError::ExternalService(format!("Respons Google Places tidak valid: {err}"))
        })?;

        let items = body
            .suggestions
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| s.place_prediction)
            .filter_map(|p| {
                let place_id = p.place_id?;
                let description = p.text.and_then(|t| t.text)?;
                Some(MapPlaceSuggestion {
                    place_id,
                    description,
                    district_hint: None,
                })
            })
            .collect();

        Ok(items)
    }

    async fn reverse_geocode(&self, lat: f64, lng: f64) -> AppResult<MapReverseResult> {
        let url = format!(
            "https://maps.googleapis.com/maps/api/geocode/json?latlng={lat},{lng}&language=id&key={}",
            self.api_key
        );

        let resp = self.client.get(&url).send().await.map_err(|err| {
            AppError::ExternalService(format!("Google Geocoding API gagal: {err}"))
        })?;

        if !resp.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "Google Geocoding API status {}",
                resp.status()
            )));
        }

        let body: GeocodeResponse = resp.json().await.map_err(|err| {
            AppError::ExternalService(format!("Respons Google Geocoding tidak valid: {err}"))
        })?;

        let first = body.results.unwrap_or_default().into_iter().next();
        let address_line = first
            .as_ref()
            .and_then(|r| r.formatted_address.clone())
            .unwrap_or_else(|| format!("{lat:.5}, {lng:.5}"));

        let district_name = first.and_then(|r| {
            r.address_components
                .unwrap_or_default()
                .into_iter()
                .find_map(|c| {
                    if c.types.iter().any(|t| t == "administrative_area_level_3") {
                        Some(c.long_name)
                    } else {
                        None
                    }
                })
        });

        Ok(MapReverseResult {
            address_line,
            district_name,
            lat,
            lng,
        })
    }

    async fn compute_route(
        &self,
        origin_lat: f64,
        origin_lng: f64,
        dest_lat: f64,
        dest_lng: f64,
    ) -> AppResult<MapRouteResult> {
        let resp = self
            .client
            .post("https://routes.googleapis.com/directions/v2:computeRoutes")
            .header("X-Goog-Api-Key", &self.api_key)
            .header("X-Goog-FieldMask", "routes.duration,routes.distanceMeters")
            .json(&ComputeRoutesRequest {
                origin: WaypointLocation {
                    location: LatLngWrapper {
                        lat_lng: LatLngValue {
                            latitude: origin_lat,
                            longitude: origin_lng,
                        },
                    },
                },
                destination: WaypointLocation {
                    location: LatLngWrapper {
                        lat_lng: LatLngValue {
                            latitude: dest_lat,
                            longitude: dest_lng,
                        },
                    },
                },
                travel_mode: "DRIVE",
            })
            .send()
            .await
            .map_err(|err| AppError::ExternalService(format!("Google Routes API gagal: {err}")))?;

        if !resp.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "Google Routes API status {}",
                resp.status()
            )));
        }

        let body: ComputeRoutesResponse = resp.json().await.map_err(|err| {
            AppError::ExternalService(format!("Respons Google Routes tidak valid: {err}"))
        })?;

        let route = body
            .routes
            .unwrap_or_default()
            .into_iter()
            .next()
            .ok_or_else(|| AppError::NotFound("Rute tidak ditemukan.".to_owned()))?;

        let distance_meters = route.distance_meters.unwrap_or(0);
        let duration_seconds = route
            .duration
            .as_deref()
            .and_then(|d| d.strip_suffix('s'))
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        Ok(MapRouteResult {
            distance_meters,
            duration_seconds,
        })
    }
}

fn haversine_meters(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> i64 {
    let r = 6_371_000.0_f64;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lng = (lng2 - lng1).to_radians();
    let a = (d_lat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (d_lng / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    (r * c).round() as i64
}
