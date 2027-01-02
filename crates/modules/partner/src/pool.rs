//! Mitra yang boleh ditawari satu pekerjaan. Kapan mereka kosong ditentukan `orders_dispatch`.

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use shared::{AppResult, LatLng};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

pub const SELFIE_VALID_HOURS: i64 = 12;
/// Posisi mitra lebih tua dari ini tidak dipakai untuk mengurutkan jarak.
pub const POSITION_FRESH_MINUTES: i64 = 60;
/// Mitra di kota sebelah tetap ikut bila posisi terbarunya sedekat ini dari alamat.
const CROSS_CITY_METERS: f64 = 10_000.0;
/// Mitra yang sudah lama tidak membuka aplikasi tidak dihitung bisa datang.
const ACTIVE_DAYS: i64 = 7;
const POOL_LIMIT: i64 = 500;
/// Satu-satunya kategori yang membedakan keahlian menurut varian (tipe AC).
const AC_CATEGORY: &str = "ac";

#[derive(Debug, Clone, Copy)]
pub struct PartnerNeed<'a> {
    pub category: &'a str,
    pub service: &'a str,
    pub variant: &'a str,
    pub district_code: &'a str,
    pub location: Option<LatLng>,
    /// `L` atau `P`; kosong = bebas.
    pub gender: Option<&'a str>,
    pub customer_id: Uuid,
}

#[derive(Debug, Clone, FromRow)]
pub struct PoolPartner {
    pub id: Uuid,
    pub district_code: String,
    pub quality_score: i32,
    pub is_online: bool,
    pub last_online_at: Option<DateTime<Utc>>,
    pub last_selfie_at: Option<DateTime<Utc>>,
    /// Hanya terisi bila posisinya masih segar.
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub work_days: Vec<i32>,
    pub work_start: i32,
    pub work_end: i32,
    pub off_from: Option<NaiveDate>,
    pub off_until: Option<NaiveDate>,
}

impl PoolPartner {
    #[must_use]
    pub fn position(&self) -> Option<LatLng> {
        self.lat.zip(self.lng).map(|(lat, lng)| LatLng { lat, lng })
    }

    #[must_use]
    pub fn has_fresh_selfie(&self, now: DateTime<Utc>) -> bool {
        self.last_selfie_at
            .is_some_and(|at| now - at < Duration::hours(SELFIE_VALID_HOURS))
    }

    #[must_use]
    pub fn is_recently_active(&self, now: DateTime<Utc>) -> bool {
        self.is_online
            || self
                .last_online_at
                .is_some_and(|at| now - at <= Duration::days(ACTIVE_DAYS))
    }

    /// Jendela kunjungan (jam setempat) masuk jam kerjanya dan tidak di masa libur.
    #[must_use]
    pub fn works_at(&self, date: NaiveDate, start_hour: i32, end_hour: i32) -> bool {
        let is_off = matches!((self.off_from, self.off_until),
            (Some(from), Some(until)) if from <= date && date <= until);
        let weekday = date.weekday().number_from_monday() as i32;
        !is_off
            && self.work_days.contains(&weekday)
            && self.work_start <= start_hour
            && self.work_end >= end_hour
    }
}

/// Kode kabupaten/kota dari kode kecamatan Kemendagri ("31.74.07" -> "31.74").
#[must_use]
pub fn regency_of(district_code: &str) -> &str {
    district_code.get(..5).unwrap_or(district_code)
}

/// Mitra aktif yang menguasai pekerjaan ini di kota yang sama, atau yang posisinya baru saja
/// terlihat dekat: batas kota tidak sama dengan jarak.
pub async fn list_capable_partners(
    pool: &PgPool,
    need: &PartnerNeed<'_>,
) -> AppResult<Vec<PoolPartner>> {
    let rows = sqlx::query_as::<_, PoolPartner>(
        "WITH candidate AS (
             SELECT m.*,
                    CASE WHEN m.located_at > NOW() - make_interval(mins => $9)
                         THEN m.current_location END AS fresh_location
             FROM partner.mitras m
             WHERE m.status = 'ACTIVE'
               AND $1 = ANY(m.categories)
               AND ($1 <> $10 OR $3 = ANY(m.ac_types))
               AND (cardinality(m.services) = 0 OR $2 = ANY(m.services))
               AND ($4::text IS NULL OR m.gender = $4)
               AND m.account_id IS DISTINCT FROM $5
               AND (m.offer_pause_until IS NULL OR m.offer_pause_until <= NOW())
               AND NOT EXISTS (
                   SELECT 1 FROM partner.mitra_services s
                   WHERE s.mitra_id = m.id AND s.service_code = $2
                     AND (s.status = 'REMOVED' OR (s.status = 'PAUSED'
                          AND (s.paused_until IS NULL OR s.paused_until > NOW()))))
         )
         SELECT id, district_code, quality_score, is_online, last_online_at, last_selfie_at,
                ST_Y(fresh_location::geometry) AS lat, ST_X(fresh_location::geometry) AS lng,
                work_days, work_start, work_end, off_from, off_until
         FROM candidate
         WHERE left(district_code, 5) = $6
            OR ($7::float8 IS NOT NULL AND ST_DWithin(
                    fresh_location,
                    ST_SetSRID(ST_MakePoint($8, $7), 4326)::geography,
                    $11))
         ORDER BY last_online_at DESC NULLS LAST
         LIMIT $12",
    )
    .bind(need.category)
    .bind(need.service)
    .bind(need.variant)
    .bind(need.gender)
    .bind(need.customer_id)
    .bind(regency_of(need.district_code))
    .bind(need.location.map(|p| p.lat))
    .bind(need.location.map(|p| p.lng))
    .bind(POSITION_FRESH_MINUTES as i32)
    .bind(AC_CATEGORY)
    .bind(CROSS_CITY_METERS)
    .bind(POOL_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Ada mitra aktif untuk kategori ini di kabupaten/kota itu, entah sedang online atau tidak.
pub async fn is_category_served(
    pool: &PgPool,
    category: &str,
    district_code: &str,
) -> AppResult<bool> {
    let served = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM partner.mitras
             WHERE status = 'ACTIVE' AND $1 = ANY(categories) AND left(district_code, 5) = $2
         )",
    )
    .bind(category)
    .bind(regency_of(district_code))
    .fetch_one(pool)
    .await?;
    Ok(served)
}

/// Mitra aktif di kecamatan: `(sedang online, aktif 7 hari terakhir)`.
pub async fn count_district_partners(pool: &PgPool, district_code: &str) -> AppResult<(i64, i64)> {
    let counts = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE is_online),
                COUNT(*) FILTER (WHERE is_online OR last_online_at > NOW() - make_interval(days => $2))
         FROM partner.mitras
         WHERE status = 'ACTIVE' AND district_code = $1",
    )
    .bind(district_code)
    .bind(ACTIVE_DAYS as i32)
    .fetch_one(pool)
    .await?;
    Ok(counts)
}

/// Data mitra yang tampil ke pelanggan pesanannya.
#[derive(Debug, Clone, FromRow)]
pub struct PartnerCard {
    pub id: Uuid,
    pub account_id: Option<Uuid>,
    pub name: String,
    pub phone_e164: String,
    pub last_selfie_at: Option<DateTime<Utc>>,
    pub last_selfie_media_id: Option<Uuid>,
}

pub async fn list_partner_cards(pool: &PgPool, ids: &[Uuid]) -> AppResult<Vec<PartnerCard>> {
    let rows = sqlx::query_as(
        "SELECT id, account_id, name, phone_e164, last_selfie_at, last_selfie_media_id
         FROM partner.mitras WHERE id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn partner() -> PoolPartner {
        PoolPartner {
            id: Uuid::nil(),
            district_code: "31.74.07".to_owned(),
            quality_score: 100,
            is_online: false,
            last_online_at: None,
            last_selfie_at: None,
            lat: None,
            lng: None,
            work_days: vec![1, 2, 3, 4, 5, 6],
            work_start: 8,
            work_end: 17,
            off_from: None,
            off_until: None,
        }
    }

    #[test]
    fn schedule_respects_days_hours_and_days_off() {
        let monday = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let sunday = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let mut p = partner();
        assert!(p.works_at(monday, 14, 17));
        assert!(!p.works_at(monday, 17, 20));
        assert!(!p.works_at(sunday, 8, 11));

        // Baru satu batas libur yang terisi berarti tidak sedang libur.
        p.off_from = Some(monday);
        assert!(p.works_at(monday, 8, 11));
        p.off_until = Some(monday);
        assert!(!p.works_at(monday, 8, 11));
    }
}
