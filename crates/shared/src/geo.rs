use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LatLng {
    pub lat: f64,
    pub lng: f64,
}

const EARTH_RADIUS_KM: f64 = 6371.0;
/// Jalan kota jarang lurus dan padat: jarak garis lurus x 1,4 pada sekitar 20 km/jam.
const ROAD_FACTOR: f64 = 1.4;
const CITY_KMH: f64 = 20.0;
/// Sekitar 550 m; titik perkiraan paling jauh sekitar 400 m dari alamat sebenarnya.
const APPROX_GRID_DEG: f64 = 0.005;

impl LatLng {
    fn raw_km(self, other: Self) -> f64 {
        let d_lat = (other.lat - self.lat).to_radians();
        let d_lng = (other.lng - self.lng).to_radians();
        let h = (d_lat / 2.0).sin().powi(2)
            + self.lat.to_radians().cos()
                * other.lat.to_radians().cos()
                * (d_lng / 2.0).sin().powi(2);
        2.0 * EARTH_RADIUS_KM * h.sqrt().min(1.0).asin()
    }

    /// Jarak garis lurus, dibulatkan 0,1 km.
    #[must_use]
    pub fn distance_km(self, other: Self) -> f64 {
        (self.raw_km(other) * 10.0).round() / 10.0
    }

    #[must_use]
    pub fn distance_meters(self, other: Self) -> f64 {
        (self.raw_km(other) * 1000.0).round()
    }

    /// Titik untuk tawaran yang belum diterima. Dibulatkan ke kisi tetap, bukan digeser acak:
    /// geseran acak bisa dirata-ratakan dari beberapa tawaran sampai alamatnya ketahuan.
    #[must_use]
    pub fn approximate(self) -> Self {
        let snap = |deg: f64| {
            ((deg / APPROX_GRID_DEG).round() * APPROX_GRID_DEG * 1000.0).round() / 1000.0
        };
        Self {
            lat: snap(self.lat),
            lng: snap(self.lng),
        }
    }

    /// Kotak kasar wilayah Indonesia; menolak titik nol atau GPS yang jelas salah.
    #[must_use]
    pub fn is_in_indonesia(self) -> bool {
        (-11.5..=6.5).contains(&self.lat) && (94.5..=141.5).contains(&self.lng)
    }
}

/// Perkiraan menit perjalanan dari jarak garis lurus; minimal 1 menit.
#[must_use]
pub fn eta_minutes(km: f64) -> i64 {
    ((km * ROAD_FACTOR / CITY_KMH * 60.0).ceil() as i64).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONAS: LatLng = LatLng {
        lat: -6.1754,
        lng: 106.8272,
    };
    const BLOK_M: LatLng = LatLng {
        lat: -6.2442,
        lng: 106.7989,
    };

    #[test]
    fn distance_and_eta_match_the_app() {
        assert_eq!(MONAS.distance_km(BLOK_M), 8.3);
        assert_eq!(eta_minutes(8.3), 35);
        assert_eq!(eta_minutes(0.0), 1);
        assert_eq!(MONAS.distance_meters(MONAS), 0.0);
    }

    #[test]
    fn approximate_point_hides_the_exact_address() {
        let shown = BLOK_M.approximate();
        assert_eq!(
            shown,
            LatLng {
                lat: -6.245,
                lng: 106.8
            }
        );
        assert!(BLOK_M.distance_meters(shown) <= 400.0);
    }

    #[test]
    fn fake_points_are_outside_indonesia() {
        assert!(MONAS.is_in_indonesia());
        assert!(!LatLng { lat: 0.0, lng: 0.0 }.is_in_indonesia());
    }
}
