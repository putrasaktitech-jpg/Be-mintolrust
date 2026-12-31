use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveTime, Utc};
use shared::{AppError, AppResult, Rupiah};

use crate::repo::OrderRow;

pub const CANCEL_FEE_ON_THE_WAY_RP: i64 = 10_000;
pub const CANCEL_FEE_ARRIVED_RP: i64 = 25_000;
pub const ON_THE_WAY_GRACE_MINUTES: i64 = 7;
pub const NO_SHOW_WAIT_MINUTES: i64 = 10;
/// Pesan "Sekarang": mitra dianggap terlambat bila belum tiba sekian lama setelah menerima.
pub const ON_DEMAND_LATE_MINUTES: i64 = 60;
/// Kompensasi mitra yang membatalkan demi keselamatan, sama di jalan maupun di lokasi.
pub const SAFETY_COMPENSATION_RP: i64 = 30_000;
pub const EXTRAS_MIN_RP: i64 = 10_000;
pub const EXTRAS_MAX_RP: i64 = 20_000_000;
pub const MAX_EXTRAS_PER_ORDER: i64 = 10;
pub const EXTRAS_PHOTO_REQUIRED_RP: i64 = 100_000;
pub const EXTRAS_COMMISSION_BPS: i64 = 500; // 5%

pub const MAX_ACTIVE_ORDERS_PER_CUSTOMER: i64 = 3;
/// Kompensasi keselamatan otomatis per mitra per 30 hari; selebihnya ditinjau admin.
pub const AUTO_SAFETY_COMPENSATIONS_PER_30_DAYS: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderTotals {
    pub subtotal_rp: i64,
    pub extras_total_rp: i64,
    pub mitra_share_rp: i64,
    pub locked_total_rp: i64,
}

/// Menghitung ulang nominal order setelah biaya tambahan disetujui.
/// Komisi 5% dihitung dari jumlah semua biaya tambahan, bukan dibulatkan per pengajuan.
/// Jasa inspeksi: biaya cek awal gugur untuk pelanggan, komisi 8% atas biaya cek tetap dipotong.
pub fn compute_totals_after_extra(
    order: &OrderRow,
    extra_rp: i64,
    is_inspection: bool,
) -> AppResult<OrderTotals> {
    let add = |a: i64, b: i64| a.checked_add(b).ok_or(AppError::ArithmeticOverflow);
    let extras_total_rp = add(order.extras_total_rp, extra_rp)?;

    let extras_commission_rp = Rupiah(extras_total_rp)
        .checked_bps_rounded(EXTRAS_COMMISSION_BPS)?
        .as_i64();
    let subtotal_rp = if is_inspection { 0 } else { order.subtotal_rp };
    let mitra_share_rp = add(subtotal_rp, extras_total_rp)?
        .saturating_sub(order.partner_commission_rp)
        .saturating_sub(extras_commission_rp);
    if mitra_share_rp < 0 {
        return Err(AppError::Conflict(
            "Biaya tambahan ini lebih kecil dari potongan biaya cek. Minta mitra mengajukan ulang."
                .to_owned(),
        ));
    }
    let gross = add(add(subtotal_rp, extras_total_rp)?, order.app_fee_rp)?;
    Ok(OrderTotals {
        subtotal_rp,
        extras_total_rp,
        mitra_share_rp,
        locked_total_rp: Rupiah(gross)
            .checked_sub(Rupiah(order.promo_discount_rp))?
            .as_i64(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderStatus {
    Searching,
    Assigned,
    OnTheWay,
    Arrived,
    InProgress,
    AwaitingPayment,
    Completed,
    Cancelled,
    Expired,
}

impl OrderStatus {
    pub fn parse(raw: &str) -> AppResult<Self> {
        match raw {
            "SEARCHING" => Ok(Self::Searching),
            "ASSIGNED" => Ok(Self::Assigned),
            "ON_THE_WAY" => Ok(Self::OnTheWay),
            "ARRIVED" => Ok(Self::Arrived),
            "IN_PROGRESS" => Ok(Self::InProgress),
            "AWAITING_PAYMENT" => Ok(Self::AwaitingPayment),
            "COMPLETED" => Ok(Self::Completed),
            "CANCELLED" => Ok(Self::Cancelled),
            "EXPIRED" => Ok(Self::Expired),
            _ => Err(AppError::Internal(
                "Status order di database tidak dikenali.".to_owned(),
            )),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Searching => "SEARCHING",
            Self::Assigned => "ASSIGNED",
            Self::OnTheWay => "ON_THE_WAY",
            Self::Arrived => "ARRIVED",
            Self::InProgress => "IN_PROGRESS",
            Self::AwaitingPayment => "AWAITING_PAYMENT",
            Self::Completed => "COMPLETED",
            Self::Cancelled => "CANCELLED",
            Self::Expired => "EXPIRED",
        }
    }

    /// Menentukan transisi progres berikutnya dari sisi mitra.
    pub fn next_mitra_step(self) -> AppResult<Self> {
        match self {
            Self::Assigned => Ok(Self::OnTheWay),
            Self::OnTheWay => Ok(Self::Arrived),
            Self::Arrived => Ok(Self::InProgress),
            Self::InProgress => Ok(Self::AwaitingPayment),
            _ => Err(AppError::Conflict(
                "Status pekerjaan saat ini tidak dapat dimajukan.".to_owned(),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisitSlot {
    Asap,
    Pagi,
    Siang,
    Sore,
    Malam,
}

impl VisitSlot {
    pub fn parse(raw: &str) -> AppResult<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "ASAP" => Ok(Self::Asap),
            "PAGI" => Ok(Self::Pagi),
            "SIANG" => Ok(Self::Siang),
            "SORE" => Ok(Self::Sore),
            "MALAM" => Ok(Self::Malam),
            _ => Err(AppError::Validation(
                "Slot kunjungan harus ASAP, PAGI, SIANG, SORE, atau MALAM.".to_owned(),
            )),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asap => "ASAP",
            Self::Pagi => "PAGI",
            Self::Siang => "SIANG",
            Self::Sore => "SORE",
            Self::Malam => "MALAM",
        }
    }
}

/// Menghitung `search_expires_at`:
/// - `ASAP`: 30 menit dari sekarang.
/// - Terjadwal: 3 jam sebelum jendela kunjungan dimulai, menurut jam setempat.
pub fn compute_search_expiry(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
    now: DateTime<Utc>,
) -> AppResult<DateTime<Utc>> {
    let Some(window_start_utc) = visit_window_start(visit_date, slot, district_code)? else {
        return Ok(now + Duration::minutes(30));
    };
    if window_start_utc <= now {
        return Err(AppError::Validation(
            "Jadwal kunjungan yang dipilih sudah terlewat.".to_owned(),
        ));
    }

    let three_hours_before = window_start_utc - Duration::hours(3);
    Ok(three_hours_before.max(now + Duration::minutes(30)))
}

const VISIT_WINDOW_HOURS: i64 = 3;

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

/// Awal jendela kunjungan jam setempat; `None` untuk `ASAP` yang berarti sekarang juga.
pub fn visit_window_start(
    visit_date: NaiveDate,
    slot: VisitSlot,
    district_code: &str,
) -> AppResult<Option<DateTime<Utc>>> {
    let start_hour = match slot {
        VisitSlot::Pagi => 8,
        VisitSlot::Siang => 11,
        VisitSlot::Sore => 14,
        VisitSlot::Malam => 17,
        VisitSlot::Asap => return Ok(None),
    };

    let zone = FixedOffset::east_opt(utc_offset_hours(district_code) * 3600)
        .ok_or_else(|| AppError::Internal("Offset zona waktu tidak valid.".to_owned()))?;
    let start_time = NaiveTime::from_hms_opt(start_hour, 0, 0)
        .ok_or_else(|| AppError::Internal("Jam slot kunjungan tidak valid.".to_owned()))?;
    let local_start = visit_date
        .and_time(start_time)
        .and_local_timezone(zone)
        .single()
        .ok_or_else(|| AppError::Validation("Tanggal kunjungan tidak valid.".to_owned()))?;

    Ok(Some(local_start.with_timezone(&Utc)))
}

/// Mitra terlambat: belum tiba padahal jam kunjungan sudah lewat, atau pesanan "Sekarang" yang
/// sudah lebih dari 60 menit sejak diterima.
fn partner_is_late(order: &OrderRow, now: DateTime<Utc>) -> AppResult<bool> {
    if order.arrived_at.is_some() {
        return Ok(false);
    }
    let slot = VisitSlot::parse(&order.visit_slot)?;
    Ok(
        match visit_window_start(order.visit_date, slot, &order.district_code)? {
            Some(start) => now > start + Duration::hours(VISIT_WINDOW_HOURS),
            None => order
                .assigned_at
                .is_some_and(|at| now - at > Duration::minutes(ON_DEMAND_LATE_MINUTES)),
        },
    )
}

/// Biaya batal dari pelanggan, seluruhnya untuk mitra, dan apakah pembebasan pertama terpakai:
/// - `SEARCHING` / `ASSIGNED`, atau mitra terlambat: Rp0.
/// - `ON_THE_WAY` (>7 menit sejak berangkat): Rp10.000.
/// - `ARRIVED`: Rp25.000.
///
/// `waiver_available` = pelanggan belum pernah memakai pembebasan. Pembatalan yang memang gratis
/// tidak menghabiskan pembebasan itu.
pub fn compute_customer_cancel_fee(
    order: &OrderRow,
    waiver_available: bool,
    now: DateTime<Utc>,
) -> AppResult<(Rupiah, bool)> {
    let fee_rp = match OrderStatus::parse(&order.status)? {
        OrderStatus::Searching | OrderStatus::Assigned => 0,
        OrderStatus::OnTheWay => {
            let past_grace = order
                .departed_at
                .is_some_and(|at| now - at > Duration::minutes(ON_THE_WAY_GRACE_MINUTES));
            if past_grace && !partner_is_late(order, now)? {
                CANCEL_FEE_ON_THE_WAY_RP
            } else {
                0
            }
        }
        OrderStatus::Arrived => CANCEL_FEE_ARRIVED_RP,
        _ => {
            return Err(AppError::Conflict(
                "Pesanan yang sudah dikerjakan atau selesai tidak dapat dibatalkan.".to_owned(),
            ));
        }
    };

    if fee_rp > 0 && waiver_available {
        return Ok((Rupiah::ZERO, true));
    }
    Ok((Rupiah(fee_rp), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mitra_state_machine_progression_is_strict() {
        assert_eq!(
            OrderStatus::Assigned.next_mitra_step().unwrap(),
            OrderStatus::OnTheWay
        );
        assert_eq!(
            OrderStatus::OnTheWay.next_mitra_step().unwrap(),
            OrderStatus::Arrived
        );
        assert_eq!(
            OrderStatus::Arrived.next_mitra_step().unwrap(),
            OrderStatus::InProgress
        );
        assert_eq!(
            OrderStatus::InProgress.next_mitra_step().unwrap(),
            OrderStatus::AwaitingPayment
        );
        assert!(OrderStatus::Searching.next_mitra_step().is_err());
        assert!(OrderStatus::Completed.next_mitra_step().is_err());
    }

    fn order(status: &str, slot: &str) -> OrderRow {
        let now = at(9, 0);
        OrderRow {
            id: uuid::Uuid::nil(),
            code: String::new(),
            customer_id: uuid::Uuid::nil(),
            mitra_id: None,
            preferred_mitra_id: None,
            service_code: String::new(),
            variant_code: String::new(),
            units: 1,
            price_per_unit_rp: 75_000,
            items_json: serde_json::json!([]),
            status: status.to_owned(),
            subtotal_rp: 75_000,
            app_fee_rp: 8_000,
            partner_commission_rp: 6_000,
            promo_discount_rp: 0,
            extras_total_rp: 0,
            locked_total_rp: 83_000,
            mitra_share_rp: 69_000,
            cancellation_fee_rp: 0,
            cancellation_fee_paid_rp: 0,
            cancellation_fee_waived: false,
            safety_compensation_rp: 0,
            tip_rp: 0,
            tip_paid_at: None,
            start_code_4digit: String::new(),
            district_code: "31.74.07".to_owned(),
            visit_date: now.date_naive(),
            visit_slot: slot.to_owned(),
            rescheduled_at: None,
            search_expires_at: now,
            partner_gender: None,
            warranty_until: None,
            assigned_at: Some(now),
            departed_at: Some(now),
            arrived_at: None,
            started_at: None,
            work_done_at: None,
            paid_at: None,
            cancelled_at: None,
            cancelled_by: None,
            wallet_status: "NONE".to_owned(),
            wallet_next_at: None,
            created_at: now,
        }
    }

    /// Jam WIB pada satu hari tetap.
    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(2026, 12, 10)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
            .and_local_timezone(FixedOffset::east_opt(7 * 3600).unwrap())
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn cancellation_fees_respect_grace_period_and_first_waiver() {
        let fee = |status: &str, waiver: bool, now| {
            compute_customer_cancel_fee(&order(status, "ASAP"), waiver, now).unwrap()
        };
        assert_eq!(fee("ASSIGNED", true, at(9, 30)), (Rupiah::ZERO, false));
        // Tepat 7 menit masih gratis dan tidak menghabiskan pembebasan pertama.
        assert_eq!(fee("ON_THE_WAY", true, at(9, 7)), (Rupiah::ZERO, false));
        assert_eq!(fee("ON_THE_WAY", true, at(9, 8)), (Rupiah::ZERO, true));
        assert_eq!(fee("ON_THE_WAY", false, at(9, 8)), (Rupiah(10_000), false));
        assert_eq!(fee("ARRIVED", true, at(9, 8)), (Rupiah::ZERO, true));
        assert_eq!(fee("ARRIVED", false, at(9, 8)), (Rupiah(25_000), false));
    }

    #[test]
    fn cancelling_is_free_when_the_partner_is_late() {
        let fee = |order: &OrderRow, now| compute_customer_cancel_fee(order, false, now).unwrap().0;
        let asap = order("ON_THE_WAY", "ASAP");
        assert_eq!(fee(&asap, at(10, 0)), Rupiah(10_000));
        assert_eq!(fee(&asap, at(10, 1)), Rupiah::ZERO);

        // Jendela PAGI 08.00-11.00 waktu setempat; di Makassar (WITA) berakhir pukul 10.00 WIB.
        let mut morning = order("ON_THE_WAY", "PAGI");
        assert_eq!(fee(&morning, at(11, 0)), Rupiah(10_000));
        assert_eq!(fee(&morning, at(11, 1)), Rupiah::ZERO);
        morning.district_code = "73.71.01".to_owned();
        assert_eq!(fee(&morning, at(10, 0)), Rupiah(10_000));
        assert_eq!(fee(&morning, at(10, 1)), Rupiah::ZERO);

        // Sudah tiba berarti perjalanan mitra sudah terjadi.
        morning.status = "ARRIVED".to_owned();
        morning.arrived_at = Some(at(9, 50));
        assert_eq!(fee(&morning, at(12, 0)), Rupiah(25_000));
    }

    #[test]
    fn extras_commission_is_five_percent_of_the_sum() {
        // Contoh di docs/EKONOMI-MINTOL-2026-12.md: tambahan 250.000 -> bayar 333.000, mitra 306.500.
        let mut row = order("IN_PROGRESS", "ASAP");
        let totals = compute_totals_after_extra(&row, 250_000, false).unwrap();
        assert_eq!(totals.locked_total_rp, 333_000);
        assert_eq!(totals.mitra_share_rp, 306_500);

        // Upah mitra tidak boleh minus: jurnal pelunasannya tidak akan bisa dibukukan.
        let mut pricey_check = row.clone();
        pricey_check.partner_commission_rp = 16_000;
        assert!(compute_totals_after_extra(&pricey_check, 10_000, true).is_err());

        // Dua kali 10.005: 5% dari jumlahnya 1.000,5 -> 1.001, bukan 500 + 500.
        for _ in 0..2 {
            let totals = compute_totals_after_extra(&row, 10_005, false).unwrap();
            row.extras_total_rp = totals.extras_total_rp;
            row.mitra_share_rp = totals.mitra_share_rp;
        }
        assert_eq!(row.mitra_share_rp, 69_000 + 20_010 - 1_001);
    }
}
