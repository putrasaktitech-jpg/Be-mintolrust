//! Skor mutu mitra dari pekerjaan terakhirnya, dan catatan yang dipakai `partner` untuk memutus
//! sanksi. Hitungannya rasio, supaya mitra yang rajin tidak rugi.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use partner::{
    offer_penalties::{self, OfferRecord, RECENT_RELEASE_DAYS, judge_offers},
    service_quality::{
        NEW_PARTNER_SCORE, ServiceRecord, find_standing, judge_service, save_quality_score,
    },
    shift::RETRAIN_BELOW_SCORE,
};
use serde::Serialize;
use shared::AppResult;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{schedule::visit_window_end, state_machine::VisitSlot};

pub const WINDOW_DAYS: i64 = 60;
const WINDOW_JOBS: i64 = 30;
/// Di bawah ini mitra masih dianggap baru dan belum dinilai.
const MIN_JOBS: usize = 3;
const GOOD_SCORE: i32 = 85;
const GOOD_RATING: f64 = 4.6;
const RATING_WINDOW: i64 = 20;
const MIN_RATINGS: i64 = 10;
const WATCHED_ORDERS: i64 = 3;
const BAD_STARS: i32 = 2;

#[derive(Debug, Clone, Default)]
struct Stats {
    jobs: usize,
    ratings: Vec<i32>,
    /// Pesanan yang hasilnya dikeluhkan pelanggan atau diklaim garansinya.
    problem_orders: usize,
    releases: i64,
    late_arrivals: usize,
    photos_judged: i64,
    photos_failed: i64,
    /// Laporan kerusakan yang didiamkan sampai lewat batas waktunya.
    ignored_damage: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Deduction {
    pub key: &'static str,
    pub points: i32,
    pub tip: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quality {
    pub score: i32,
    pub level: &'static str,
    /// Terbesar lebih dulu.
    pub deductions: Vec<Deduction>,
    pub jobs: usize,
}

fn score(s: &Stats) -> Quality {
    if s.jobs < MIN_JOBS {
        return Quality {
            score: NEW_PARTNER_SCORE,
            level: "baru",
            deductions: Vec::new(),
            jobs: s.jobs,
        };
    }
    let jobs = s.jobs as f64;
    let mut deductions = Vec::new();
    let mut deduct = |key, points: f64, max: f64, tip: String| {
        let points = points.clamp(0.0, max).round() as i32;
        if points > 0 {
            deductions.push(Deduction { key, points, tip });
        }
    };
    deduct(
        "hasil",
        s.problem_orders as f64 / jobs * 80.0,
        25.0,
        format!(
            "{} dari {} pekerjaan ada catatan hasil/garansi. Periksa hasil bersama pelanggan sebelum selesai.",
            s.problem_orders, s.jobs
        ),
    );
    // Satu kali lepas dimaafkan untuk keadaan darurat.
    deduct(
        "lepas",
        (s.releases - 1).max(0) as f64 / (jobs + s.releases as f64) * 70.0,
        25.0,
        format!(
            "{} pekerjaan dilepas setelah diterima (1x darurat dimaafkan). Terima hanya pesanan yang pasti bisa kamu datangi.",
            s.releases
        ),
    );
    deduct(
        "telat",
        s.late_arrivals as f64 / jobs * 35.0,
        15.0,
        format!(
            "{} dari {} kali tiba setelah jam kunjungan. Berangkat lebih awal dan kabari pelanggan kalau terlambat.",
            s.late_arrivals, s.jobs
        ),
    );
    deduct(
        "kerusakan",
        s.ignored_damage as f64 * 8.0,
        20.0,
        format!(
            "{} laporan kerusakan tidak ditanggapi dalam 48 jam. Tanggapi setiap laporan, menerima atau menjelaskan.",
            s.ignored_damage
        ),
    );
    if s.photos_judged >= MIN_JOBS as i64 {
        deduct(
            "foto",
            s.photos_failed as f64 / s.photos_judged as f64 * 15.0,
            10.0,
            format!(
                "{} dari {} foto bukti kurang jelas. Ambil foto sesuai perintah dan ulangi kalau diminta.",
                s.photos_failed, s.photos_judged
            ),
        );
    }
    if s.ratings.len() >= MIN_JOBS {
        let average = f64::from(s.ratings.iter().sum::<i32>()) / s.ratings.len() as f64;
        let shown = format!("{average:.1}").replace('.', ",");
        deduct(
            "rating",
            (GOOD_RATING - average) * 18.0,
            20.0,
            format!(
                "Rata-rata rating {shown}. Baca komentar pelanggan di Rangkuman untuk tahu yang perlu diperbaiki."
            ),
        );
    }
    deductions.sort_by_key(|d| std::cmp::Reverse(d.points));
    let score = (100 - deductions.iter().map(|d| d.points).sum::<i32>()).max(0);
    Quality {
        score,
        level: match score {
            s if s >= GOOD_SCORE => "baik",
            s if s >= RETRAIN_BELOW_SCORE => "cukup",
            _ => "perlu_perbaikan",
        },
        deductions,
        jobs: s.jobs,
    }
}

#[derive(FromRow)]
struct JobRow {
    id: Uuid,
    paid_at: DateTime<Utc>,
    visit_date: NaiveDate,
    visit_slot: String,
    district_code: String,
    arrived_at: Option<DateTime<Utc>>,
    has_problem: bool,
    stars: Option<i32>,
}

async fn load_stats(pool: &PgPool, mitra_id: Uuid, now: DateTime<Utc>) -> AppResult<Stats> {
    let window = now - Duration::days(WINDOW_DAYS);
    let jobs: Vec<JobRow> = sqlx::query_as(
        "SELECT o.id, o.paid_at, o.visit_date, o.visit_slot, o.district_code, o.arrived_at,
                COALESCE(jsonb_array_length(o.customer_check_json -> 'problems') > 0, FALSE)
                    OR EXISTS (SELECT 1 FROM orders_dispatch.warranty_claims w
                               WHERE w.order_id = o.id AND w.status <> 'REJECTED') AS has_problem,
                r.stars
         FROM orders_dispatch.orders o
         LEFT JOIN orders_dispatch.order_ratings r ON r.order_id = o.id
         WHERE o.mitra_id = $1 AND o.status = 'COMPLETED' AND o.paid_at >= $2
         ORDER BY o.paid_at DESC LIMIT $3",
    )
    .bind(mitra_id)
    .bind(window)
    .bind(WINDOW_JOBS)
    .fetch_all(pool)
    .await?;
    // Mitra yang sangat rajin: catatan lama ikut keluar bersama pesanan ke-30.
    let is_full = jobs.len() as i64 == WINDOW_JOBS;
    let since = jobs
        .last()
        .filter(|_| is_full)
        .map_or(window, |job| job.paid_at);
    let releases = count_releases(pool, mitra_id, since).await?;
    let ignored_damage = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.damage_reports
         WHERE mitra_id = $1 AND escalated_by = 'timeout' AND rejected_at IS NULL
           AND created_at >= $2",
    )
    .bind(mitra_id)
    .bind(since)
    .fetch_one(pool)
    .await?;
    let ids: Vec<Uuid> = jobs.iter().map(|j| j.id).collect();
    let (photos_judged, photos_failed) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE ai_verdict = 'FAIL')
         FROM orders_dispatch.order_photos
         WHERE order_id = ANY($1) AND ai_verdict IN ('PASS', 'FAIL')",
    )
    .bind(&ids)
    .fetch_one(pool)
    .await?;
    let mut late_arrivals = 0;
    for job in &jobs {
        let slot = VisitSlot::parse(&job.visit_slot)?;
        let end = visit_window_end(job.visit_date, slot, &job.district_code)?;
        if end.zip(job.arrived_at).is_some_and(|(end, at)| at > end) {
            late_arrivals += 1;
        }
    }
    Ok(Stats {
        jobs: jobs.len(),
        problem_orders: jobs.iter().filter(|j| j.has_problem).count(),
        ratings: jobs.iter().filter_map(|j| j.stars).collect(),
        releases,
        late_arrivals,
        photos_judged,
        photos_failed,
        ignored_damage,
    })
}

async fn count_releases(pool: &PgPool, mitra_id: Uuid, since: DateTime<Utc>) -> AppResult<i64> {
    // Pekerjaan yang akhirnya dibatalkan pelanggan bukan kesalahan mitra.
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.job_releases r
         JOIN orders_dispatch.orders o ON o.id = r.order_id
         WHERE r.mitra_id = $1 AND r.created_at >= $2 AND o.status <> 'CANCELLED'",
    )
    .bind(mitra_id)
    .bind(since)
    .fetch_one(pool)
    .await?)
}

/// Menghitung ulang dan menyimpan skor yang dipakai urutan tawaran.
pub async fn refresh_quality(pool: &PgPool, mitra_id: Uuid) -> AppResult<Quality> {
    let quality = score(&load_stats(pool, mitra_id, Utc::now()).await?);
    save_quality_score(pool, mitra_id, quality.score).await?;
    Ok(quality)
}

#[derive(FromRow)]
struct ServiceFacts {
    jobs: i64,
    jobs_since_decision: i64,
    bad_ratings_since_decision: i64,
    early_bad_ratings: i64,
    rated: i64,
    average: Option<f64>,
}

/// Dipanggil setelah ada penilaian atau keluhan di satu jasa.
pub async fn review_service(pool: &PgPool, mitra_id: Uuid, service: &str) -> AppResult<()> {
    let quality = refresh_quality(pool, mitra_id).await?;
    let Some(standing) = find_standing(pool, mitra_id, service).await? else {
        return Ok(());
    };
    let since = standing.counted_since();
    let facts: ServiceFacts = sqlx::query_as(
        "WITH done AS (
             SELECT o.paid_at, r.stars, r.created_at AS rated_at,
                    ROW_NUMBER() OVER (ORDER BY o.paid_at) AS nth,
                    ROW_NUMBER() OVER (ORDER BY r.created_at DESC NULLS LAST) AS newest
             FROM orders_dispatch.orders o
             LEFT JOIN orders_dispatch.order_ratings r ON r.order_id = o.id
             WHERE o.mitra_id = $1 AND o.service_code = $2 AND o.status = 'COMPLETED'
               AND o.paid_at >= $3
         )
         SELECT COUNT(*) AS jobs,
                COUNT(*) FILTER (WHERE paid_at > $4) AS jobs_since_decision,
                COUNT(*) FILTER (WHERE stars <= 3 AND rated_at > $4) AS bad_ratings_since_decision,
                COUNT(*) FILTER (WHERE nth <= $5 AND stars <= $6) AS early_bad_ratings,
                COUNT(stars) FILTER (WHERE newest <= $7) AS rated,
                (AVG(stars) FILTER (WHERE newest <= $7))::float8 AS average
         FROM done",
    )
    .bind(mitra_id)
    .bind(service)
    .bind(since)
    .bind(standing.decided_at.unwrap_or(since))
    .bind(WATCHED_ORDERS)
    .bind(BAD_STARS)
    .bind(RATING_WINDOW)
    .fetch_one(pool)
    .await?;
    // Laporan yang ditolak tim Mintol tidak dihitung.
    let (complaints, new_complaints): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE d.created_at > $4)
         FROM orders_dispatch.damage_reports d JOIN orders_dispatch.orders o ON o.id = d.order_id
         WHERE d.mitra_id = $1 AND o.service_code = $2 AND d.rejected_at IS NULL
           AND d.created_at >= $3",
    )
    .bind(mitra_id)
    .bind(service)
    .bind(since)
    .bind(standing.decided_at.unwrap_or(since))
    .fetch_one(pool)
    .await?;
    let record = ServiceRecord {
        jobs: facts.jobs,
        score: quality.score,
        rating: facts.average.filter(|_| facts.rated >= MIN_RATINGS),
        complaints,
        early_bad_ratings: facts.early_bad_ratings,
        has_new_problem: facts.bad_ratings_since_decision + new_complaints > 0
            || facts.jobs_since_decision >= 5,
    };
    judge_service(pool, mitra_id, service, &record, Utc::now()).await
}

#[derive(FromRow)]
struct OfferFacts {
    accepted: i64,
    missed: i64,
    missed_in_a_row: i64,
}

/// Dipanggil setelah mitra melewatkan tawaran atau melepas pekerjaan.
pub async fn review_offers(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    let now = Utc::now();
    let since = offer_penalties::stats_since(pool, mitra_id, now).await?;
    // Menolak tawaran adalah hak mitra, jadi tidak ikut dihitung.
    let offers: OfferFacts = sqlx::query_as(
        "WITH answered AS (
             SELECT status, created_at FROM orders_dispatch.order_offers
             WHERE mitra_id = $1 AND created_at >= $2 AND NOT is_preferred AND NOT no_penalty
               AND status IN ('ACCEPTED', 'EXPIRED')
         )
         SELECT COUNT(*) FILTER (WHERE status = 'ACCEPTED') AS accepted,
                COUNT(*) FILTER (WHERE status = 'EXPIRED') AS missed,
                COUNT(*) FILTER (WHERE status = 'EXPIRED' AND created_at > COALESCE(
                    (SELECT MAX(created_at) FROM answered WHERE status = 'ACCEPTED'),
                    '-infinity')) AS missed_in_a_row
         FROM answered",
    )
    .bind(mitra_id)
    .bind(since)
    .fetch_one(pool)
    .await?;
    let completed = sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND status = 'COMPLETED' AND paid_at >= $2",
    )
    .bind(mitra_id)
    .bind(since)
    .fetch_one(pool)
    .await?;
    let recently = since.max(now - Duration::days(RECENT_RELEASE_DAYS));
    let record = OfferRecord {
        accepted: offers.accepted,
        missed: offers.missed,
        missed_in_a_row: offers.missed_in_a_row,
        completed,
        released: count_releases(pool, mitra_id, since).await?,
        released_recently: count_releases(pool, mitra_id, recently).await?,
    };
    judge_offers(pool, mitra_id, &record, since).await
}

/// Tawaran siaga yang berturut-turut tidak dijawab, untuk layar mitra.
pub async fn count_missed_in_a_row(pool: &PgPool, mitra_id: Uuid) -> AppResult<i64> {
    let since = offer_penalties::stats_since(pool, mitra_id, Utc::now()).await?;
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM orders_dispatch.order_offers
         WHERE mitra_id = $1 AND status = 'EXPIRED' AND NOT is_preferred AND NOT no_penalty
           AND created_at >= $2
           AND created_at > COALESCE((SELECT MAX(created_at) FROM orders_dispatch.order_offers
                                      WHERE mitra_id = $1 AND status = 'ACCEPTED'), '-infinity')",
    )
    .bind(mitra_id)
    .bind(since)
    .fetch_one(pool)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_partners_are_not_scored_yet() {
        let quality = score(&Stats {
            jobs: 2,
            ratings: vec![1, 1],
            ..Stats::default()
        });
        assert_eq!((quality.score, quality.level), (NEW_PARTNER_SCORE, "baru"));
    }

    #[test]
    fn deductions_are_ratios_with_a_ceiling() {
        let good = Stats {
            jobs: 10,
            ratings: vec![5; 10],
            releases: 1,
            ..Stats::default()
        };
        assert_eq!(score(&good).score, 100);

        let late = score(&Stats {
            late_arrivals: 2,
            ..good.clone()
        });
        assert_eq!(late.deductions[0].points, 7);
        let bad = score(&Stats {
            ratings: vec![3; 10],
            problem_orders: 10,
            releases: 11,
            late_arrivals: 10,
            photos_judged: 10,
            photos_failed: 10,
            ignored_damage: 3,
            ..good
        });
        // 25 + 25 + 15 + 10 + 20 + 20, paling rendah nol
        assert_eq!((bad.score, bad.level), (0, "perlu_perbaikan"));
        assert_eq!(bad.deductions.len(), 6);
        assert!(
            bad.deductions
                .windows(2)
                .all(|d| d[0].points >= d[1].points)
        );
    }
}
