//! Jeda tawaran untuk mitra yang berulang kali diam saat siaga atau melepas pekerjaan.
//! Menolak tawaran tidak pernah dihukum: itu hak mitra.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use trust_ops::insert_admin_audit_log_tx;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    onboarding::notify,
    service_quality::{appeal_text, require_mitra, review_text},
};

pub const WINDOW_DAYS: i64 = 30;
pub const RECENT_RELEASE_DAYS: i64 = 7;
const ESCALATION_DAYS: i64 = 14;
const MAX_MISSES_IN_A_ROW: i64 = 4;
const MIN_OFFERS: i64 = 8;
const MIN_ACCEPTED_PERCENT: i64 = 60;
const MIN_JOBS: i64 = 5;
const MAX_RELEASED_PERCENT: i64 = 20;
const MAX_RECENT_RELEASES: i64 = 2;

/// Jawaban mitra atas tawaran siaga dan pekerjaan yang dilepasnya.
#[derive(Debug, Clone, Copy, Default)]
pub struct OfferRecord {
    pub accepted: i64,
    pub missed: i64,
    pub missed_in_a_row: i64,
    pub completed: i64,
    pub released: i64,
    pub released_recently: i64,
}

fn problems(r: &OfferRecord) -> Vec<String> {
    let mut problems = Vec::new();
    if r.missed_in_a_row >= MAX_MISSES_IN_A_ROW {
        problems.push(format!(
            "{} tawaran berturut-turut tidak dijawab",
            r.missed_in_a_row
        ));
    }
    let offers = r.accepted + r.missed;
    if offers >= MIN_OFFERS && r.accepted * 100 < offers * MIN_ACCEPTED_PERCENT {
        problems.push(format!(
            "hanya {} dari {offers} tawaran yang diterima",
            r.accepted
        ));
    }
    let jobs = r.completed + r.released;
    if jobs >= MIN_JOBS && r.released * 100 > jobs * MAX_RELEASED_PERCENT {
        problems.push(format!("{} dari {jobs} pekerjaan dilepas", r.released));
    }
    if r.released_recently >= MAX_RECENT_RELEASES {
        problems.push(format!(
            "{} pekerjaan dilepas dalam {RECENT_RELEASE_DAYS} hari terakhir",
            r.released_recently
        ));
    }
    problems
}

const fn pause_hours(level: i32) -> i64 {
    match level {
        1 => 1,
        2 => 12,
        3 => 48,
        _ => 168,
    }
}

#[derive(FromRow)]
struct OfferState {
    offer_pause_until: Option<DateTime<Utc>>,
    offer_stats_since: Option<DateTime<Utc>>,
}

/// Hitungan dimulai dari nol lagi setiap kali jeda dijatuhkan atau dicabut.
pub async fn stats_since(
    pool: &PgPool,
    mitra_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<DateTime<Utc>> {
    let reset: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT offer_stats_since FROM partner.mitras WHERE id = $1")
            .bind(mitra_id)
            .fetch_one(pool)
            .await?;
    let window = now - Duration::days(WINDOW_DAYS);
    Ok(reset.map_or(window, |at| at.max(window)))
}

pub async fn judge_offers(
    pool: &PgPool,
    mitra_id: Uuid,
    record: &OfferRecord,
    counted_since: DateTime<Utc>,
) -> AppResult<()> {
    let problems = problems(record);
    if problems.is_empty() {
        return Ok(());
    }
    let now = Utc::now();
    let mut tx = pool.begin().await?;
    let state: OfferState = sqlx::query_as(
        "SELECT offer_pause_until, offer_stats_since FROM partner.mitras WHERE id = $1 FOR UPDATE",
    )
    .bind(mitra_id)
    .fetch_one(&mut *tx)
    .await?;
    // Penilaian lain yang berjalan bersamaan sudah menghukum kejadian yang sama.
    let is_counted = state.offer_stats_since.is_some_and(|at| at > counted_since);
    if is_counted || state.offer_pause_until.is_some_and(|until| until > now) {
        return Ok(());
    }
    let last_level: Option<i32> = sqlx::query_scalar(
        "SELECT level FROM partner.offer_penalties
         WHERE mitra_id = $1 AND appeal_status <> 'APPROVED'
           AND created_at > NOW() - make_interval(days => $2)
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(mitra_id)
    .bind(ESCALATION_DAYS as i32)
    .fetch_optional(&mut *tx)
    .await?;
    let level = last_level.map_or(1, |level| (level + 1).min(4));
    let hours = pause_hours(level);
    let until = now + Duration::hours(hours);
    let reason = problems.join("; ");
    sqlx::query(
        "INSERT INTO partner.offer_penalties (mitra_id, level, reason, paused_until)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(mitra_id)
    .bind(level)
    .bind(&reason)
    .bind(until)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE partner.mitras SET offer_pause_until = $2, offer_stats_since = $3 WHERE id = $1",
    )
    .bind(mitra_id)
    .bind(until)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let mitra = require_mitra(pool, mitra_id).await?;
    let body = format!(
        "Tawaran dijeda {hours} jam karena {reason}. Buka Beranda untuk mengajukan keberatan."
    );
    notify(&mut tx, &mitra, "Tawaran dijeda sementara", &body).await?;
    tx.commit().await?;
    Ok(())
}

/// Tawaran dan pencairan berhenti sampai tim Mintol memeriksa; akunnya belum ditutup karena
/// laporannya belum tentu benar.
pub async fn pause_for_impostor_report_tx(
    tx: &mut Transaction<'_, Postgres>,
    mitra_id: Uuid,
    order_id: Uuid,
) -> AppResult<()> {
    let until = Utc::now() + Duration::hours(pause_hours(4));
    sqlx::query(
        "INSERT INTO partner.offer_penalties
             (mitra_id, level, reason, paused_until, impostor_order_id)
         VALUES ($1, 4, 'Pelanggan melaporkan yang datang orang lain', $2, $3)",
    )
    .bind(mitra_id)
    .bind(until)
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE partner.mitras
         SET is_online = FALSE, offer_pause_until = $2, payout_frozen_at = NOW(),
             payout_frozen_reason = 'Laporan identitas sedang diperiksa', updated_at = NOW()
         WHERE id = $1",
    )
    .bind(mitra_id)
    .bind(until)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, FromRow, ToSchema)]
pub struct OfferPenalty {
    pub id: Uuid,
    pub mitra_id: Uuid,
    pub level: i32,
    pub reason: String,
    pub paused_until: DateTime<Utc>,
    pub appeal_status: String,
    pub appeal_note: Option<String>,
    pub review_note: Option<String>,
    pub created_at: DateTime<Utc>,
}

const PENALTY_SQL: &str = "SELECT id, mitra_id, level, reason, paused_until, appeal_status,
                                  appeal_note, review_note, created_at
                           FROM partner.offer_penalties";

/// Jeda yang sedang berjalan (bila ada) dan catatan terakhirnya.
pub async fn current_penalty(
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<(Option<DateTime<Utc>>, Option<OfferPenalty>)> {
    let until: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT offer_pause_until FROM partner.mitras WHERE id = $1")
            .bind(mitra_id)
            .fetch_one(pool)
            .await?;
    let latest = sqlx::query_as(&format!(
        "{PENALTY_SQL} WHERE mitra_id = $1 ORDER BY created_at DESC LIMIT 1"
    ))
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    Ok((until.filter(|at| *at > Utc::now()), latest))
}

pub async fn appeal_penalty(
    pool: &PgPool,
    mitra_id: Uuid,
    penalty_id: Uuid,
    note: &str,
) -> AppResult<()> {
    let note = appeal_text(note)?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT appeal_status FROM partner.offer_penalties WHERE id = $1 AND mitra_id = $2",
    )
    .bind(penalty_id)
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    if status.is_none() {
        return Err(AppError::NotFound(
            "Catatan sanksi tidak ditemukan.".to_owned(),
        ));
    }
    let saved = sqlx::query(
        "UPDATE partner.offer_penalties SET appeal_status = 'PENDING', appeal_note = $2
         WHERE id = $1 AND appeal_status = 'NONE'",
    )
    .bind(penalty_id)
    .bind(note)
    .execute(pool)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Keberatan untuk sanksi ini sudah diajukan.".to_owned(),
        ));
    }
    Ok(())
}

/// Yang diajukan keberatan, dan jeda berat yang mungkin perlu tindakan lain.
pub async fn list_penalty_reviews(pool: &PgPool) -> AppResult<Vec<OfferPenalty>> {
    let rows = sqlx::query_as(&format!(
        "{PENALTY_SQL} WHERE reviewed_at IS NULL AND (appeal_status = 'PENDING' OR level >= 3)
         ORDER BY created_at LIMIT 200"
    ))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn decide_penalty(
    pool: &PgPool,
    admin_id: Uuid,
    penalty_id: Uuid,
    is_lifted: bool,
    note: &str,
) -> AppResult<()> {
    let note = review_text(note)?;
    let mut tx = pool.begin().await?;
    let mitra_id: Option<Uuid> = sqlx::query_scalar(
        "UPDATE partner.offer_penalties
         SET appeal_status = CASE WHEN $2 THEN 'APPROVED'
                                  WHEN appeal_status = 'PENDING' THEN 'REJECTED'
                                  ELSE appeal_status END,
             review_note = $3, reviewed_by = $4, reviewed_at = NOW()
         WHERE id = $1 AND reviewed_at IS NULL
         RETURNING mitra_id",
    )
    .bind(penalty_id)
    .bind(is_lifted)
    .bind(note)
    .bind(admin_id)
    .fetch_optional(&mut *tx)
    .await?;
    let mitra_id = mitra_id.ok_or_else(|| {
        AppError::Conflict("Sanksi ini tidak ditemukan atau sudah diputuskan.".to_owned())
    })?;
    if is_lifted {
        sqlx::query(
            "UPDATE partner.mitras SET offer_pause_until = NULL, offer_stats_since = NOW()
             WHERE id = $1",
        )
        .bind(mitra_id)
        .execute(&mut *tx)
        .await?;
    }
    if is_lifted {
        // Pencairan tetap ditahan bila masih ada laporan identitas lain yang belum dicabut.
        sqlx::query(
            "UPDATE partner.mitras SET payout_frozen_at = NULL, payout_frozen_reason = NULL
             WHERE id = $1 AND NOT EXISTS (
                 SELECT 1 FROM partner.offer_penalties
                 WHERE mitra_id = $1 AND impostor_order_id IS NOT NULL
                   AND appeal_status <> 'APPROVED')",
        )
        .bind(mitra_id)
        .execute(&mut *tx)
        .await?;
    }
    insert_admin_audit_log_tx(
        &mut tx,
        admin_id,
        "/admin/offer-penalties/{id}/decision",
        penalty_id,
        &serde_json::json!({ "lifted": is_lifted, "note": note }),
    )
    .await?;
    let mitra = require_mitra(pool, mitra_id).await?;
    let title = if is_lifted {
        "Jeda tawaran dicabut"
    } else {
        "Jeda tawaran tetap berlaku"
    };
    notify(&mut tx, &mitra, title, note).await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_releases_are_penalised_only_past_the_limits() {
        let fine = OfferRecord {
            accepted: 6,
            missed: 4,
            missed_in_a_row: 3,
            completed: 8,
            released: 2,
            released_recently: 1,
        };
        assert!(problems(&fine).is_empty());
        assert_eq!(
            problems(&OfferRecord {
                missed_in_a_row: 4,
                ..fine
            })
            .len(),
            1
        );
        let many = OfferRecord {
            accepted: 5,
            missed: 4,
            released: 3,
            released_recently: 2,
            ..fine
        };
        assert_eq!(problems(&many).len(), 3);
        // Baru satu pekerjaan dan langsung dilepas belum jadi pola.
        let first = OfferRecord {
            released: 1,
            released_recently: 1,
            ..OfferRecord::default()
        };
        assert!(problems(&first).is_empty());
    }
}
