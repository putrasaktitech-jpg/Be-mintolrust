use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use catalog_pricing::wilayah::{self, Place};
use identity::{
    AuthUser,
    addresses::{self, AddressPatch, AddressRow, GeoPoint, LocationChange, NewAddress},
};
use serde::{Deserialize, Deserializer, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

use super::{AppApi, AppJson};

const LABELS: [&str; 3] = ["Rumah", "Kantor", "Lainnya"];
const NOTE_MAX: usize = 120;

/// Dipakai untuk menyimpan dan mengubah: saat mengubah, kolom yang tidak dikirim dibiarkan.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressBody {
    label: Option<String>,
    contact_name: Option<String>,
    address_line: Option<String>,
    #[serde(default, deserialize_with = "sent")]
    address_note: Option<Option<String>>,
    #[serde(default, deserialize_with = "sent")]
    access_note: Option<Option<String>>,
    district_code: Option<String>,
    /// `null` menghapus titik peta.
    #[serde(default, deserialize_with = "sent")]
    location: Option<Option<LatLng>>,
    is_default: Option<bool>,
}

/// Membedakan kolom yang dikirim `null` dari kolom yang tidak dikirim.
fn sent<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct LatLng {
    lat: f64,
    lng: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressDto {
    id: Uuid,
    label: String,
    contact_name: String,
    address_line: String,
    address_note: Option<String>,
    access_note: Option<String>,
    is_default: bool,
    location: Option<LatLng>,
    province: Option<Place>,
    regency: Option<Place>,
    district: Option<Place>,
}

pub async fn list(State(state): State<AppApi>, user: AuthUser) -> AppResult<Json<Vec<AddressDto>>> {
    let rows = addresses::list_addresses(state.pool(), user.account_id).await?;
    rows.into_iter()
        .map(to_dto)
        .collect::<AppResult<_>>()
        .map(Json)
}

pub async fn create(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<AddressBody>,
) -> AppResult<(StatusCode, Json<AddressDto>)> {
    let patch = body.into_patch()?;
    let (Some(label), Some(contact_name), Some(address_line), Some(district_code)) = (
        patch.label,
        patch.contact_name,
        patch.address_line,
        patch.district_code,
    ) else {
        return Err(invalid("Nama, alamat, dan kecamatan wajib diisi."));
    };
    let row = addresses::save_address(
        state.pool(),
        user.account_id,
        &NewAddress {
            label,
            contact_name,
            address_line,
            address_note: patch.address_note.unwrap_or_default(),
            access_note: patch.access_note.unwrap_or_default(),
            district_code,
            location: patch.location,
            is_default: patch.make_default,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(to_dto(row)?)))
}

pub async fn update(
    State(state): State<AppApi>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<AddressBody>,
) -> AppResult<Json<AddressDto>> {
    let patch = body.into_patch()?;
    let row = addresses::update_address(state.pool(), user.account_id, id, &patch).await?;
    to_dto(row).map(Json)
}

pub async fn make_default(
    State(state): State<AppApi>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<AddressDto>> {
    let patch = AddressPatch {
        make_default: true,
        ..AddressPatch::default()
    };
    let row = addresses::update_address(state.pool(), user.account_id, id, &patch).await?;
    to_dto(row).map(Json)
}

pub async fn remove(
    State(state): State<AppApi>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    addresses::delete_address(state.pool(), user.account_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl AddressBody {
    fn into_patch(self) -> AppResult<AddressPatch> {
        if let Some(label) = &self.label
            && !LABELS.contains(&label.as_str())
        {
            return Err(invalid("Label alamat tidak dikenal."));
        }
        if let Some(code) = &self.district_code
            && wilayah::find_district(code)?.is_none()
        {
            return Err(invalid("Kecamatan tidak ditemukan."));
        }
        let location = match self.location {
            None => LocationChange::Keep,
            Some(None) => LocationChange::Clear,
            Some(Some(p)) if in_indonesia(p) => LocationChange::Set(GeoPoint {
                lat: p.lat,
                lng: p.lng,
            }),
            Some(Some(_)) => return Err(invalid("Titik lokasi di luar Indonesia.")),
        };
        Ok(AddressPatch {
            label: self.label,
            contact_name: text(self.contact_name, 2, 60, "Nama penerima 2–60 karakter.")?,
            address_line: text(self.address_line, 5, 200, "Alamat 5–200 karakter.")?,
            address_note: note(self.address_note)?,
            access_note: note(self.access_note)?,
            district_code: self.district_code,
            location,
            make_default: self.is_default == Some(true),
        })
    }
}

fn text(value: Option<String>, min: usize, max: usize, message: &str) -> AppResult<Option<String>> {
    let Some(value) = value.map(|v| v.trim().to_owned()) else {
        return Ok(None);
    };
    if !(min..=max).contains(&value.chars().count()) {
        return Err(invalid(message));
    }
    Ok(Some(value))
}

fn note(value: Option<Option<String>>) -> AppResult<Option<String>> {
    let value = value.map(Option::unwrap_or_default);
    text(value, 0, NOTE_MAX, "Catatan maksimal 120 karakter.")
}

fn in_indonesia(p: LatLng) -> bool {
    (-11.5..=6.5).contains(&p.lat) && (94.5..=141.5).contains(&p.lng)
}

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.to_owned())
}

fn to_dto(row: AddressRow) -> AppResult<AddressDto> {
    let place = wilayah::find_district(&row.district_code)?;
    let (province, regency, district) = match place {
        Some(p) => (Some(p.province), Some(p.regency), Some(p.district)),
        None => (None, None, None),
    };
    Ok(AddressDto {
        id: row.id,
        label: row.label,
        contact_name: row.contact_name,
        address_line: row.address_line,
        address_note: Some(row.address_note).filter(|v| !v.is_empty()),
        access_note: Some(row.access_note).filter(|v| !v.is_empty()),
        is_default: row.is_default,
        location: row.lat.zip(row.lng).map(|(lat, lng)| LatLng { lat, lng }),
        province,
        regency,
        district,
    })
}
