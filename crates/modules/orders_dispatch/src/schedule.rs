//! Hari dan jam kunjungan menurut jam setempat di alamat pesanan.

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, Timelike, Utc};
use shared::{AppError, AppResult};

use crate::state_machine::VisitSlot;

pub const VISIT_SLOTS: [VisitSlot; 4] = [
    VisitSlot::Pagi,
    VisitSlot::Siang,
    VisitSlot::Sore,
    VisitSlot::Malam,
];
/// Pelanggan bisa memilih hari ini sampai enam hari ke depan.
pub const BOOKABLE_DAYS: i64 = 7;
const ASAP_SEARCH_MINUTES: i64 = 30;
const SEARCH_STOPS_BEFORE_HOURS: i64 = 3;
/// Sisa jam minimal supaya mitra sempat mengonfirmasi, datang, dan bekerja.
const SLOT_MIN_HOURS_LEFT: i64 = 2;
/// Mitra boleh berangkat paling cepat sekian jam sebelum jendela kunjungan.
const DEPART_LEAD_HOURS: i64 = 2;

/// Selisih jam dari UTC menurut dua digit pertama kode kecamatan (provinsi); tidak dikenal = WIB.
fn utc_offset_hours(district_code: &str) -> i32 {
    match district_code.get(..2) {
        Some("51" | "52" | "53" | "63" | "64" | "65" | "71" | "72" | "73" | "74" | "75" | "76") => {
            8
        }
        Some("81" | "82" | "91" | "92" | "93" | "94" | "95" | "96") => 9,
        _ => 7,
    }
}

fn zone_of(district_code: &str) -> AppResult<FixedOffset> {
    FixedOffset::east_opt(utc_offset_hours(district_code) * 3600)
        .ok_or_else(|| AppError::Internal("Offset zona waktu tidak valid.".to_owned()))
}

#[must_use]
pub fn zone_label(district_code: &str) -> &'static str {
    match utc_offset_hours(district_code) {
        8 => "WITA",
        9 => "WIT",
        _ => "WIB",
    }
}

const DAYS: [&str; 7] = [
    "Senin", "Selasa", "Rabu", "Kamis", "Jumat", "Sabtu", "Minggu",
];
const MONTHS: [&str; 12] = [
    "Januari",
    "Februari",
    "Maret",
    "April",
    "Mei",
    "Juni",
    "Juli",
    "Agustus",
    "September",
    "Oktober",
    "November",
    "Desember",
];

/// "Sabtu, 7 November".
#[must_use]
pub fn day_text(date: NaiveDate) -> String {
    let day = DAYS[date.weekday().num_days_from_monday() as usize];
    format!("{day}, {} {}", date.day(), MONTHS[date.month0() as usize])
}

/// "7 November 2026 pukul 09.05 WITA" di alamat pesanan.
pub fn moment_text(at: DateTime<Utc>, district_code: &str) -> AppResult<String> {
    let local = at.with_timezone(&zone_of(district_code)?);
    Ok(format!(
        "{} pukul {:02}.{:02} {}",
        long_date_text(local.date_naive()),
        local.hour(),
        local.minute(),
        zone_label(district_code)
    ))
}

/// "09.05 WITA" di alamat pesanan.
pub fn local_clock(at: DateTime<Utc>, district_code: &str) -> AppResult<String> {
    let local = at.with_timezone(&zone_of(district_code)?);
    Ok(format!(
        "{:02}.{:02} {}",
        local.hour(),
        local.minute(),
        zone_label(district_code)
    ))
}

/// "7 November 2026".
#[must_use]
pub fn long_date_text(date: NaiveDate) -> String {
    format!(
        "{} {} {}",
        date.day(),
        MONTHS[date.month0() as usize],
        date.year()
    )
}

/// "Sabtu, 7 November · 08.00–11.00"; `None` untuk kunjungan secepatnya.
pub fn visit_text(date: NaiveDate, slot: &str) -> AppResult<Option<String>> {
    let slot = VisitSlot::parse(slot)?;
    Ok(slot
        .hours()
        .map(|_| format!("{} · {}", day_text(date), slot.window())))
}

/// Tanggal dan jam dinding (0-23) di alamat pesanan.
pub fn local_time(now: DateTime<Utc>, district_code: &str) -> AppResult<(NaiveDate, i32)> {
    let local = now.with_timezone(&zone_of(district_code)?);
    Ok((local.date_naive(), local.hour() as i32))
}

/// Awal jendela kunjungan; `None` untuk `ASAP` yang berarti sekarang juga.
/// Tengah malam awal `date` di kecamatan itu.
pub fn local_midnight(date: NaiveDate, district_code: &str) -> AppResult<DateTime<Utc>> {
    let offset = Duration::hours(i64::from(utc_offset_hours(district_code)));
    Ok(date.and_time(chrono::NaiveTime::MIN).and_utc() - offset)
}

pub fn visit_window_start(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
) -> AppResult<Option<DateTime<Utc>>> {
    let Some((start_hour, _)) = slot.hours() else {
        return Ok(None);
    };
    let midnight = visit_date
        .and_time(chrono::NaiveTime::MIN)
        .and_local_timezone(zone_of(district_code)?)
        .single()
        .ok_or_else(|| AppError::Validation("Tanggal kunjungan tidak valid.".to_owned()))?;
    Ok(Some(
        midnight.with_timezone(&Utc) + Duration::hours(i64::from(start_hour)),
    ))
}

pub fn visit_window_end(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
) -> AppResult<Option<DateTime<Utc>>> {
    let length = slot
        .hours()
        .map_or(0, |(start, end)| i64::from(end - start));
    Ok(visit_window_start(visit_date, slot, district_code)?
        .map(|start| start + Duration::hours(length)))
}

/// Jendela kunjungan masih cukup panjang untuk didatangi.
pub fn is_slot_open(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    Ok(visit_window_end(visit_date, slot, district_code)?
        .is_none_or(|end| end - now >= Duration::hours(SLOT_MIN_HOURS_LEFT)))
}

pub fn ensure_visit_bookable(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let (today, hour) = local_time(now, district_code)?;
    if visit_date < today || visit_date >= today + Duration::days(BOOKABLE_DAYS) {
        return Err(AppError::Validation(
            "Pilih tanggal dalam 7 hari ke depan.".to_owned(),
        ));
    }
    if visit_date == today && slot.hours().is_some_and(|(_, end)| hour >= end) {
        return Err(AppError::Validation(
            "Jam itu sudah lewat. Pilih jam lain.".to_owned(),
        ));
    }
    Ok(())
}

/// Batas pencarian mitra: 30 menit, atau untuk kunjungan terjadwal sampai 3 jam sebelum mulai.
pub fn compute_search_expiry(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
    now: DateTime<Utc>,
) -> AppResult<DateTime<Utc>> {
    let soonest = now + Duration::minutes(ASAP_SEARCH_MINUTES);
    Ok(
        visit_window_start(visit_date, slot, district_code)?.map_or(soonest, |start| {
            (start - Duration::hours(SEARCH_STOPS_BEFORE_HOURS)).max(soonest)
        }),
    )
}

/// `None` = boleh berangkat kapan saja (`ASAP`).
pub fn depart_opens_at(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
) -> AppResult<Option<DateTime<Utc>>> {
    Ok(visit_window_start(visit_date, slot, district_code)?
        .map(|start| start - Duration::hours(DEPART_LEAD_HOURS)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const JAKARTA: &str = "31.74.07";
    const JAYAPURA: &str = "91.71.01";

    fn utc(raw: &str) -> DateTime<Utc> {
        raw.parse().unwrap()
    }

    fn date(raw: &str) -> NaiveDate {
        raw.parse().unwrap()
    }

    #[test]
    fn windows_follow_the_local_zone() {
        let day = date("2026-12-10");
        let start = |district| visit_window_start(day, VisitSlot::Pagi, district).unwrap();
        assert_eq!(start(JAKARTA), Some(utc("2026-12-10T01:00:00Z")));
        assert_eq!(start(JAYAPURA), Some(utc("2026-12-09T23:00:00Z")));
        assert_eq!(zone_label(JAYAPURA), "WIT");
        // Pukul 23.30 di Jakarta sudah hari berikutnya di Jayapura.
        let late = utc("2026-12-10T16:30:00Z");
        assert_eq!(local_time(late, JAKARTA).unwrap(), (day, 23));
        assert_eq!(local_time(late, JAYAPURA).unwrap(), (date("2026-12-11"), 1));
    }

    #[test]
    fn only_the_next_seven_days_can_be_booked() {
        let now = utc("2026-12-10T04:30:00Z"); // 11.30 WIB
        let check = |day: &str, slot| ensure_visit_bookable(date(day), slot, JAKARTA, now).is_ok();
        assert!(!check("2026-12-09", VisitSlot::Malam));
        assert!(!check("2026-12-10", VisitSlot::Pagi));
        assert!(check("2026-12-10", VisitSlot::Siang));
        assert!(check("2026-12-16", VisitSlot::Pagi));
        assert!(!check("2026-12-17", VisitSlot::Pagi));
    }

    #[test]
    fn a_slot_closes_two_hours_before_it_ends() {
        let day = date("2026-12-10");
        let open = |now| is_slot_open(day, VisitSlot::Pagi, JAKARTA, now).unwrap();
        assert!(open(utc("2026-12-10T02:00:00Z")));
        assert!(!open(utc("2026-12-10T02:01:00Z")));
    }

    #[test]
    fn search_runs_until_three_hours_before_the_visit() {
        let now = utc("2026-12-09T13:00:00Z");
        let expiry = |slot| compute_search_expiry(date("2026-12-10"), slot, JAKARTA, now).unwrap();
        assert_eq!(expiry(VisitSlot::Sore), utc("2026-12-10T04:00:00Z"));
        assert_eq!(expiry(VisitSlot::Asap), utc("2026-12-09T13:30:00Z"));
    }
}
