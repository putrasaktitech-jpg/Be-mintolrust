//! Mutu per jasa: peringatan, tes ulang, jeda, sampai dikeluarkan admin. Angkanya dihitung
//! `orders_dispatch`; di sini hanya keputusan dan catatannya.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use trust_ops::insert_admin_audit_log_tx;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    onboarding::notify,
    repo::{self, MitraRow},
    skill_catalog::menu_of_service,
};

pub const NEW_PARTNER_SCORE: i32 = 85;
/// Skor dan rasio baru dinilai setelah sekian pekerjaan selesai.
const MIN_JOBS: i64 = 5;
const WARN_RATING: f64 = 4.3;
const WARN_SCORE: i32 = 75;
const RETEST_SCORE: i32 = 65;
const WARN_COMPLAINTS: i64 = 2;
const RETEST_COMPLAINTS: i64 = 3;
pub const PAUSE_HOURS: i64 = 72;
const RETEST_REPEAT_DAYS: i64 = 30;
const PAUSE_REPEAT_DAYS: i64 = 60;
const APPEAL_DAYS: i64 = 14;

/// Keadaan satu jasa milik mitra.
#[derive(Debug, Clone, FromRow)]
pub struct ServiceStanding {
    pub service_code: String,
    pub status: String,
    pub quality_level: i32,
    pub reason: Option<String>,
    pub paused_until: Option<DateTime<Utc>>,
    pub decided_at: Option<DateTime<Utc>>,
    pub quality_reset_at: Option<DateTime<Utc>>,
    pub last_retest_at: Option<DateTime<Utc>>,
    pub last_pause_at: Option<DateTime<Utc>>,
    pub appeal_status: Option<String>,
    pub appeal_answer: Option<String>,
    pub appealed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl ServiceStanding {
    /// Mulai dihitung sejak jasa dibuka atau sanksinya terakhir dicabut.
    #[must_use]
    pub fn counted_since(&self) -> DateTime<Utc> {
        self.quality_reset_at.unwrap_or(self.created_at)
    }

    fn is_pause_over(&self, now: DateTime<Utc>) -> bool {
        self.paused_until.is_some_and(|until| until <= now)
    }

    /// Cukup merekam video ulang untuk membukanya lagi.
    #[must_use]
    pub fn needs_video(&self) -> bool {
        self.status == "PAUSED" && self.quality_level == 2
    }

    /// Hanya waktu atau admin yang bisa membukanya; video baru tidak.
    #[must_use]
    pub fn is_held(&self, now: DateTime<Utc>) -> bool {
        self.status == "REMOVED"
            || (self.status == "PAUSED" && !self.needs_video() && !self.is_pause_over(now))
    }
}

pub async fn standings(pool: &PgPool, mitra_id: Uuid) -> AppResult<Vec<ServiceStanding>> {
    let rows = sqlx::query_as(
        "SELECT service_code, status, quality_level, reason, paused_until, decided_at,
                quality_reset_at, last_retest_at, last_pause_at, appeal_status, appeal_answer,
                appealed_at, created_at
         FROM partner.mitra_services WHERE mitra_id = $1
         ORDER BY decided_at DESC NULLS LAST, service_code",
    )
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn save_quality_score(pool: &PgPool, mitra_id: Uuid, score: i32) -> AppResult<()> {
    sqlx::query(
        "UPDATE partner.mitras SET quality_score = $2, updated_at = NOW()
         WHERE id = $1 AND quality_score <> $2",
    )
    .bind(mitra_id)
    .bind(score)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn retrained_at(pool: &PgPool, mitra_id: Uuid) -> AppResult<Option<DateTime<Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT retrained_at FROM partner.mitras WHERE id = $1")
            .bind(mitra_id)
            .fetch_one(pool)
            .await?,
    )
}

pub async fn mark_retrained(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE partner.mitras SET retrained_at = NOW() WHERE id = $1")
        .bind(mitra_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Hasil kerja satu jasa sejak `ServiceStanding::counted_since`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ServiceRecord {
    pub jobs: i64,
    pub score: i32,
    /// Kosong selama penilaiannya masih terlalu sedikit.
    pub rating: Option<f64>,
    pub complaints: i64,
    /// Penilaian sangat buruk di beberapa pesanan pertamanya.
    pub early_bad_ratings: i64,
    /// Ada masalah yang belum dihitung di keputusan sebelumnya.
    pub has_new_problem: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Decision {
    level: i32,
    reason: Option<String>,
    paused_until: Option<DateTime<Utc>>,
}

/// Satu tingkat setiap ada masalah baru, supaya mitra selalu sempat memperbaiki diri.
fn decide(standing: &ServiceStanding, record: &ServiceRecord, now: DateTime<Utc>) -> Decision {
    let is_scored = record.jobs >= MIN_JOBS;
    let mut problems = Vec::new();
    if is_scored && record.score < WARN_SCORE {
        problems.push(format!(
            "skor mutu {} (di bawah {WARN_SCORE})",
            record.score
        ));
    }
    if let Some(rating) = record.rating.filter(|r| *r < WARN_RATING) {
        let text = format!("rata-rata rating {rating:.1} (di bawah {WARN_RATING})");
        problems.push(text.replace('.', ","));
    }
    if record.complaints >= WARN_COMPLAINTS {
        problems.push(format!("{} keluhan hasil", record.complaints));
    }
    if record.early_bad_ratings > 0 {
        problems.push("rating sangat buruk di pesanan-pesanan pertama".to_owned());
    }
    if problems.is_empty() {
        return Decision {
            level: 0,
            reason: None,
            paused_until: None,
        };
    }
    let problems = problems.join("; ");
    let within = |at: Option<DateTime<Utc>>, days: i64| {
        at.is_some_and(|at| now - at <= Duration::days(days))
    };
    let current = standing.quality_level;
    if current >= 3 && within(standing.last_pause_at, PAUSE_REPEAT_DAYS) {
        return Decision {
            level: 4,
            reason: Some(format!(
                "Masalah mutu berulang: {problems}. Menunggu keputusan tim Mintol."
            )),
            paused_until: None,
        };
    }
    if record.early_bad_ratings > 0
        || current >= 2
        || within(standing.last_retest_at, RETEST_REPEAT_DAYS)
    {
        return Decision {
            level: 3,
            reason: Some(format!("Jeda sementara {PAUSE_HOURS} jam: {problems}.")),
            paused_until: Some(now + Duration::hours(PAUSE_HOURS)),
        };
    }
    let is_severe =
        (is_scored && record.score < RETEST_SCORE) || record.complaints >= RETEST_COMPLAINTS;
    if is_severe || current >= 1 {
        return Decision {
            level: 2,
            reason: Some(format!("Perlu video ulang untuk jasa ini: {problems}.")),
            paused_until: None,
        };
    }
    Decision {
        level: 1,
        reason: Some(format!("Peringatan mutu: {problems}.")),
        paused_until: None,
    }
}

pub async fn find_standing(
    pool: &PgPool,
    mitra_id: Uuid,
    service: &str,
) -> AppResult<Option<ServiceStanding>> {
    let mut all = standings(pool, mitra_id).await?;
    let at = all.iter().position(|s| s.service_code == service);
    Ok(at.map(|i| all.swap_remove(i)))
}

/// Pesanan yang sudah berjalan tidak pernah dihentikan oleh sanksi ini.
pub async fn judge_service(
    pool: &PgPool,
    mitra_id: Uuid,
    service: &str,
    record: &ServiceRecord,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let Some(standing) = find_standing(pool, mitra_id, service).await? else {
        return Ok(());
    };
    // Masalah lama tidak boleh menaikkan sanksi berkali-kali.
    if standing.status == "REMOVED" || (standing.quality_level > 0 && !record.has_new_problem) {
        return Ok(());
    }
    let decision = decide(&standing, record, now);
    // Peringatan boleh hilang sendiri; sanksi yang lebih berat tidak.
    if decision.level == 0 && standing.quality_level != 1 {
        return Ok(());
    }
    apply(pool, mitra_id, service, &decision).await
}

async fn apply(pool: &PgPool, mitra_id: Uuid, service: &str, decision: &Decision) -> AppResult<()> {
    let is_paused = decision.level >= 2;
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE partner.mitra_services
         SET status = $3, quality_level = $4, reason = $5, paused_until = $6, decided_at = NOW(),
             last_pause_at = CASE WHEN $4 = 3 THEN NOW() ELSE last_pause_at END,
             appeal_note = NULL, appeal_status = NULL, appeal_answer = NULL, appealed_at = NULL,
             updated_at = NOW()
         WHERE mitra_id = $1 AND service_code = $2 AND status <> 'REMOVED'",
    )
    .bind(mitra_id)
    .bind(service)
    .bind(if is_paused { "PAUSED" } else { "ACTIVE" })
    .bind(decision.level)
    .bind(&decision.reason)
    .bind(decision.paused_until)
    .execute(&mut *tx)
    .await?;
    if is_paused && let Some(mitra) = repo::find_mitra_by_id(pool, mitra_id).await? {
        let body = format!(
            "{} Buka Skor mutu untuk melihat alasan dan mengajukan keberatan.",
            decision.reason.as_deref().unwrap_or_default()
        );
        notify(&mut tx, &mitra, "Satu jasamu dijeda", &body).await?;
    }
    tx.commit().await?;
    Ok(())
}

const DAMAGE_REASON: &str = "Laporan kerusakan";

/// Jasanya dijeda selama laporan kerusakan diperiksa. Jasa yang sudah ditutup karena alasan lain
/// dibiarkan, supaya tidak terbuka sendiri setelah jedanya habis.
pub async fn pause_for_damage(
    pool: &PgPool,
    mitra_id: Uuid,
    service: &str,
    description: &str,
) -> AppResult<()> {
    let Some(standing) = find_standing(pool, mitra_id, service).await? else {
        return Ok(());
    };
    if standing.status != "ACTIVE" && standing.paused_until.is_none() {
        return Ok(());
    }
    let decision = Decision {
        level: 3,
        reason: Some(format!("{DAMAGE_REASON}: {description}.")),
        paused_until: Some(Utc::now() + Duration::hours(PAUSE_HOURS)),
    };
    apply(pool, mitra_id, service, &decision).await
}

/// Laporannya tidak terbukti: jeda yang ditimbulkannya dicabut.
pub async fn lift_damage_pause(pool: &PgPool, mitra_id: Uuid, service: &str) -> AppResult<()> {
    let lifted = sqlx::query(
        "UPDATE partner.mitra_services
         SET status = 'ACTIVE', quality_level = 0, reason = NULL, paused_until = NULL,
             last_pause_at = NULL, decided_at = NOW(), updated_at = NOW()
         WHERE mitra_id = $1 AND service_code = $2 AND quality_level = 3
           AND starts_with(reason, $3)",
    )
    .bind(mitra_id)
    .bind(service)
    .bind(DAMAGE_REASON)
    .execute(pool)
    .await?;
    if lifted.rows_affected() > 0 {
        let mitra = require_mitra(pool, mitra_id).await?;
        let mut tx = pool.begin().await?;
        let body =
            "Laporan kerusakannya tidak terbukti, jadi kamu bisa menerima pesanan jasa itu lagi.";
        notify(&mut tx, &mitra, "Jasamu dibuka lagi", body).await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Sanksi yang sedang berlaku, seperti tampil di layar Skor mutu.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sanction {
    pub service: String,
    /// Keahlian tempat video jasa ini direkam.
    pub menu_id: Option<&'static str>,
    pub status: String,
    pub reason: Option<String>,
    pub paused_until: Option<DateTime<Utc>>,
    pub needs_video: bool,
    pub can_appeal: bool,
    pub appeal_until: DateTime<Utc>,
    pub appeal_status: Option<String>,
    pub appeal_answer: Option<String>,
}

fn is_sanctioned(s: &ServiceStanding, now: DateTime<Utc>) -> bool {
    s.status == "REMOVED"
        || (s.quality_level > 0 && !(s.status == "PAUSED" && s.is_pause_over(now)))
}

fn appeal_until(s: &ServiceStanding) -> DateTime<Utc> {
    s.decided_at.unwrap_or(s.created_at) + Duration::days(APPEAL_DAYS)
}

pub async fn sanctions(pool: &PgPool, mitra_id: Uuid) -> AppResult<Vec<Sanction>> {
    let now = Utc::now();
    let rows = standings(pool, mitra_id).await?;
    rows.into_iter()
        .filter(|s| is_sanctioned(s, now))
        .map(|s| {
            Ok(Sanction {
                menu_id: menu_of_service(&s.service_code)?.map(|m| m.id.as_str()),
                needs_video: s.needs_video(),
                can_appeal: s.appealed_at.is_none() && now <= appeal_until(&s),
                appeal_until: appeal_until(&s),
                service: s.service_code,
                status: s.status,
                reason: s.reason,
                paused_until: s.paused_until,
                appeal_status: s.appeal_status,
                appeal_answer: s.appeal_answer,
            })
        })
        .collect()
}

/// Sekali untuk tiap keputusan, paling lambat 14 hari sesudahnya.
pub async fn appeal_service(
    pool: &PgPool,
    mitra_id: Uuid,
    service: &str,
    note: &str,
) -> AppResult<()> {
    let note = appeal_text(note)?;
    let now = Utc::now();
    let standing = find_standing(pool, mitra_id, service)
        .await?
        .filter(|s| is_sanctioned(s, now))
        .ok_or_else(|| {
            AppError::NotFound("Tidak ada sanksi mutu aktif pada jasa ini.".to_owned())
        })?;
    if now > appeal_until(&standing) {
        return Err(AppError::Conflict(format!(
            "Batas waktu keberatan ({APPEAL_DAYS} hari) sudah lewat."
        )));
    }
    let saved = sqlx::query(
        "UPDATE partner.mitra_services
         SET appeal_note = $3, appeal_status = 'PENDING', appealed_at = NOW(), updated_at = NOW()
         WHERE mitra_id = $1 AND service_code = $2 AND appealed_at IS NULL",
    )
    .bind(mitra_id)
    .bind(service)
    .bind(note)
    .execute(pool)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Keberatan hanya bisa diajukan 1 kali per keputusan.".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn appeal_text(note: &str) -> AppResult<&str> {
    let note = note.trim();
    if (10..=500).contains(&note.chars().count()) {
        Ok(note)
    } else {
        Err(AppError::Validation(
            "Jelaskan alasan keberatanmu (10–500 karakter).".to_owned(),
        ))
    }
}

/// Menunggu keputusan admin: keberatan mitra atau masalah yang terus berulang.
#[derive(Debug, Serialize, FromRow, ToSchema)]
pub struct SanctionReview {
    pub mitra_id: Uuid,
    pub mitra_name: String,
    pub service_code: String,
    pub status: String,
    pub quality_level: i32,
    pub reason: Option<String>,
    pub appeal_note: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub appealed_at: Option<DateTime<Utc>>,
}

pub async fn list_sanction_reviews(pool: &PgPool) -> AppResult<Vec<SanctionReview>> {
    let rows = sqlx::query_as(
        "SELECT s.mitra_id, m.name AS mitra_name, s.service_code, s.status, s.quality_level,
                s.reason, s.appeal_note, s.decided_at, s.appealed_at
         FROM partner.mitra_services s JOIN partner.mitras m ON m.id = s.mitra_id
         WHERE s.appeal_status = 'PENDING' OR (s.quality_level = 4 AND s.status = 'PAUSED')
            OR (starts_with(s.reason, $1) AND s.paused_until > NOW())
         ORDER BY COALESCE(s.appealed_at, s.decided_at) LIMIT 200",
    )
    .bind(DAMAGE_REASON)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SanctionDecision {
    /// Sanksi dicabut dan hitungannya mulai dari nol.
    Lift,
    /// Keberatan ditolak; sanksinya tetap.
    Keep,
    /// Jasa ditutup permanen untuk mitra ini.
    Remove,
}

pub async fn decide_sanction(
    pool: &PgPool,
    admin_id: Uuid,
    mitra_id: Uuid,
    service: &str,
    decision: SanctionDecision,
    answer: &str,
) -> AppResult<()> {
    let answer = review_text(answer)?;
    let mitra = require_mitra(pool, mitra_id).await?;
    let (sql, title) = match decision {
        SanctionDecision::Lift => (
            "UPDATE partner.mitra_services
             SET status = 'ACTIVE', quality_level = 0, reason = NULL, paused_until = NULL,
                 quality_reset_at = NOW(), last_pause_at = NULL, appeal_status = NULL,
                 appeal_answer = $3, decided_at = NOW(), updated_at = NOW()
             WHERE mitra_id = $1 AND service_code = $2 AND (quality_level > 0 OR status <> 'ACTIVE')",
            "Sanksi dicabut",
        ),
        SanctionDecision::Keep => (
            "UPDATE partner.mitra_services
             SET appeal_status = 'REJECTED', appeal_answer = $3, updated_at = NOW()
             WHERE mitra_id = $1 AND service_code = $2 AND appeal_status = 'PENDING'",
            "Sanksi tetap berlaku",
        ),
        SanctionDecision::Remove => (
            "UPDATE partner.mitra_services
             SET status = 'REMOVED', quality_level = 4, reason = $3, paused_until = NULL,
                 appeal_status = CASE WHEN appeal_status = 'PENDING' THEN 'REJECTED' END,
                 appeal_answer = CASE WHEN appeal_status = 'PENDING' THEN $3 END,
                 decided_at = NOW(), updated_at = NOW()
             WHERE mitra_id = $1 AND service_code = $2 AND status <> 'REMOVED'",
            "Satu jasamu ditutup",
        ),
    };
    let mut tx = pool.begin().await?;
    let changed = sqlx::query(sql)
        .bind(mitra_id)
        .bind(service)
        .bind(answer)
        .execute(&mut *tx)
        .await?;
    if changed.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Tidak ada sanksi yang menunggu keputusan untuk jasa ini.".to_owned(),
        ));
    }
    insert_admin_audit_log_tx(
        &mut tx,
        admin_id,
        "/admin/mitras/{id}/services/{code}/decision",
        mitra_id,
        &serde_json::json!({ "service": service, "decision": format!("{decision:?}"), "reason": answer }),
    )
    .await?;
    notify(&mut tx, &mitra, title, answer).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) fn review_text(reason: &str) -> AppResult<&str> {
    let reason = reason.trim();
    if (5..=300).contains(&reason.chars().count()) {
        Ok(reason)
    } else {
        Err(AppError::Validation(
            "Tulis alasan keputusan (5–300 karakter).".to_owned(),
        ))
    }
}

pub(crate) async fn require_mitra(pool: &PgPool, mitra_id: Uuid) -> AppResult<MitraRow> {
    repo::find_mitra_by_id(pool, mitra_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Mitra tidak ditemukan.".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn standing(level: i32) -> ServiceStanding {
        ServiceStanding {
            service_code: "cuci".to_owned(),
            status: if level >= 2 { "PAUSED" } else { "ACTIVE" }.to_owned(),
            quality_level: level,
            reason: None,
            paused_until: None,
            decided_at: None,
            quality_reset_at: None,
            last_retest_at: None,
            last_pause_at: None,
            appeal_status: None,
            appeal_answer: None,
            appealed_at: None,
            created_at: at("2027-01-01T00:00:00Z"),
        }
    }

    #[test]
    fn sanctions_climb_one_step_at_a_time() {
        let now = at("2027-01-10T00:00:00Z");
        let bad = ServiceRecord {
            jobs: 10,
            score: 70,
            ..ServiceRecord::default()
        };
        assert_eq!(decide(&standing(0), &bad, now).level, 1);
        assert_eq!(decide(&standing(1), &bad, now).level, 2);
        let paused = decide(&standing(2), &bad, now);
        assert_eq!(paused.level, 3);
        assert_eq!(paused.paused_until, Some(at("2027-01-13T00:00:00Z")));

        let mut again = standing(3);
        again.last_pause_at = Some(at("2027-01-05T00:00:00Z"));
        assert_eq!(decide(&again, &bad, now).level, 4);
        again.last_pause_at = Some(at("2026-10-05T00:00:00Z"));
        assert_eq!(decide(&again, &bad, now).level, 3);
    }

    #[test]
    fn few_jobs_are_not_scored_but_serious_problems_count() {
        let now = at("2027-01-10T00:00:00Z");
        let few = ServiceRecord {
            jobs: 4,
            score: 10,
            ..ServiceRecord::default()
        };
        assert_eq!(decide(&standing(0), &few, now).level, 0);
        let complaints = ServiceRecord {
            complaints: 3,
            ..few
        };
        assert_eq!(decide(&standing(0), &complaints, now).level, 2);
        let first_job = ServiceRecord {
            early_bad_ratings: 1,
            ..few
        };
        assert_eq!(decide(&standing(0), &first_job, now).level, 3);
    }

    #[test]
    fn a_finished_pause_no_longer_holds_the_service() {
        let now = at("2027-01-10T00:00:00Z");
        let mut s = standing(3);
        s.paused_until = Some(now + Duration::hours(1));
        assert!(s.is_held(now) && is_sanctioned(&s, now));
        s.paused_until = Some(now);
        assert!(!s.is_held(now) && !is_sanctioned(&s, now));
        assert!(standing(4).is_held(now));
        assert!(standing(2).needs_video() && !standing(2).is_held(now));
    }
}
