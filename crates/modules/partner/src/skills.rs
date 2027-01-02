//! Keahlian mitra: satu video (wajah, tiga kata acak, pernyataan, lalu alatnya) membuka
//! jasa-jasanya. Setiap video diperiksa admin; server tidak menilai sendiri.

use chrono::{DateTime, Duration, FixedOffset, Utc};
use rand::seq::SliceRandom;
use serde::Serialize;
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use trust_ops::MediaObjectRow;
use uuid::Uuid;

use crate::{
    onboarding::{ensure_mitra, find_registration},
    repo::MitraRow,
    service_quality::{ServiceStanding, standings},
    skill_catalog::{
        Requirement, SkillMenu, SkillTier, find_skill, group_by_tool, services_in, skill_catalog,
    },
};

/// Tersimpan di `mitras.services` bila semua jasa dimatikan; daftar kosong berarti "semua menyala".
pub const NO_SERVICES: &str = "tidak_ada";
/// Naikkan setiap kalimatnya berubah: mitra membacanya lagi di video berikutnya.
const PLEDGE_VERSION: &str = "2026-12-28";
/// Bukti pernyataan disimpan selama ini setelah akun mitra ditutup.
const PLEDGE_KEPT_DAYS: i64 = 365;
const CONSENT_VERSION: &str = "pdp-video-v1";
const DEFAULT_VIDEO_KEPT_DAYS: i64 = 90;
const PHRASE_MINUTES: i64 = 5;
/// Kelonggaran kirim setelah kata pembuka habis, untuk unggahan di sinyal lemah.
const UPLOAD_GRACE_MINUTES: i64 = 10;
const MIN_SECONDS: i32 = 20;
const MIN_SECONDS_WITH_PLEDGE: i32 = 25;
const MAX_SECONDS: i32 = 90;
const VIDEOS_PER_DAY: i64 = 10;
pub const IN_REVIEW: &str = "Videomu sedang diperiksa tim Mintol.";

fn conflict(message: impl Into<String>) -> AppError {
    AppError::Conflict(message.into())
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::Validation(message.into())
}

/// Masa simpan video tanpa pernyataan, dari `VIDEO_RETENTION_DAYS`.
#[must_use]
pub fn video_kept_days() -> i64 {
    std::env::var("VIDEO_RETENTION_DAYS")
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .filter(|days| (1..=3650).contains(days))
        .unwrap_or(DEFAULT_VIDEO_KEPT_DAYS)
}

/// Mengikuti daftar wajib UU 27/2022 Pasal 21 ayat (1).
fn consent_text(kept_days: i64) -> String {
    format!(
        "Saya setuju Mintol memproses video, suara, wajah, lokasi, dan jenis HP saya. \
         Tujuannya: memastikan saya orang yang sama dengan e-KTP dan swafoto, mencegah akun ganda, \
         dan memeriksa alat kerja saya. Videonya diperiksa langsung oleh tim Mintol. \
         Video tanpa pernyataan disimpan {kept_days} hari. \
         Saya berhak melihat dan meminta salinan data, memperbaikinya, menarik persetujuan, dan \
         meminta penghapusan lewat Bantuan. Tanpa persetujuan ini saya tidak bisa mendaftar lewat video."
    )
}

/// WARNING: harus selaras dengan Perjanjian Kemitraan. Mitra tidak menjanjikan ganti rugi:
/// Mintol yang membayarnya (UU 8/1999 Pasal 18 dan 19).
fn pledge_text(name: &str) -> String {
    let who = match name.trim() {
        "" => "Saya calon partner.".to_owned(),
        name => format!("Saya {name}."),
    };
    format!("{who} Data saya benar. Saya sendiri yang datang. Kalau ada masalah, saya perbaiki.")
}

fn pledge_notice() -> String {
    format!(
        "Pernyataan ini direkam dan disimpan sebagai bukti selama kamu menjadi partner dan \
         {PLEDGE_KEPT_DAYS} hari setelah akun ditutup, atau sampai sengketa selesai. Ganti rugi ke \
         pelanggan dibayar Mintol, upahmu tidak dipotong. Bila hasil kerjamu bermasalah, kamu \
         datang lagi tanpa biaya. Memakai atau memalsukan identitas orang lain dapat dipidana \
         (UU 27/2022 Pasal 67 dan 68)."
    )
}

fn wib_text(at: DateTime<Utc>) -> String {
    FixedOffset::east_opt(7 * 3600).map_or_else(
        || at.to_rfc3339(),
        |wib| {
            at.with_timezone(&wib)
                .format("%d/%m/%Y pukul %H.%M WIB")
                .to_string()
        },
    )
}

#[derive(Debug, Clone, FromRow)]
pub(crate) struct QualificationState {
    pub category: String,
    pub license_media_id: Option<Uuid>,
    pub certificate_no: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub(crate) struct VideoRow {
    pub id: Uuid,
    pub mitra_id: Uuid,
    pub menu_id: String,
    pub target_service: Option<String>,
    pub pledge_version: Option<String>,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub media_id: Option<Uuid>,
    pub approved_services: Vec<String>,
    pub reason: Option<String>,
    pub retry_after: Option<DateTime<Utc>>,
}

pub(crate) const VIDEO_COLUMNS: &str = "id, mitra_id, menu_id, target_service, pledge_version,
    status, expires_at, media_id, approved_services, reason, retry_after";

/// Semua yang menentukan jasa mana yang sudah terbuka untuk satu mitra.
pub struct SkillStanding {
    pub mitra: MitraRow,
    pub services: Vec<ServiceStanding>,
    pub(crate) qualifications: Vec<QualificationState>,
    /// Video terakhir di tiap keahlian.
    pub(crate) videos: Vec<VideoRow>,
    pub has_original_skck: bool,
    pub has_pledged: bool,
}

/// Jasa yang sedang dinyalakan mitra, tanpa penanda "semua dimatikan".
#[must_use]
pub fn active_services(mitra: &MitraRow) -> Vec<String> {
    let all = mitra.services.iter();
    all.filter(|s| *s != NO_SERVICES).cloned().collect()
}

impl SkillStanding {
    pub async fn load(pool: &PgPool, account_id: Uuid) -> AppResult<Self> {
        let mitra = ensure_mitra(pool, account_id).await?;
        Self::of(pool, mitra).await
    }

    pub(crate) async fn of(pool: &PgPool, mitra: MitraRow) -> AppResult<Self> {
        let qualifications = sqlx::query_as(
            "SELECT category, license_media_id, certificate_no
             FROM partner.mitra_qualifications WHERE mitra_id = $1",
        )
        .bind(mitra.id)
        .fetch_all(pool)
        .await?;
        let videos = sqlx::query_as(&format!(
            "SELECT DISTINCT ON (menu_id) {VIDEO_COLUMNS} FROM partner.skill_videos
             WHERE mitra_id = $1 ORDER BY menu_id, created_at DESC"
        ))
        .bind(mitra.id)
        .fetch_all(pool)
        .await?;
        let has_pledged = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM partner.skill_videos
             WHERE mitra_id = $1 AND pledge_version = $2 AND pledge_confirmed_at IS NOT NULL)",
        )
        .bind(mitra.id)
        .bind(PLEDGE_VERSION)
        .fetch_one(pool)
        .await?;
        let files = find_registration(pool, mitra.id).await?;
        Ok(Self {
            services: standings(pool, mitra.id).await?,
            has_original_skck: files.is_skck_saved && !files.skck_is_receipt,
            qualifications,
            videos,
            has_pledged,
            mitra,
        })
    }

    fn qualification(&self, id: &str) -> Option<&QualificationState> {
        self.qualifications.iter().find(|q| q.category == id)
    }

    fn video(&self, menu: &SkillMenu) -> Option<&VideoRow> {
        self.videos.iter().find(|v| v.menu_id == menu.id)
    }

    #[must_use]
    pub fn is_in_review(&self, menu: &SkillMenu) -> bool {
        self.video(menu).is_some_and(|v| v.status == "NEEDS_REVIEW")
    }

    #[must_use]
    pub fn license_id(&self, menu: &SkillMenu) -> Option<Uuid> {
        self.qualification(&menu.id)
            .and_then(|q| q.license_media_id)
    }

    #[must_use]
    pub fn certificate_no(&self, tier: &SkillTier) -> Option<&str> {
        self.qualification(&tier.id)
            .and_then(|q| q.certificate_no.as_deref())
    }

    /// Jasa yang sudah terbukti. Mitra lama tanpa catatan per jasa memakai semua jasa yang
    /// tercatat di keahliannya.
    #[must_use]
    pub fn proven(&self, menu: &SkillMenu) -> Vec<String> {
        let known: Vec<&ServiceStanding> = self
            .services
            .iter()
            .filter(|s| menu.proof_of(&s.service_code).is_some())
            .collect();
        let chosen = &self.mitra.services;
        let is_proven = |service: &str| {
            if known.is_empty() {
                menu.proof_of(service)
                    .is_some_and(|p| self.mitra.categories.contains(&p.category))
                    && (chosen.is_empty() || chosen.iter().any(|s| s == service))
            } else {
                known
                    .iter()
                    .any(|s| s.service_code == service && s.status != "REMOVED")
            }
        };
        let all = menu.services().into_iter();
        all.filter(|s| is_proven(s)).map(str::to_owned).collect()
    }

    /// Terbukti dan tidak sedang menunggu video ulang.
    #[must_use]
    pub fn unlocked(&self, menu: &SkillMenu) -> Vec<String> {
        let mut services = self.proven(menu);
        services.retain(|code| {
            !self
                .services
                .iter()
                .any(|s| s.service_code == *code && s.needs_video())
        });
        services
    }

    #[must_use]
    pub fn held(&self, now: DateTime<Utc>) -> Vec<String> {
        let held = self.services.iter().filter(|s| s.is_held(now));
        held.map(|s| s.service_code.clone()).collect()
    }

    #[must_use]
    pub fn has_passed(&self, menu: &SkillMenu, tier: &SkillTier) -> bool {
        let proven = self.proven(menu);
        tier.services.iter().all(|s| proven.contains(s))
    }

    /// Keahlian berisiko menuntut SKCK asli begitu mitranya sudah aktif bekerja.
    #[must_use]
    pub fn lacks_skck(&self, tier: &SkillTier) -> bool {
        tier.needs_full_skck
            && (tier.level > 1 || self.mitra.status == "ACTIVE")
            && !self.has_original_skck
    }

    #[must_use]
    pub fn pledge(&self) -> Option<(String, String)> {
        (!self.has_pledged).then(|| (pledge_text(&self.mitra.name), pledge_notice()))
    }

    /// Keahlian yang ditawarkan, ditambah yang sudah pernah dimulai mitra ini.
    pub fn menus(&self) -> AppResult<Vec<&'static SkillMenu>> {
        let all = skill_catalog()?.menus.iter();
        Ok(all
            .filter(|m| m.is_open || self.video(m).is_some() || !self.proven(m).is_empty())
            .collect())
    }

    /// `passed`, `review`, `started`, atau `none`.
    #[must_use]
    pub fn state(&self, menu: &SkillMenu) -> &'static str {
        if !self.proven(menu).is_empty() {
            "passed"
        } else if self.is_in_review(menu) {
            "review"
        } else if self.video(menu).is_some() || self.license_id(menu).is_some() {
            "started"
        } else {
            "none"
        }
    }
}

#[must_use]
pub fn video_consent() -> (&'static str, String) {
    (CONSENT_VERSION, consent_text(video_kept_days()))
}

pub async fn acknowledge_standards(pool: &PgPool, account_id: Uuid) -> AppResult<DateTime<Utc>> {
    let mitra = ensure_mitra(pool, account_id).await?;
    let at = sqlx::query_scalar(
        "UPDATE partner.mitras SET standards_acknowledged_at = NOW(), updated_at = NOW()
         WHERE id = $1 RETURNING standards_acknowledged_at",
    )
    .bind(mitra.id)
    .fetch_one(pool)
    .await?;
    Ok(at)
}

/// Izin atau sertifikat profesi; diperiksa admin bersama videonya.
pub async fn save_license(
    pool: &PgPool,
    account_id: Uuid,
    skill_id: &str,
    photo: &MediaObjectRow,
) -> AppResult<()> {
    let (menu, _) = find_skill(skill_id)?;
    let mitra = ensure_mitra(pool, account_id).await?;
    sqlx::query(
        "INSERT INTO partner.mitra_qualifications (mitra_id, category, license_media_id)
         VALUES ($1, $2, $3)
         ON CONFLICT (mitra_id, category) DO UPDATE SET license_media_id = EXCLUDED.license_media_id",
    )
    .bind(mitra.id)
    .bind(&menu.id)
    .bind(photo.id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Keahlian yang sudah lulus menuntut SKCK asli, jadi resi tidak diterima.
pub async fn requires_original_skck(pool: &PgPool, mitra_id: Uuid) -> AppResult<bool> {
    let passed: Vec<String> = sqlx::query_scalar(
        "SELECT category FROM partner.mitra_qualifications
         WHERE mitra_id = $1 AND practical_passed_at IS NOT NULL",
    )
    .bind(mitra_id)
    .fetch_all(pool)
    .await?;
    Ok(passed
        .iter()
        .any(|id| find_skill(id).is_ok_and(|(_, tier)| tier.needs_full_skck)))
}

/// Menyalakan atau mematikan jasa yang sudah terbuka di satu keahlian.
pub async fn toggle_services(
    pool: &PgPool,
    account_id: Uuid,
    skill_id: &str,
    wanted: &[String],
) -> AppResult<(Vec<String>, Vec<String>)> {
    let (menu, _) = find_skill(skill_id)?;
    let standing = SkillStanding::load(pool, account_id).await?;
    let proven = standing.proven(menu);
    let enabled: Vec<String> = proven
        .iter()
        .filter(|s| wanted.contains(s))
        .cloned()
        .collect();
    let mut services = expanded_services(&standing.mitra)?;
    services.retain(|s| menu.proof_of(s).is_none());
    services.extend(enabled.iter().cloned());
    if services.is_empty() {
        services.push(NO_SERVICES.to_owned());
    }
    let mut tx = pool.begin().await?;
    remember_proven(&mut tx, &standing).await?;
    sqlx::query("UPDATE partner.mitras SET services = $2, updated_at = NOW() WHERE id = $1")
        .bind(standing.mitra.id)
        .bind(&services)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((enabled, proven))
}

/// Daftar tersurat; daftar kosong berarti semua jasa di kategorinya.
pub(crate) fn expanded_services(mitra: &MitraRow) -> AppResult<Vec<String>> {
    if mitra.services.is_empty() {
        services_in(&mitra.categories)
    } else {
        Ok(active_services(mitra))
    }
}

/// Dicatat sebelum daftarnya berubah, supaya jasa yang dimatikan bisa dinyalakan lagi dan jasa
/// lama tidak hilang begitu satu jasa baru tercatat.
pub(crate) async fn remember_proven(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    standing: &SkillStanding,
) -> AppResult<()> {
    let menus = skill_catalog()?.menus.iter();
    let proven: Vec<String> = menus.flat_map(|m| standing.proven(m)).collect();
    sqlx::query(
        "INSERT INTO partner.mitra_services (mitra_id, service_code)
         SELECT $1, UNNEST($2::text[]) ON CONFLICT DO NOTHING",
    )
    .bind(standing.mitra.id)
    .bind(&proven)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct VideoRequest {
    pub mode: Option<String>,
    pub target_service: Option<String>,
    pub sim: Option<Uuid>,
    pub stnk: Option<Uuid>,
    pub plate: Option<String>,
    pub has_accepted_pledge: bool,
}

/// Satu hal yang ditunjukkan di video.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuidedStep {
    pub id: String,
    /// `face`, `pledge`, atau `tool`.
    pub kind: &'static str,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_tool: Option<String>,
    pub service_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoSession {
    pub session_id: Uuid,
    pub menu_id: &'static str,
    pub menu_name: &'static str,
    pub mode: String,
    pub opening_phrase: String,
    pub expires_at: DateTime<Utc>,
    pub min_duration_sec: i32,
    pub max_duration_sec: i32,
    pub retention_days: i64,
    pub consent_version: &'static str,
    pub consent_text: String,
    pub all_menu_tools: Vec<String>,
    pub primary_tools: Vec<String>,
    pub guided_steps: Vec<GuidedStep>,
    pub checklist: &'static [String],
    pub requires_vehicle_docs: bool,
}

fn guided_steps(
    menu: &'static SkillMenu,
    phrase: &str,
    target: Option<&str>,
    pledge: Option<&str>,
) -> Vec<GuidedStep> {
    let speaking = |id: &str, kind: &'static str, label: String| GuidedStep {
        id: id.to_owned(),
        kind,
        label,
        primary_tool: None,
        service_ids: Vec::new(),
    };
    let mut steps = vec![speaking(
        "face",
        "face",
        format!("Hadapkan wajah & ucapkan: \"{phrase}\""),
    )];
    if let Some(pledge) = pledge {
        let label = format!("Baca dengan jelas: \"{pledge}\"");
        steps.push(speaking("pledge", "pledge", label));
    }
    // Alat jasa berdokumen hanya diminta bila jasanya memang sedang dibuka sendiri.
    let shown = menu.proofs.iter().filter(|p| match target {
        Some(target) => p.service == target,
        None => p.requirement == Requirement::KeyTools,
    });
    for (i, (tool, services)) in group_by_tool(shown).into_iter().enumerate() {
        steps.push(GuidedStep {
            id: format!("tool_{}", i + 1),
            kind: "tool",
            label: format!("Tunjukkan {tool}"),
            primary_tool: Some(tool.to_owned()),
            service_ids: services.into_iter().map(str::to_owned).collect(),
        });
    }
    steps
}

/// Tiga kata acak sekali pakai supaya video lama tidak bisa dikirim ulang.
fn opening_phrase() -> AppResult<String> {
    let words = &skill_catalog()?.phrase;
    let mut rng = rand::rngs::OsRng;
    let picked = (
        words.colors.choose(&mut rng),
        words.numbers.choose(&mut rng),
        words.objects.choose(&mut rng),
    );
    match picked {
        (Some(color), Some(number), Some(object)) => Ok(format!("{color} {number} {object}")),
        _ => Err(AppError::Internal("Daftar kata pembuka kosong.".to_owned())),
    }
}

/// Dokumen kendaraan diminta per jasa: tenaga angkut saja tidak perlu mobil.
fn needs_vehicle_docs(menu: &SkillMenu, target: Option<&str>) -> bool {
    match target {
        Some(target) => menu.proof_of(target).is_some_and(|p| p.needs_vehicle_docs),
        None => menu.proofs.iter().all(|p| p.needs_vehicle_docs),
    }
}

pub async fn start_video(
    pool: &PgPool,
    account_id: Uuid,
    skill_id: &str,
    request: &VideoRequest,
) -> AppResult<VideoSession> {
    let (menu, _) = find_skill(skill_id)?;
    if menu.is_clinic_only {
        return Err(AppError::blocked(
            "Layanan medis rumah tangga hanya dibuka lewat kerja sama klinik atau laboratorium berizin.",
        ));
    }
    let mode = request.mode.as_deref().unwrap_or("initial");
    if !matches!(mode, "initial" | "tool_addon_20s" | "demo_type_b") {
        return Err(invalid("Jenis video tidak dikenal."));
    }
    let target = request.target_service.as_deref();
    if let Some(target) = target {
        let proof = menu
            .proof_of(target)
            .ok_or_else(|| invalid("Jasa itu bukan bagian dari keahlian ini."))?;
        if proof.is_interview_only {
            return Err(AppError::blocked(
                "Jasa ini tidak dibuka lewat video saja. Wajib sertifikat, SKCK, dan wawancara dengan peninjau Mintol.",
            ));
        }
        if mode == "tool_addon_20s" && !proof.can_add_by_tool {
            return Err(invalid(
                "Jasa ini perlu direkam ulang dari awal, bukan lewat video alat tambahan.",
            ));
        }
    }
    let plate = request
        .plate
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let requires_vehicle_docs = needs_vehicle_docs(menu, target);
    if requires_vehicle_docs && (request.sim.is_none() || request.stnk.is_none() || plate.is_none())
    {
        return Err(invalid(
            "Unggah foto SIM, foto STNK, dan nomor polisi STNK dulu sebelum merekam video kendaraan.",
        ));
    }

    let now = Utc::now();
    let standing = SkillStanding::load(pool, account_id).await?;
    ensure_can_record(pool, &standing, menu, target, now).await?;
    let pledge = standing.pledge().map(|(text, _)| text);
    if pledge.is_some() && !request.has_accepted_pledge {
        return Err(invalid(
            "Baca dan setujui pernyataan partner dulu. Kalau belum terlihat, perbarui aplikasimu.",
        ));
    }

    let phrase = opening_phrase()?;
    let (consent_version, consent_text) = video_consent();
    let expires_at = now + Duration::minutes(PHRASE_MINUTES);
    let session_id = sqlx::query_scalar(
        "INSERT INTO partner.skill_videos (
             mitra_id, menu_id, mode, target_service, opening_phrase, consent_version,
             consent_text, pledge_version, pledge_text, sim_media_id, stnk_media_id,
             vehicle_plate, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) RETURNING id",
    )
    .bind(standing.mitra.id)
    .bind(&menu.id)
    .bind(mode)
    .bind(target)
    .bind(&phrase)
    .bind(consent_version)
    .bind(&consent_text)
    .bind(pledge.as_ref().map(|_| PLEDGE_VERSION))
    .bind(&pledge)
    .bind(request.sim)
    .bind(request.stnk)
    .bind(plate)
    .bind(expires_at)
    .fetch_one(pool)
    .await?;

    let guided_steps = guided_steps(menu, &phrase, target, pledge.as_deref());
    let primary_tools: Vec<String> = guided_steps
        .iter()
        .filter_map(|s| s.primary_tool.clone())
        .collect();
    Ok(VideoSession {
        session_id,
        menu_id: &menu.id,
        menu_name: &menu.name,
        mode: mode.to_owned(),
        opening_phrase: phrase,
        expires_at,
        min_duration_sec: min_seconds(pledge.is_some()),
        max_duration_sec: MAX_SECONDS,
        retention_days: video_kept_days(),
        consent_version,
        consent_text,
        all_menu_tools: if primary_tools.is_empty() {
            menu.tiers.iter().flat_map(|t| t.tools.clone()).collect()
        } else {
            primary_tools.clone()
        },
        primary_tools,
        guided_steps,
        checklist: &menu.checklist,
        requires_vehicle_docs,
    })
}

const fn min_seconds(has_pledge: bool) -> i32 {
    if has_pledge {
        MIN_SECONDS_WITH_PLEDGE
    } else {
        MIN_SECONDS
    }
}

async fn ensure_can_record(
    pool: &PgPool,
    standing: &SkillStanding,
    menu: &SkillMenu,
    target: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let held = standing.held(now);
    let wanted = target.map_or_else(|| menu.services(), |t| vec![t]);
    if wanted.iter().all(|s| held.iter().any(|h| h == s)) {
        return Err(conflict(
            "Jasa ini sedang dijeda atau sudah ditutup, jadi tidak bisa dibuka dengan video. Lihat alasannya dan ajukan keberatan di Skor mutu.",
        ));
    }
    if let Some(tier) = menu.tiers.first() {
        if tier.needs_license && standing.license_id(menu).is_none() {
            let label = tier
                .license_label
                .as_deref()
                .unwrap_or("dokumen izin wajib");
            return Err(conflict(format!(
                "Unggah {label} dulu sebelum merekam video."
            )));
        }
        if standing.lacks_skck(tier) {
            return Err(conflict(
                "Unggah SKCK asli dulu untuk membuka keahlian ini.",
            ));
        }
    }
    if standing.is_in_review(menu) {
        return Err(conflict(IN_REVIEW));
    }
    let retry_after = standing.video(menu).and_then(|v| v.retry_after);
    if let Some(at) = retry_after.filter(|at| *at > now) {
        return Err(conflict(format!(
            "Bisa rekam ulang mulai {}.",
            wib_text(at)
        )));
    }
    let sent_today: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM partner.skill_videos
         WHERE mitra_id = $1 AND submitted_at > NOW() - INTERVAL '24 hours'",
    )
    .bind(standing.mitra.id)
    .fetch_one(pool)
    .await?;
    if sent_today >= VIDEOS_PER_DAY {
        return Err(conflict(format!(
            "Kamu sudah mengirim {VIDEOS_PER_DAY} video hari ini. Lanjutkan besok, ya."
        )));
    }
    Ok(())
}

async fn find_video(
    pool: &PgPool,
    account_id: Uuid,
    skill_id: &str,
    session_id: Uuid,
) -> AppResult<VideoRow> {
    let (menu, _) = find_skill(skill_id)?;
    let mitra = ensure_mitra(pool, account_id).await?;
    sqlx::query_as(&format!(
        "SELECT {VIDEO_COLUMNS} FROM partner.skill_videos
         WHERE id = $1 AND mitra_id = $2 AND menu_id = $3"
    ))
    .bind(session_id)
    .bind(mitra.id)
    .bind(&menu.id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Sesi video tidak ditemukan.".to_owned()))
}

#[derive(Debug, Clone)]
pub struct SentVideo<'a> {
    pub media: &'a MediaObjectRow,
    pub duration_sec: i32,
    pub has_consented: bool,
    pub allows_ai_training: bool,
    pub device_id: Option<&'a str>,
    pub at: Option<(f64, f64)>,
    pub is_location_mocked: bool,
}

pub async fn submit_video(
    pool: &PgPool,
    account_id: Uuid,
    skill_id: &str,
    session_id: Uuid,
    sent: &SentVideo<'_>,
) -> AppResult<VideoResult> {
    if !sent.has_consented {
        return Err(invalid(
            "Persetujuan pemrosesan video, wajah, lokasi, dan jenis HP wajib dicentang (UU PDP).",
        ));
    }
    let video = find_video(pool, account_id, skill_id, session_id).await?;
    if video.status != "IN_PROGRESS" {
        return Err(conflict("Sesi video ini sudah selesai."));
    }
    if video.expires_at + Duration::minutes(UPLOAD_GRACE_MINUTES) <= Utc::now() {
        sqlx::query("UPDATE partner.skill_videos SET status = 'EXPIRED' WHERE id = $1")
            .bind(video.id)
            .execute(pool)
            .await?;
        return Err(conflict(
            "Kata pembuka kedaluwarsa (5 menit). Mulai sesi baru.",
        ));
    }
    let min = min_seconds(video.pledge_version.is_some());
    if sent.duration_sec < min {
        return Err(invalid(format!(
            "Video terlalu singkat ({} detik, minimal {min} detik).",
            sent.duration_sec
        )));
    }
    let saved = sqlx::query(
        "UPDATE partner.skill_videos
         SET status = 'NEEDS_REVIEW', submitted_at = NOW(), media_id = $2, duration_sec = $3,
             allows_ai_training = $4, device_id = $5, lat = $6, lng = $7, is_location_mocked = $8
         WHERE id = $1 AND status = 'IN_PROGRESS'
           AND NOT EXISTS (SELECT 1 FROM partner.skill_videos u WHERE u.media_id = $2)",
    )
    .bind(video.id)
    .bind(sent.media.id)
    .bind(sent.duration_sec)
    .bind(sent.allows_ai_training)
    .bind(sent.device_id)
    .bind(sent.at.map(|(lat, _)| lat))
    .bind(sent.at.map(|(_, lng)| lng))
    .bind(sent.is_location_mocked)
    .execute(pool)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(conflict(
            "Video ini sudah pernah dikirim. Rekam yang baru, ya.",
        ));
    }
    video_result(pool, account_id, skill_id, session_id).await
}

#[derive(Debug, Clone)]
pub struct VideoResult {
    pub session_id: Uuid,
    pub menu: &'static SkillMenu,
    /// `IN_PROGRESS`, `NEEDS_REVIEW`, `PASSED`, `FAILED`, atau `EXPIRED`.
    pub status: String,
    pub reason: String,
    pub retry_after: Option<DateTime<Utc>>,
    pub approved_services: Vec<String>,
}

pub async fn video_result(
    pool: &PgPool,
    account_id: Uuid,
    skill_id: &str,
    session_id: Uuid,
) -> AppResult<VideoResult> {
    let (menu, _) = find_skill(skill_id)?;
    let video = find_video(pool, account_id, skill_id, session_id).await?;
    Ok(VideoResult {
        session_id: video.id,
        menu,
        reason: match video.status.as_str() {
            "NEEDS_REVIEW" => format!("{IN_REVIEW} Hasilnya kami kabari lewat aplikasi."),
            _ => video.reason.unwrap_or_default(),
        },
        status: video.status,
        retry_after: video.retry_after,
        approved_services: video.approved_services,
    })
}

/// Video yang masa simpannya habis. Yang berisi pernyataan sah disimpan sebagai bukti.
pub async fn list_expired_videos(pool: &PgPool, limit: i64) -> AppResult<Vec<(Uuid, Uuid)>> {
    let rows = sqlx::query_as(
        "SELECT v.id, v.media_id
         FROM partner.skill_videos v JOIN partner.mitras m ON m.id = v.mitra_id
         WHERE v.media_id IS NOT NULL AND v.purged_at IS NULL
           AND ((v.pledge_confirmed_at IS NULL AND v.status <> 'NEEDS_REVIEW'
                 AND v.submitted_at < NOW() - make_interval(days => $1))
                OR m.closed_at < NOW() - make_interval(days => $3))
         ORDER BY v.submitted_at LIMIT $2",
    )
    .bind(video_kept_days() as i32)
    .bind(limit)
    .bind(PLEDGE_KEPT_DAYS as i32)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn mark_video_purged(pool: &PgPool, video_id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE partner.skill_videos SET purged_at = NOW(), media_id = NULL WHERE id = $1")
        .bind(video_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_show_each_tool_once_and_skip_document_services() {
        let (ac, _) = find_skill("servis_ac").unwrap();
        let steps = guided_steps(ac, "biru 47 sapu", None, Some("Data saya benar."));
        assert_eq!(steps[0].kind, "face");
        assert!(steps[0].label.contains("biru 47 sapu"));
        assert_eq!(steps[1].kind, "pledge");
        assert_eq!(steps.len(), 2 + ac.video_tools().len());

        // Semua jasa smart home selain wifi perlu dokumen, jadi alatnya baru diminta bila dituju.
        let (home, _) = find_skill("smart_home").unwrap();
        assert_eq!(guided_steps(home, "x", None, None).len(), 2);
        let lock = guided_steps(home, "x", Some("kunci_smart_lock"), None);
        assert_eq!(lock[1].service_ids, ["kunci_smart_lock"]);
    }

    #[test]
    fn vehicle_papers_are_asked_per_service() {
        let (moving, _) = find_skill("pindahan_pickup").unwrap();
        assert!(!needs_vehicle_docs(moving, None));
        assert!(!needs_vehicle_docs(moving, Some("angkut_tenaga")));
        assert!(needs_vehicle_docs(moving, Some("angkut_pickup")));
        let (sewage, _) = find_skill("sedot_wc").unwrap();
        assert!(needs_vehicle_docs(sewage, None));
    }

    #[test]
    fn opening_phrase_has_three_words() {
        assert_eq!(opening_phrase().unwrap().split(' ').count(), 3);
    }
}
