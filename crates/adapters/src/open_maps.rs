//! Peta terbuka untuk aplikasi: saran alamat dari Photon dan rute jalan dari OSRM. Tanpa biaya
//! per permintaan; alamat servernya bisa diganti ke server sendiri saat trafik membesar.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult, LatLng};

const TIMEOUT: Duration = Duration::from_millis(3500);
const INDONESIA_BBOX: &str = "94.9,-11.1,141.1,6.1";
const USER_AGENT: &str = "Mintol-api/1.0";
const MAX_HITS: usize = 6;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceHit {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub at: LatLng,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoadRoute {
    pub coordinates: Vec<LatLng>,
    pub distance_meters: i64,
    pub duration_seconds: i64,
    /// `osrm` untuk jalan sebenarnya, `fallback` untuk perkiraan garis lurus.
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct OpenMapsClient {
    client: reqwest::Client,
    photon_url: String,
    osrm_url: String,
}

#[derive(Deserialize)]
struct PhotonReply {
    #[serde(default)]
    features: Vec<PhotonFeature>,
}

#[derive(Deserialize)]
struct PhotonFeature {
    geometry: Geometry<[f64; 2]>,
    #[serde(default)]
    properties: Value,
}

#[derive(Deserialize)]
struct Geometry<T> {
    coordinates: T,
}

#[derive(Deserialize)]
struct OsrmReply {
    #[serde(default)]
    routes: Vec<OsrmRoute>,
}

#[derive(Deserialize)]
struct OsrmRoute {
    distance: f64,
    duration: f64,
    geometry: Geometry<Vec<[f64; 2]>>,
}

impl OpenMapsClient {
    pub fn from_env() -> AppResult<Self> {
        let url = |key: &str, default: &str| {
            std::env::var(key)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| default.to_owned())
                .trim_end_matches('/')
                .to_owned()
        };
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent(USER_AGENT)
                .build()
                .map_err(|err| {
                    AppError::Internal(format!("Gagal membuat HTTP client peta: {err}"))
                })?,
            photon_url: url("PHOTON_BASE_URL", "https://photon.komoot.io"),
            osrm_url: url("OSRM_BASE_URL", "https://router.project-osrm.org"),
        })
    }

    pub async fn search(&self, query: &str, near: Option<LatLng>) -> AppResult<Vec<PlaceHit>> {
        let mut params = vec![
            ("q", query.to_owned()),
            ("limit", MAX_HITS.to_string()),
            ("lang", "default".to_owned()),
            ("bbox", INDONESIA_BBOX.to_owned()),
        ];
        if let Some(at) = near {
            params.push(("lat", format!("{:.2}", at.lat)));
            params.push(("lon", format!("{:.2}", at.lng)));
        }
        let request = self
            .client
            .get(format!("{}/api", self.photon_url))
            .query(&params);
        let reply: PhotonReply = fetch(request, "Photon").await?;
        Ok(to_hits(reply))
    }

    pub async fn route(&self, from: LatLng, to: LatLng) -> AppResult<RoadRoute> {
        let url = format!(
            "{}/route/v1/driving/{},{};{},{}?overview=full&geometries=geojson",
            self.osrm_url, from.lng, from.lat, to.lng, to.lat
        );
        let reply: OsrmReply = fetch(self.client.get(url), "OSRM").await?;
        reply
            .routes
            .into_iter()
            .next()
            .filter(|r| r.geometry.coordinates.len() >= 2)
            .map(|r| RoadRoute {
                coordinates: r
                    .geometry
                    .coordinates
                    .into_iter()
                    .map(|[lng, lat]| LatLng { lat, lng })
                    .collect(),
                distance_meters: r.distance.round() as i64,
                duration_seconds: (r.duration.round() as i64).max(60),
                source: "osrm".to_owned(),
            })
            .ok_or_else(|| AppError::ExternalService("OSRM tidak menemukan rute.".to_owned()))
    }
}

async fn fetch<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
    name: &str,
) -> AppResult<T> {
    let failed = |err: reqwest::Error| AppError::ExternalService(format!("{name} gagal: {err}"));
    request
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?
        .json()
        .await
        .map_err(failed)
}

fn to_hits(reply: PhotonReply) -> Vec<PlaceHit> {
    let mut hits: Vec<PlaceHit> = Vec::new();
    for feature in reply.features {
        let read = |key: &str| match &feature.properties[key] {
            Value::String(s) => s.trim().to_owned(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if !matches!(read("countrycode").as_str(), "" | "ID") {
            continue;
        }
        let street = format!("{} {}", read("street"), read("housenumber"))
            .trim()
            .to_owned();
        let title = first_filled(read("name"), street.clone());
        if title.is_empty() {
            continue;
        }
        let mut parts: Vec<String> = Vec::new();
        for part in [
            street,
            read("locality"),
            read("district"),
            first_filled(read("city"), read("county")),
            read("state"),
        ] {
            if !part.is_empty()
                && part != title
                && !is_neighbourhood_code(&part)
                && !parts.contains(&part)
            {
                parts.push(part);
            }
        }
        let subtitle = parts.join(", ");
        if hits
            .iter()
            .any(|h| h.title == title && h.subtitle == subtitle)
        {
            continue;
        }
        let [lng, lat] = feature.geometry.coordinates;
        hits.push(PlaceHit {
            id: first_filled(
                format!("{}{}", read("osm_type"), read("osm_id")),
                format!("{title}|{subtitle}"),
            ),
            title,
            subtitle,
            at: LatLng { lat, lng },
        });
    }
    hits
}

fn first_filled(first: String, second: String) -> String {
    if first.is_empty() { second } else { first }
}

/// "RT 03" dan "RW 5" tidak membantu mengenali tempat.
fn is_neighbourhood_code(part: &str) -> bool {
    let lower = part.to_lowercase();
    lower
        .strip_prefix("rt")
        .or_else(|| lower.strip_prefix("rw"))
        .map(|rest| rest.trim_start_matches('.').trim())
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_readable_and_not_repeated() {
        let place = |name: &str, country: &str| {
            serde_json::json!({
                "geometry": { "coordinates": [106.84, -6.22] },
                "properties": {
                    "name": name, "countrycode": country, "locality": "RT 03",
                    "district": "Tebet", "city": "Jakarta Selatan", "osm_type": "W", "osm_id": 7
                }
            })
        };
        let reply = serde_json::from_value(serde_json::json!({
            "features": [place("Pasar", "ID"), place("Pasar", "ID"), place("Market", "SG")]
        }))
        .unwrap();
        let hits = to_hits(reply);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subtitle, "Tebet, Jakarta Selatan");
        assert_eq!(hits[0].id, "W7");
        assert_eq!(hits[0].at.lat, -6.22);
    }
}
