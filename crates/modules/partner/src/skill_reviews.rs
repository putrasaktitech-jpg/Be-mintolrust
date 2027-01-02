//! Admin memeriksa video keahlian: cocokkan wajah, tiga kata, pernyataan, lalu alatnya.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgConnection, PgPool};
use trust_ops::{insert_admin_audit_log_tx, repo::find_media_object};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    certificates::{CERTIFICATE_DAYS, new_certificate_no},
    onboarding::{find_registration, notify},
    repo::{self, MitraRow},
    service::PartnerService,
    service_quality::{require_mitra, review_text},
    skill_catalog::{Requirement, SkillMenu, find_skill},
    skills::{SkillStanding, VIDEO_COLUMNS, VideoRow, expanded_services, remember_proven},
};

const REJECT_LOCK_DAYS: i64 = 30;
const RETRY_AFTER_HOURS: i64 = 24;
/// Pesanan pertama yang foto hasilnya ikut diperiksa.
const AUDITED_ORDERS: i32 = 2;
const LINK_SECONDS: u64 = 900;

#[derive(Debug, Serialize, FromRow, ToSchema)]
pub struct VideoReviewItem {
    pub id: Uuid,
    pub mitra_id: Uuid,
    pub mitra_name: String,
    pub menu_id: String,
    pub target_service: Option<String>,
    pub submitted_at: Option<DateTime<Utc>>,
}

pub async fn list_video_reviews(pool: &PgPool) -> AppResult<Vec<VideoReviewItem>> {
    let rows = sqlx::query_as(
        "SELECT v.id, v.mitra_id, m.name AS mitra_name, v.menu_id, v.target_service, v.submitted_at
         FROM partner.skill_videos v JOIN partner.mitras m ON m.id = v.mitra_id
         WHERE v.status = 'NEEDS_REVIEW' ORDER BY v.submitted_at LIMIT 200",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(FromRow)]
struct VideoFacts {
    opening_phrase: String,
    pledge_text: Option<String>,
    sim_media_id: Option<Uuid>,
    stnk_media_id: Option<Uuid>,
    vehicle_plate: Option<String>,
    duration_sec: Option<i32>,
    is_location_mocked: bool,
    shared_device: i64,
}

/// Semua yang dibutuhkan pemeriksa dalam satu layar. Tautannya berlaku 15 menit.
#[derive(Debug, Serialize, ToSchema)]
pub struct VideoReview {
    pub id: Uuid,
    pub mitra_id: Uuid,
    pub mitra_name: String,
    pub menu_name: String,
    pub target_service: Option<String>,
    /// Harus terdengar di video.
    pub opening_phrase: String,
    pub pledge_text: Option<String>,
    pub duration_sec: Option<i32>,
    pub vehicle_plate: Option<String>,
    pub video_url: Option<String>,
    pub selfie_url: Option<String>,
    pub license_url: Option<String>,
    pub sim_url: Option<String>,
    pub stnk_url: Option<String>,
    pub services: Vec<ReviewedService>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReviewedService {
    pub service: String,
    /// Alat yang harus terlihat.
    pub tool: Option<String>,
    pub needs_document: bool,
    pub needs_interview: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoDecision {
    Approve,
    /// Videonya kurang jelas; boleh direkam ulang.
    Retry,
    /// Tidak memenuhi syarat; dikunci 30 hari.
    Reject,
}

fn not_found() -> AppError {
    AppError::NotFound("Video tidak ditemukan.".to_owned())
}

impl PartnerService {
    async fn link(&self, media_id: Option<Uuid>) -> AppResult<Option<String>> {
        let Some(id) = media_id else {
            return Ok(None);
        };
        let Some(media) = find_media_object(&self.pool, id).await? else {
            return Ok(None);
        };
        let url = self
            .storage
            .presign_get(&media.r2_bucket, &media.r2_key, LINK_SECONDS)?;
        Ok(Some(url))
    }

    /// Setiap pembukaan data pribadi ini dicatat.
    pub async fn open_video_review(&self, admin_id: Uuid, id: Uuid) -> AppResult<VideoReview> {
        let pool = &self.pool;
        let video: VideoRow = sqlx::query_as(&format!(
            "SELECT {VIDEO_COLUMNS} FROM partner.skill_videos WHERE id = $1 AND submitted_at IS NOT NULL"
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(not_found)?;
        let facts: VideoFacts = sqlx::query_as(
            "SELECT opening_phrase, pledge_text, sim_media_id, stnk_media_id, vehicle_plate,
                    duration_sec, is_location_mocked,
                    (SELECT COUNT(DISTINCT o.mitra_id) FROM partner.skill_videos o
                     WHERE o.mitra_id <> v.mitra_id AND v.device_id IS NOT NULL
                       AND o.device_id = v.device_id
                       AND o.lat BETWEEN v.lat - 0.002 AND v.lat + 0.002
                       AND o.lng BETWEEN v.lng - 0.002 AND v.lng + 0.002) AS shared_device
             FROM partner.skill_videos v WHERE id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await?;
        let mitra = require_mitra(pool, video.mitra_id).await?;
        let files = find_registration(pool, mitra.id).await?;
        let (menu, _) = find_skill(&video.menu_id)?;
        let standing = SkillStanding::of(pool, mitra).await?;

        let mut warnings = Vec::new();
        if facts.is_location_mocked {
            warnings.push("Lokasi GPS palsu terdeteksi di HP mitra.".to_owned());
        }
        if facts.shared_device > 0 {
            warnings.push(format!(
                "{} mitra lain merekam di tempat yang sama dengan jenis HP yang sama.",
                facts.shared_device
            ));
        }
        if files.selfie_media_id.is_none() {
            warnings.push("Swafoto pendaftaran belum ada; wajah belum bisa dicocokkan.".to_owned());
        }
        let mut tx = pool.begin().await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/skill-videos/{id}/open",
            id,
            &serde_json::json!({}),
        )
        .await?;
        tx.commit().await?;

        let target = video.target_service.as_deref();
        Ok(VideoReview {
            id,
            mitra_id: video.mitra_id,
            menu_name: menu.name.clone(),
            opening_phrase: facts.opening_phrase,
            pledge_text: facts.pledge_text,
            duration_sec: facts.duration_sec,
            vehicle_plate: facts.vehicle_plate,
            video_url: self.link(video.media_id).await?,
            selfie_url: self.link(files.selfie_media_id).await?,
            license_url: self.link(standing.license_id(menu)).await?,
            sim_url: self.link(facts.sim_media_id).await?,
            stnk_url: self.link(facts.stnk_media_id).await?,
            services: menu
                .proofs
                .iter()
                .filter(|p| target.is_none_or(|t| p.service == t))
                .map(|p| ReviewedService {
                    service: p.service.clone(),
                    tool: p.tool.clone(),
                    needs_document: p.requirement == Requirement::Document,
                    needs_interview: p.is_interview_only,
                })
                .collect(),
            mitra_name: standing.mitra.name,
            target_service: video.target_service,
            warnings,
        })
    }

    pub async fn decide_video(
        &self,
        admin_id: Uuid,
        id: Uuid,
        decision: VideoDecision,
        services: &[String],
        reason: &str,
    ) -> AppResult<()> {
        let reason = review_text(reason)?;
        let mut tx = self.pool.begin().await?;
        let video: VideoRow = sqlx::query_as(&format!(
            "SELECT {VIDEO_COLUMNS} FROM partner.skill_videos WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(not_found)?;
        if video.status != "NEEDS_REVIEW" {
            return Err(AppError::Conflict("Video ini sudah diputuskan.".to_owned()));
        }
        let (menu, _) = find_skill(&video.menu_id)?;
        let mitra = require_mitra(&self.pool, video.mitra_id).await?;
        let now = Utc::now();

        let (status, retry_after, title) = match decision {
            VideoDecision::Approve => {
                self.grant(&mut tx, menu, &video, &mitra, services).await?;
                ("PASSED", None, format!("{} terbuka", menu.name))
            }
            VideoDecision::Retry => {
                // Gagal pertama boleh langsung diulang.
                let has_failed: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM partner.skill_videos
                     WHERE mitra_id = $1 AND menu_id = $2 AND status = 'FAILED')",
                )
                .bind(video.mitra_id)
                .bind(&video.menu_id)
                .fetch_one(&mut *tx)
                .await?;
                let after = has_failed.then(|| now + Duration::hours(RETRY_AFTER_HOURS));
                (
                    "FAILED",
                    after,
                    format!("Video {} perlu diulang", menu.name),
                )
            }
            VideoDecision::Reject => (
                "FAILED",
                Some(now + Duration::days(REJECT_LOCK_DAYS)),
                format!("Video {} ditolak", menu.name),
            ),
        };
        let is_approved = decision == VideoDecision::Approve;
        sqlx::query(
            "UPDATE partner.skill_videos
             SET status = $2, reason = $3, retry_after = $4, reviewed_by = $5, reviewed_at = NOW(),
                 approved_services = $6,
                 pledge_confirmed_at = CASE WHEN $7 AND pledge_text IS NOT NULL THEN NOW() END
             WHERE id = $1",
        )
        .bind(id)
        .bind(status)
        .bind(reason)
        .bind(retry_after)
        .bind(admin_id)
        .bind(if is_approved { services } else { &[] })
        .bind(is_approved)
        .execute(&mut *tx)
        .await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/skill-videos/{id}/decision",
            id,
            &serde_json::json!({
                "decision": format!("{decision:?}"), "services": services, "reason": reason
            }),
        )
        .await?;
        notify(&mut tx, &mitra, &title, reason).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn grant(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        menu: &SkillMenu,
        video: &VideoRow,
        mitra: &MitraRow,
        services: &[String],
    ) -> AppResult<()> {
        let target = video.target_service.as_ref();
        let is_asked = |s: &String| {
            menu.proof_of(s)
                .is_some_and(|p| p.requirement != Requirement::ClinicOnly)
                && target.is_none_or(|t| t == s)
        };
        if services.is_empty() || !services.iter().all(is_asked) {
            return Err(AppError::Validation(
                "Pilih minimal satu jasa yang diperiksa di video ini.".to_owned(),
            ));
        }
        let standing = SkillStanding::of(&self.pool, mitra.clone()).await?;
        let held = standing.held(Utc::now());
        if let Some(code) = services.iter().find(|s| held.contains(s)) {
            return Err(AppError::Conflict(format!(
                "Jasa {code} sedang kena sanksi. Putuskan sanksinya dulu."
            )));
        }
        self.fingerprint(tx, video).await?;
        remember_proven(tx, &standing).await?;
        open_services(tx, mitra, menu, services).await?;
        issue_certificate(tx, mitra.id, menu).await?;
        advance_registration(tx, &self.pool, mitra.id).await
    }

    /// Sidik berkas supaya pernyataan di video bisa dibuktikan tidak diubah.
    async fn fingerprint(&self, tx: &mut PgConnection, video: &VideoRow) -> AppResult<()> {
        let media_id = video.media_id.ok_or_else(not_found)?;
        let media = find_media_object(&self.pool, media_id)
            .await?
            .ok_or_else(not_found)?;
        let data = self.storage.get(&media.r2_bucket, &media.r2_key).await?;
        sqlx::query("UPDATE partner.skill_videos SET video_sha256 = $2 WHERE id = $1")
            .bind(video.id)
            .bind(hex::encode(Sha256::digest(&data)))
            .execute(tx)
            .await?;
        Ok(())
    }
}

async fn open_services(
    tx: &mut PgConnection,
    mitra: &MitraRow,
    menu: &SkillMenu,
    services: &[String],
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO partner.mitra_services (mitra_id, service_code, last_retest_at)
         SELECT $1, UNNEST($2::text[]), NULL
         ON CONFLICT (mitra_id, service_code) DO UPDATE
         SET last_retest_at = CASE WHEN partner.mitra_services.quality_level > 0 THEN NOW() END,
             status = 'ACTIVE', quality_level = 0, reason = NULL, paused_until = NULL,
             quality_reset_at = NOW(), updated_at = NOW()",
    )
    .bind(mitra.id)
    .bind(services)
    .execute(&mut *tx)
    .await?;
    let mut active = expanded_services(mitra)?;
    active.extend(services.iter().cloned());
    active.sort_unstable();
    active.dedup();
    let mut categories = mitra.categories.clone();
    categories.extend(menu.categories_of(services).into_iter().map(str::to_owned));
    categories.sort_unstable();
    categories.dedup();
    sqlx::query(
        "UPDATE partner.mitras SET services = $2, categories = $3, updated_at = NOW() WHERE id = $1",
    )
    .bind(mitra.id)
    .bind(&active)
    .bind(&categories)
    .execute(tx)
    .await?;
    Ok(())
}

/// Nomor lama tetap dipakai; masa berlakunya diperpanjang.
async fn issue_certificate(
    tx: &mut PgConnection,
    mitra_id: Uuid,
    menu: &SkillMenu,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO partner.mitra_qualifications (
             mitra_id, category, practical_passed_at, certificate_no, certificate_issued_at,
             certificate_expires_at, audit_orders_left)
         VALUES ($1, $2, NOW(), $3, NOW(), NOW() + make_interval(days => $4), $5)
         ON CONFLICT (mitra_id, category) DO UPDATE
         SET practical_passed_at = NOW(), certificate_issued_at = NOW(),
             certificate_no = COALESCE(partner.mitra_qualifications.certificate_no,
                                       EXCLUDED.certificate_no),
             certificate_expires_at = EXCLUDED.certificate_expires_at,
             audit_orders_left = EXCLUDED.audit_orders_left",
    )
    .bind(mitra_id)
    .bind(&menu.id)
    .bind(new_certificate_no(&menu.cert_code))
    .bind(CERTIFICATE_DAYS)
    .bind(AUDITED_ORDERS)
    .execute(tx)
    .await?;
    Ok(())
}

/// Berkasnya sudah dikirim lebih dulu: setelah lulus keahlian, langsung masuk antrean periksa.
async fn advance_registration(
    tx: &mut PgConnection,
    pool: &PgPool,
    mitra_id: Uuid,
) -> AppResult<()> {
    let files = find_registration(pool, mitra_id).await?;
    let has_bank = repo::find_active_bank_account(pool, mitra_id)
        .await?
        .is_some();
    let is_complete = files.submitted_at.is_some()
        && files.rejection_reason.is_none()
        && files.is_nik_saved
        && has_bank;
    if !is_complete {
        return Ok(());
    }
    let has_original = files.is_skck_saved && !files.skck_is_receipt;
    // Keahlian AC baru masuk antrean setelah tipe AC-nya dipilih.
    sqlx::query(
        "UPDATE partner.mitras SET status = $2, updated_at = NOW()
         WHERE id = $1 AND status = 'REGISTERING'
           AND (NOT 'ac' = ANY(categories) OR cardinality(ac_types) > 0)",
    )
    .bind(mitra_id)
    .bind(if has_original {
        "PENDING_REVIEW"
    } else {
        "PENDING_SKCK"
    })
    .execute(tx)
    .await?;
    Ok(())
}
