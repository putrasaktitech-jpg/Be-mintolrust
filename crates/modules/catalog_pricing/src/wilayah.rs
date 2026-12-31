//! Provinsi, kabupaten/kota, dan kecamatan seluruh Indonesia dengan kode Kemendagri (`31.74.01`),
//! kode yang sama dengan yang disimpan aplikasi.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};

#[derive(Debug, Deserialize)]
struct Province {
    #[serde(flatten)]
    place: Place,
    regencies: Vec<Regency>,
}

#[derive(Debug, Deserialize)]
struct Regency {
    #[serde(flatten)]
    place: Place,
    districts: Vec<Place>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub code: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistrictPlace {
    pub province: Place,
    pub regency: Place,
    pub district: Place,
}

static PROVINCES: LazyLock<Result<Vec<Province>, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/wilayah.json")).map_err(|err| err.to_string())
});

fn provinces() -> AppResult<&'static [Province]> {
    PROVINCES
        .as_deref()
        .map_err(|err| AppError::Internal(format!("Data wilayah rusak: {err}")))
}

pub fn list_provinces() -> AppResult<Vec<Place>> {
    Ok(provinces()?.iter().map(|p| p.place.clone()).collect())
}

pub fn list_regencies(province_code: &str) -> AppResult<Vec<Place>> {
    provinces()?
        .iter()
        .find(|p| p.place.code == province_code)
        .map(|p| p.regencies.iter().map(|r| r.place.clone()).collect())
        .ok_or_else(|| AppError::NotFound("Provinsi tidak ditemukan.".to_owned()))
}

pub fn list_districts(regency_code: &str) -> AppResult<Vec<Place>> {
    provinces()?
        .iter()
        .flat_map(|p| &p.regencies)
        .find(|r| r.place.code == regency_code)
        .map(|r| r.districts.clone())
        .ok_or_else(|| AppError::NotFound("Kabupaten/kota tidak ditemukan.".to_owned()))
}

pub fn find_district(district_code: &str) -> AppResult<Option<DistrictPlace>> {
    for province in provinces()? {
        for regency in &province.regencies {
            if let Some(district) = regency.districts.iter().find(|d| d.code == district_code) {
                return Ok(Some(DistrictPlace {
                    province: province.place.clone(),
                    regency: regency.place.clone(),
                    district: district.clone(),
                }));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_country_is_loaded_and_codes_resolve() {
        assert_eq!(list_provinces().unwrap().len(), 38);
        let place = find_district("31.74.01").unwrap().unwrap();
        assert_eq!(place.province.code, "31");
        assert_eq!(place.regency.code, "31.74");
        assert!(list_districts("31.74").unwrap().contains(&place.district));
        assert!(find_district("99.99.99").unwrap().is_none());
        assert!(list_regencies("99").is_err());
    }
}
