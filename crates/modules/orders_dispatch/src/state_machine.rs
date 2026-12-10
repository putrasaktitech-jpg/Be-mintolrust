use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveTime, Utc};
use shared::{AppError, AppResult, Rupiah};

pub const CANCEL_FEE_ON_THE_WAY_RP: i64 = 10_000;
pub const CANCEL_FEE_ARRIVED_RP: i64 = 25_000;
pub const ON_THE_WAY_GRACE_MINUTES: i64 = 7;
pub const NO_SHOW_WAIT_MINUTES: i64 = 10;
pub const EXTRAS_MIN_RP: i64 = 10_000;
pub const EXTRAS_PHOTO_REQUIRED_RP: i64 = 100_000;
pub const EXTRAS_COMMISSION_BPS: i64 = 500; // 5%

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
/// - Terjadwal: 3 jam sebelum jendela kunjungan dimulai (WIB / UTC+7).
pub fn compute_search_expiry(
    visit_date: NaiveDate,
    slot: VisitSlot,
    now: DateTime<Utc>,
) -> AppResult<DateTime<Utc>> {
    if slot == VisitSlot::Asap {
        return Ok(now + Duration::minutes(30));
    }

    let start_hour = match slot {
        VisitSlot::Pagi => 8,
        VisitSlot::Siang => 11,
        VisitSlot::Sore => 14,
        VisitSlot::Malam => 17,
        VisitSlot::Asap => 0,
    };

    let wib = FixedOffset::east_opt(7 * 3600)
        .ok_or_else(|| AppError::Internal("Offset WIB tidak valid.".to_owned()))?;
    let start_time = NaiveTime::from_hms_opt(start_hour, 0, 0)
        .ok_or_else(|| AppError::Internal("Jam slot kunjungan tidak valid.".to_owned()))?;
    let local_start = visit_date
        .and_time(start_time)
        .and_local_timezone(wib)
        .single()
        .ok_or_else(|| AppError::Validation("Tanggal kunjungan tidak valid.".to_owned()))?;

    let window_start_utc = local_start.with_timezone(&Utc);
    if window_start_utc <= now {
        return Err(AppError::Validation(
            "Jadwal kunjungan yang dipilih sudah terlewat.".to_owned(),
        ));
    }

    let three_hours_before = window_start_utc - Duration::hours(3);
    Ok(three_hours_before.max(now + Duration::minutes(15)))
}

/// Menghitung biaya pembatalan pelanggan sesuai aturan state machine:
/// - `SEARCHING` / `ASSIGNED`: Rp0.
/// - `ON_THE_WAY` (>7 menit sejak berangkat): Rp10.000 (bebas untuk pembatalan pertama).
/// - `ARRIVED`: Rp25.000 (bebas untuk pembatalan pertama).
pub fn compute_customer_cancel_fee(
    status: OrderStatus,
    departed_at: Option<DateTime<Utc>>,
    prior_cancellations: i64,
    now: DateTime<Utc>,
) -> AppResult<(Rupiah, bool)> {
    let raw_fee = match status {
        OrderStatus::Searching | OrderStatus::Assigned => return Ok((Rupiah::ZERO, false)),
        OrderStatus::OnTheWay => {
            let past_grace = departed_at
                .is_some_and(|dep| (now - dep) > Duration::minutes(ON_THE_WAY_GRACE_MINUTES));
            if past_grace {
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

    if raw_fee > 0 && prior_cancellations == 0 {
        return Ok((Rupiah::ZERO, true));
    }

    Ok((Rupiah(raw_fee), false))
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

    #[test]
    fn cancellation_fees_respect_grace_period_and_first_waiver() {
        let now = Utc::now();
        let dep_5m = Some(now - Duration::minutes(5));
        let dep_10m = Some(now - Duration::minutes(10));

        // Dalam 7 menit masa tenggang -> Rp0
        assert_eq!(
            compute_customer_cancel_fee(OrderStatus::OnTheWay, dep_5m, 2, now).unwrap(),
            (Rupiah::ZERO, false)
        );
        // Lewat 7 menit -> pertama kali dibebaskan, kedua kali Rp10.000
        assert_eq!(
            compute_customer_cancel_fee(OrderStatus::OnTheWay, dep_10m, 0, now).unwrap(),
            (Rupiah::ZERO, true)
        );
        assert_eq!(
            compute_customer_cancel_fee(OrderStatus::OnTheWay, dep_10m, 1, now).unwrap(),
            (Rupiah(10_000), false)
        );
        // ARRIVED -> kedua kali Rp25.000
        assert_eq!(
            compute_customer_cancel_fee(OrderStatus::Arrived, dep_10m, 1, now).unwrap(),
            (Rupiah(25_000), false)
        );
    }
}
