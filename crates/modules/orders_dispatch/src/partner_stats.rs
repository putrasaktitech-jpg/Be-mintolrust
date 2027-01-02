//! Ringkasan kerja mitra: upah, tantangan pekanan, dan jam ramai di kecamatannya.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, Utc};
use serde::Serialize;
use shared::{AppError, AppResult, Rupiah};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{details::partner_rating, schedule::local_time};

pub const QUEST_TARGET_JOBS: i64 = 5;
/// Minimal sekian pelanggan berbeda, supaya tidak bisa dicapai dengan satu akun teman.
pub const QUEST_MIN_CUSTOMERS: i64 = 3;
pub const QUEST_MIN_RATING: f64 = 4.7;
pub const QUEST_FREE_PAYOUTS: i64 = 3;
const STATS_DAYS: i64 = 30;
const PEAK_MIN_ORDERS: usize = 5;
const HISTORY_LIMIT: i64 = 50;
/// Hari pada saldo dan pekan tantangan memakai WIB untuk semua mitra.
const WIB_HOURS: i64 = 7;

fn wib_date(at: DateTime<Utc>) -> NaiveDate {
    (at + Duration::hours(WIB_HOURS)).date_naive()
}

fn wib_midnight(date: NaiveDate) -> DateTime<Utc> {
    date.and_time(NaiveTime::MIN).and_utc() - Duration::hours(WIB_HOURS)
}

/// Senin 00.00 WIB.
#[must_use]
pub fn week_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let today = wib_date(now);
    wib_midnight(today - Duration::days(i64::from(today.weekday().num_days_from_monday())))
}

fn round_rating(stars: f64) -> f64 {
    (stars * 10.0).round() / 10.0
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeeklyQuest {
    pub title: &'static str,
    pub reward_label: String,
    pub completed_jobs: i64,
    pub target_jobs: i64,
    pub unique_customers: i64,
    pub min_customers: i64,
    pub min_rating: f64,
    pub current_rating: Option<f64>,
    pub rating_met: bool,
    pub achieved: bool,
    pub free_payouts_remaining: i64,
    pub days_left: i64,
}

/// Pekerjaan lunas pekan ini, dihitung sekali untuk ringkasan, saldo, dan tarik saldo.
#[derive(Debug, Clone, Copy)]
pub struct WeekProgress {
    pub jobs: i64,
    pub customers: i64,
    pub rating: Option<f64>,
}

impl WeekProgress {
    #[must_use]
    pub fn is_achieved(&self) -> bool {
        self.jobs >= QUEST_TARGET_JOBS
            && self.customers >= QUEST_MIN_CUSTOMERS
            && self.rating.is_none_or(|r| r >= QUEST_MIN_RATING)
    }

    #[must_use]
    pub fn free_payouts_remaining(&self, used: i64) -> i64 {
        if self.is_achieved() {
            (QUEST_FREE_PAYOUTS - used).max(0)
        } else {
            0
        }
    }

    #[must_use]
    pub fn quest(
        &self,
        used_free_payouts: i64,
        payout_fee: Rupiah,
        now: DateTime<Utc>,
    ) -> WeeklyQuest {
        // Hari yang sedang berjalan ikut dihitung.
        let days_left = (week_start(now) + Duration::days(7) - now).num_days() + 1;
        WeeklyQuest {
            title: "Tantangan Pekanan Partner",
            reward_label: format!("Bebas biaya tarik {payout_fee} ({QUEST_FREE_PAYOUTS}×)"),
            completed_jobs: self.jobs.min(QUEST_TARGET_JOBS),
            target_jobs: QUEST_TARGET_JOBS,
            unique_customers: self.customers.min(QUEST_MIN_CUSTOMERS),
            min_customers: QUEST_MIN_CUSTOMERS,
            min_rating: QUEST_MIN_RATING,
            current_rating: self.rating,
            rating_met: self.rating.is_none_or(|r| r >= QUEST_MIN_RATING),
            achieved: self.is_achieved(),
            free_payouts_remaining: self.free_payouts_remaining(used_free_payouts),
            days_left: days_left.min(7),
        }
    }
}

/// Pekerjaan lunas sejak Senin 00.00 WIB.
pub async fn week_progress(
    pool: &PgPool,
    mitra_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<WeekProgress> {
    let (jobs, customers) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(DISTINCT customer_id) FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND status = 'COMPLETED' AND paid_at >= $2",
    )
    .bind(mitra_id)
    .bind(week_start(now))
    .fetch_one(pool)
    .await?;
    let rating = partner_rating(pool, mitra_id).await?;
    Ok(WeekProgress {
        jobs,
        customers,
        rating: rating.map(|r| round_rating(r.average)),
    })
}

/// Angka mentah beranda mitra; "hari ini" mulai tengah malam di kecamatan mitra.
#[derive(Debug, Clone, FromRow)]
struct DayStatsRow {
    earnings: i64,
    completed: i64,
    accepted: i64,
    answered: i64,
    done: i64,
    released: i64,
    today_rating: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct PartnerDay {
    pub earnings_rp: i64,
    pub completed: i64,
    pub acceptance_rate: Option<f64>,
    pub completion_rate: Option<f64>,
    pub rating: Option<f64>,
    pub rating_count: i64,
    pub today_rating: Option<f64>,
    /// Dua jam tersibuk di kecamatan mitra, mis. "09.00–11.00".
    pub peak_window: Option<String>,
}

fn ratio(part: i64, whole: i64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

pub async fn partner_day(
    pool: &PgPool,
    mitra_id: Uuid,
    district_code: &str,
    now: DateTime<Utc>,
) -> AppResult<PartnerDay> {
    let since = now - Duration::days(STATS_DAYS);
    let (today, _) = local_time(now, district_code)?;
    let midnight = crate::schedule::local_midnight(today, district_code)?;
    let row: DayStatsRow = sqlx::query_as(
        "SELECT
            (COALESCE((SELECT SUM(mitra_share_rp) FROM orders_dispatch.orders
                       WHERE mitra_id = $1 AND status = 'COMPLETED' AND paid_at >= $2), 0)
             + COALESCE((SELECT SUM(tip_rp) FROM orders_dispatch.orders
                         WHERE mitra_id = $1 AND tip_paid_at >= $2), 0))::bigint AS earnings,
            (SELECT COUNT(*) FROM orders_dispatch.orders
             WHERE mitra_id = $1 AND status = 'COMPLETED' AND paid_at >= $2) AS completed,
            (SELECT COUNT(*) FROM orders_dispatch.order_offers
             WHERE mitra_id = $1 AND created_at >= $3 AND status = 'ACCEPTED') AS accepted,
            (SELECT COUNT(*) FROM orders_dispatch.order_offers
             WHERE mitra_id = $1 AND created_at >= $3
               AND status IN ('ACCEPTED', 'DECLINED', 'EXPIRED')) AS answered,
            (SELECT COUNT(*) FROM orders_dispatch.orders
             WHERE mitra_id = $1 AND assigned_at >= $3
               AND status IN ('COMPLETED', 'AWAITING_PAYMENT')) AS done,
            (SELECT COUNT(*) FROM orders_dispatch.job_releases
             WHERE mitra_id = $1 AND created_at >= $3) AS released,
            (SELECT AVG(stars)::float8 FROM orders_dispatch.order_ratings
             WHERE mitra_id = $1 AND created_at >= $2) AS today_rating",
    )
    .bind(mitra_id)
    .bind(midnight)
    .bind(since)
    .fetch_one(pool)
    .await?;
    let area_orders: Vec<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT created_at FROM orders_dispatch.orders
         WHERE district_code = $1 AND created_at >= $2 LIMIT 5000",
    )
    .bind(district_code)
    .bind(since)
    .fetch_all(pool)
    .await?;
    let mut hours = Vec::with_capacity(area_orders.len());
    for at in area_orders {
        hours.push(local_time(at, district_code)?.1);
    }
    let rating = partner_rating(pool, mitra_id).await?;
    Ok(PartnerDay {
        earnings_rp: row.earnings,
        completed: row.completed,
        acceptance_rate: ratio(row.accepted, row.answered),
        completion_rate: ratio(row.done, row.done + row.released),
        rating: rating.as_ref().map(|r| round_rating(r.average)),
        rating_count: rating.as_ref().map_or(0, |r| r.count),
        today_rating: row.today_rating.map(round_rating),
        peak_window: busiest_window(&hours),
    })
}

/// Dua jam tersibuk mulai antara jam 8 dan 18; `None` bila pesanannya masih sedikit.
fn busiest_window(hours: &[i32]) -> Option<String> {
    if hours.len() < PEAK_MIN_ORDERS {
        return None;
    }
    let count = |hour: i32| hours.iter().filter(|h| **h == hour).count();
    // Seri: pilih yang jam pertamanya lebih ramai, lalu yang lebih pagi.
    let (score, _, start) = (8..=18)
        .map(|h| (count(h) + count(h + 1), count(h), -h))
        .max()?;
    (score > 0).then(|| format!("{:02}.00–{:02}.00", -start, -start + 2))
}

#[derive(Debug, Clone, FromRow)]
pub struct PaidJobRow {
    pub id: Uuid,
    pub code: String,
    pub service_code: String,
    pub units: i32,
    pub contact_name: String,
    /// Upah ditambah tip yang sudah dibayar.
    pub amount_rp: i64,
    pub tip_rp: i64,
    pub paid_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DayEarning {
    pub date: NaiveDate,
    pub amount: i64,
    pub jobs: i64,
}

pub async fn list_paid_jobs(pool: &PgPool, mitra_id: Uuid) -> AppResult<Vec<PaidJobRow>> {
    let rows = sqlx::query_as(
        "SELECT id, code, service_code, units, contact_name, paid_at,
                mitra_share_rp + CASE WHEN tip_paid_at IS NULL THEN 0 ELSE tip_rp END AS amount_rp,
                CASE WHEN tip_paid_at IS NULL THEN 0 ELSE tip_rp END AS tip_rp
         FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND status = 'COMPLETED' AND paid_at IS NOT NULL
         ORDER BY paid_at DESC LIMIT $2",
    )
    .bind(mitra_id)
    .bind(HISTORY_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Tujuh hari terakhir (WIB) termasuk hari ini, yang terlama lebih dulu.
pub async fn last_seven_days(
    pool: &PgPool,
    mitra_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<Vec<DayEarning>> {
    let first = wib_date(now) - Duration::days(6);
    let rows: Vec<(NaiveDate, i64, i64)> = sqlx::query_as(
        "SELECT (paid_at AT TIME ZONE 'Asia/Jakarta')::date,
                SUM(mitra_share_rp
                    + CASE WHEN tip_paid_at IS NULL THEN 0 ELSE tip_rp END)::bigint,
                COUNT(*)
         FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND status = 'COMPLETED' AND paid_at >= $2
         GROUP BY 1",
    )
    .bind(mitra_id)
    .bind(wib_midnight(first))
    .fetch_all(pool)
    .await?;
    Ok((0..7)
        .map(|i| {
            let date = first + Duration::days(i);
            let found = rows.iter().find(|(day, ..)| *day == date);
            DayEarning {
                date,
                amount: found.map_or(0, |(_, amount, _)| *amount),
                jobs: found.map_or(0, |(_, _, jobs)| *jobs),
            }
        })
        .collect())
}

/// Upah pekerjaan selesai yang belum dibayar pelanggan.
pub async fn unpaid_wages(pool: &PgPool, mitra_id: Uuid) -> AppResult<i64> {
    let total: Option<i64> = sqlx::query_scalar(
        "SELECT SUM(mitra_share_rp)::bigint FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND status = 'AWAITING_PAYMENT'",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await
    .map_err(AppError::from)?;
    Ok(total.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    #[test]
    fn week_starts_on_monday_in_jakarta() {
        // Minggu 23.30 WIB masih pekan lama; Senin 00.30 WIB sudah pekan baru.
        assert_eq!(
            week_start(at("2027-01-03T16:30:00Z")),
            at("2026-12-27T17:00:00Z")
        );
        assert_eq!(
            week_start(at("2027-01-03T17:30:00Z")),
            at("2027-01-03T17:00:00Z")
        );
    }

    #[test]
    fn quest_needs_jobs_customers_and_rating() {
        let now = at("2027-01-06T05:00:00Z");
        let full = WeekProgress {
            jobs: 6,
            customers: 3,
            rating: Some(4.7),
        };
        let quest = full.quest(1, Rupiah(2_500), now);
        assert!(quest.achieved && quest.rating_met);
        assert_eq!((quest.completed_jobs, quest.free_payouts_remaining), (5, 2));
        assert_eq!(quest.days_left, 5);
        assert_eq!(full.free_payouts_remaining(9), 0);
        for short in [
            WeekProgress { jobs: 4, ..full },
            WeekProgress {
                customers: 2,
                ..full
            },
            WeekProgress {
                rating: Some(4.6),
                ..full
            },
        ] {
            assert_eq!(short.free_payouts_remaining(0), 0);
        }
        // Mitra baru yang belum dinilai tidak dihalangi.
        assert!(
            WeekProgress {
                rating: None,
                ..full
            }
            .is_achieved()
        );
    }

    #[test]
    fn busiest_window_prefers_the_busier_first_hour() {
        assert_eq!(busiest_window(&[9, 9, 9, 9]), None);
        assert_eq!(
            busiest_window(&[9, 9, 9, 9, 9]).as_deref(),
            Some("09.00–11.00")
        );
        assert_eq!(busiest_window(&[2, 2, 3, 3, 4]), None);
    }
}
