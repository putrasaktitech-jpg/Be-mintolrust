//! Keahlian mitra: daftar, video pembuktian, izin, saklar jasa, dan sertifikat.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
    http::header,
    response::{Html, IntoResponse},
};
use catalog_pricing::wilayah::find_district;
use chrono::{DateTime, Utc};
use partner::{
    certificates::{self, Certificate},
    onboarding::ensure_mitra,
    skill_catalog::{SkillMenu, SkillTier, find_skill},
    skills::{
        self, SentVideo, SkillStanding, VideoRequest, VideoResult, VideoSession, active_services,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shared::AppResult;
use trust_ops::{UploadPurpose, require_owned_upload};
use uuid::Uuid;

use super::{AppApi, AppJson, Mitra, documents::escape, orders::invalid};

const DISCLAIMER: &str =
    "Sertifikat Kualifikasi Internal Mintol (bukan sertifikat kompetensi BNSP).";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuView {
    id: &'static str,
    name: &'static str,
    /// `praktik` atau `sertifikat`.
    proof: &'static str,
    profile: &'static str,
    profile_label: &'static str,
    tier_count: usize,
}

impl From<&'static SkillMenu> for MenuView {
    fn from(menu: &'static SkillMenu) -> Self {
        Self {
            id: &menu.id,
            name: &menu.name,
            proof: &menu.proof,
            profile: &menu.profile,
            profile_label: &menu.profile_label,
            tier_count: menu.tiers.len(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuProgress {
    #[serde(flatten)]
    menu: MenuView,
    state: &'static str,
    highest_level: i32,
    has_upgrade_available: bool,
}

pub async fn list(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<Vec<MenuProgress>>> {
    let standing = SkillStanding::load(state.pool(), account_id).await?;
    let menus = standing.menus()?;
    Ok(Json(
        menus
            .into_iter()
            .map(|menu| {
                let passed = menu.tiers.iter().filter(|t| standing.has_passed(menu, t));
                let highest_level = passed.map(|t| t.level).max().unwrap_or(0);
                MenuProgress {
                    state: standing.state(menu),
                    highest_level,
                    has_upgrade_available: highest_level > 0
                        && menu.tiers.iter().any(|t| t.level > highest_level),
                    menu: menu.into(),
                }
            })
            .collect(),
    ))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardsView {
    ok: bool,
    acknowledged_at: DateTime<Utc>,
}

pub async fn acknowledge_standards(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<StandardsView>> {
    let acknowledged_at = skills::acknowledge_standards(state.pool(), account_id).await?;
    Ok(Json(StandardsView {
        ok: true,
        acknowledged_at,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierView {
    id: &'static str,
    level: i32,
    label: &'static str,
    summary: &'static str,
    services: &'static [String],
    tools: &'static [String],
    skck_required_upfront: bool,
    certificate_no: Option<String>,
    state: &'static str,
}

#[derive(Serialize)]
pub struct VideoToolView {
    tool: &'static str,
    services: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct ConsentView {
    version: &'static str,
    text: String,
}

#[derive(Serialize)]
pub struct PledgeView {
    text: String,
    notice: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillView {
    categories: Vec<MenuView>,
    category: &'static str,
    base_menu_id: &'static str,
    level: i32,
    tier_label: &'static str,
    tier_summary: &'static str,
    tools: &'static [String],
    license_label: Option<&'static str>,
    license_required: bool,
    license_upload_id: Option<Uuid>,
    license_missing: bool,
    requires_admin_review: bool,
    legal_ref: Option<&'static str>,
    skck_required_upfront: bool,
    skck_missing_for_upgrade: bool,
    prereq_missing: bool,
    certificate_no: Option<String>,
    clinic_only: bool,
    video_tools: Vec<VideoToolView>,
    video_consent: ConsentView,
    /// `null` = pernyataannya sudah pernah dibuat.
    pledge: Option<PledgeView>,
    active_services: Vec<String>,
    unlocked_services: Vec<String>,
    held_services: Vec<String>,
    tiers: Vec<TierView>,
    /// Materi dan kuis tidak dipakai: aplikasi hanya membuktikan keahlian lewat video.
    lessons: [(); 0],
    quiz: Value,
    practical: Value,
    qualified: bool,
    checking_video_session_id: Option<Uuid>,
}

fn skill_view(
    standing: &SkillStanding,
    menu: &'static SkillMenu,
    tier: &'static SkillTier,
) -> AppResult<SkillView> {
    let is_passed = |id: &String| {
        let required = menu.tiers.iter().find(|t| t.id == *id);
        required.is_none_or(|t| standing.has_passed(menu, t))
    };
    let prereq_missing = !tier.requires_tier.as_ref().is_none_or(is_passed);
    let is_in_review = standing.is_in_review(menu);
    let license_upload_id = standing.license_id(menu);
    let qualified = !standing.proven(menu).is_empty();
    let (version, text) = skills::video_consent();
    let practical_status = if qualified {
        "passed"
    } else if is_in_review {
        "needs_review"
    } else {
        "locked"
    };
    Ok(SkillView {
        categories: standing.menus()?.into_iter().map(MenuView::from).collect(),
        category: &tier.id,
        base_menu_id: &menu.id,
        level: tier.level,
        tier_label: &tier.label,
        tier_summary: &tier.summary,
        tools: &tier.tools,
        license_label: tier.license_label.as_deref(),
        license_required: tier.needs_license,
        license_upload_id,
        license_missing: tier.needs_license && license_upload_id.is_none(),
        requires_admin_review: true,
        legal_ref: tier.legal_ref.as_deref(),
        skck_required_upfront: tier.needs_full_skck,
        skck_missing_for_upgrade: standing.lacks_skck(tier),
        prereq_missing,
        certificate_no: standing.certificate_no(tier).map(str::to_owned),
        clinic_only: menu.is_clinic_only,
        video_tools: menu
            .video_tools()
            .into_iter()
            .map(|(tool, services)| VideoToolView { tool, services })
            .collect(),
        video_consent: ConsentView { version, text },
        pledge: standing
            .pledge()
            .map(|(text, notice)| PledgeView { text, notice }),
        active_services: active_services(&standing.mitra),
        unlocked_services: standing.unlocked(menu),
        held_services: standing.held(Utc::now()),
        tiers: menu
            .tiers
            .iter()
            .map(|t| TierView {
                id: &t.id,
                level: t.level,
                label: &t.label,
                summary: &t.summary,
                services: &t.services,
                tools: &t.tools,
                skck_required_upfront: t.needs_full_skck,
                certificate_no: standing.certificate_no(t).map(str::to_owned),
                state: if standing.has_passed(menu, t) {
                    "passed"
                } else if is_in_review {
                    "review"
                } else if t.requires_tier.as_ref().is_none_or(is_passed) {
                    "available"
                } else {
                    "locked"
                },
            })
            .collect(),
        lessons: [],
        quiz: json!({
            "status": "locked", "size": 0, "passMark": 0, "minutes": 0, "retryAt": null
        }),
        practical: json!({
            "status": practical_status, "minutes": 0, "attemptsLeftToday": 0, "attempt": null
        }),
        qualified,
        checking_video_session_id: None,
    })
}

async fn load_skill(state: &AppApi, account_id: Uuid, id: &str) -> AppResult<Json<SkillView>> {
    let (menu, tier) = find_skill(id)?;
    let standing = SkillStanding::load(state.pool(), account_id).await?;
    skill_view(&standing, menu, tier).map(Json)
}

pub async fn get(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<String>,
) -> AppResult<Json<SkillView>> {
    load_skill(&state, account_id, &id).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LicenseBody {
    upload_id: Uuid,
}

async fn require_license(
    state: &AppApi,
    account_id: Uuid,
    id: Uuid,
) -> AppResult<trust_ops::MediaObjectRow> {
    require_owned_upload(state.pool(), account_id, id, UploadPurpose::License, None).await
}

pub async fn save_license(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<String>,
    AppJson(body): AppJson<LicenseBody>,
) -> AppResult<Json<SkillView>> {
    let photo = require_license(&state, account_id, body.upload_id).await?;
    skills::save_license(state.pool(), account_id, &id, &photo).await?;
    load_skill(&state, account_id, &id).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartVideoBody {
    mode: Option<String>,
    target_service: Option<String>,
    sim_upload_id: Option<Uuid>,
    stnk_upload_id: Option<Uuid>,
    stnk_plate: Option<String>,
    #[serde(default)]
    pledge_accepted: bool,
}

#[derive(Serialize)]
pub struct VideoSessionView {
    #[serde(flatten)]
    session: VideoSession,
    tiers: Vec<ResultTier>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultTier {
    id: &'static str,
    level: i32,
    label: &'static str,
    summary: &'static str,
    services: &'static [String],
    tools: &'static [String],
    missing_tools: &'static [String],
}

impl From<&'static SkillTier> for ResultTier {
    fn from(tier: &'static SkillTier) -> Self {
        Self {
            id: &tier.id,
            level: tier.level,
            label: &tier.label,
            summary: &tier.summary,
            services: &tier.services,
            tools: &tier.tools,
            missing_tools: &[],
        }
    }
}

pub async fn start_video(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<String>,
    AppJson(body): AppJson<StartVideoBody>,
) -> AppResult<Json<VideoSessionView>> {
    for photo in [body.sim_upload_id, body.stnk_upload_id]
        .into_iter()
        .flatten()
    {
        require_license(&state, account_id, photo).await?;
    }
    let (menu, _) = find_skill(&id)?;
    let session = skills::start_video(
        state.pool(),
        account_id,
        &id,
        &VideoRequest {
            mode: body.mode,
            target_service: body.target_service.filter(|s| !s.is_empty()),
            sim: body.sim_upload_id,
            stnk: body.stnk_upload_id,
            plate: body.stnk_plate,
            has_accepted_pledge: body.pledge_accepted,
        },
    )
    .await?;
    Ok(Json(VideoSessionView {
        session,
        tiers: menu.tiers.iter().map(ResultTier::from).collect(),
    }))
}

#[derive(Serialize)]
pub struct StepCheck {
    ok: bool,
    hint: &'static str,
    bypassed: bool,
}

/// Server tidak menilai gambar saat merekam; pemeriksanya manusia, setelah video dikirim.
pub async fn check_step(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path((id, session_id)): Path<(String, Uuid)>,
) -> AppResult<Json<StepCheck>> {
    skills::video_result(state.pool(), account_id, &id, session_id).await?;
    Ok(Json(StepCheck {
        ok: true,
        hint: "",
        bypassed: true,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendVideoBody {
    upload_id: Uuid,
    duration_sec: f64,
    consent_verification_accepted: bool,
    #[serde(default)]
    consent_ai_training_accepted: bool,
    device_id: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    #[serde(default)]
    mock_location: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum VideoResultView {
    Checking {
        #[serde(rename = "sessionId")]
        session_id: Uuid,
        status: &'static str,
    },
    Done(Box<DoneVideoView>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoneVideoView {
    session_id: Uuid,
    status: &'static str,
    reason: String,
    retry_after: Option<DateTime<Utc>>,
    service_statuses: BTreeMap<String, &'static str>,
    detected_tools: [(); 0],
    unlocked_tiers: Vec<ResultTier>,
    locked_tiers: Vec<ResultTier>,
    unlocked_services: Vec<String>,
}

fn result_view(result: VideoResult) -> VideoResultView {
    let status = match result.status.as_str() {
        "IN_PROGRESS" => {
            return VideoResultView::Checking {
                session_id: result.session_id,
                status: "CHECKING",
            };
        }
        "PASSED" => "PASSED",
        "NEEDS_REVIEW" => "NEEDS_REVIEW",
        _ => "FAILED",
    };
    let opened = result.approved_services;
    let (unlocked, locked): (Vec<_>, Vec<_>) = result
        .menu
        .tiers
        .iter()
        .partition(|t| t.services.iter().any(|s| opened.contains(s)));
    VideoResultView::Done(Box::new(DoneVideoView {
        session_id: result.session_id,
        status,
        reason: result.reason,
        retry_after: result.retry_after,
        service_statuses: opened.iter().map(|s| (s.clone(), "ACTIVE")).collect(),
        detected_tools: [],
        unlocked_tiers: unlocked.into_iter().map(ResultTier::from).collect(),
        locked_tiers: locked.into_iter().map(ResultTier::from).collect(),
        unlocked_services: opened,
    }))
}

pub async fn send_video(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path((id, session_id)): Path<(String, Uuid)>,
    AppJson(body): AppJson<SendVideoBody>,
) -> AppResult<Json<VideoResultView>> {
    let pool = state.pool();
    let media = require_owned_upload(
        pool,
        account_id,
        body.upload_id,
        UploadPurpose::Practical,
        None,
    )
    .await?;
    if !media.content_type.starts_with("video/") {
        return Err(invalid("Kirim videonya, bukan foto."));
    }
    let result = skills::submit_video(
        pool,
        account_id,
        &id,
        session_id,
        &SentVideo {
            media: &media,
            duration_sec: body.duration_sec.round() as i32,
            has_consented: body.consent_verification_accepted,
            allows_ai_training: body.consent_ai_training_accepted,
            device_id: body.device_id.as_deref().filter(|id| id.len() <= 200),
            at: body.latitude.zip(body.longitude),
            is_location_mocked: body.mock_location,
        },
    )
    .await?;
    Ok(Json(result_view(result)))
}

pub async fn video_result(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path((id, session_id)): Path<(String, Uuid)>,
) -> AppResult<Json<VideoResultView>> {
    let result = skills::video_result(state.pool(), account_id, &id, session_id).await?;
    Ok(Json(result_view(result)))
}

#[derive(Deserialize)]
pub struct ServicesBody {
    services: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicesView {
    menu_id: &'static str,
    active_services: Vec<String>,
    unlocked_services: Vec<String>,
}

pub async fn toggle_services(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<String>,
    AppJson(body): AppJson<ServicesBody>,
) -> AppResult<Json<ServicesView>> {
    let (menu, _) = find_skill(&id)?;
    let (active_services, unlocked_services) =
        skills::toggle_services(state.pool(), account_id, &id, &body.services).await?;
    Ok(Json(ServicesView {
        menu_id: &menu.id,
        active_services,
        unlocked_services,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificateView {
    id: Uuid,
    category: String,
    certificate_no: String,
    level: i32,
    title: String,
    summary: String,
    services: Vec<String>,
    partner_name: String,
    area: String,
    issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    active: bool,
    inactive_reason: Option<&'static str>,
    verify_path: String,
    disclaimer: &'static str,
}

fn area_of(certificate: &Certificate) -> AppResult<String> {
    Ok(find_district(&certificate.district_code)?.map_or_else(
        || "-".to_owned(),
        |place| format!("{}, {}", place.district.name, place.regency.name),
    ))
}

pub async fn certificates(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<Vec<CertificateView>>> {
    let mitra = ensure_mitra(state.pool(), account_id).await?;
    let all = certificates::list_certificates(state.pool(), mitra).await?;
    let views: AppResult<Vec<CertificateView>> = all
        .into_iter()
        .map(|c| {
            Ok(CertificateView {
                area: area_of(&c)?,
                verify_path: format!("/sertifikat/{}", c.certificate_no),
                active: c.inactive_reason.is_none(),
                disclaimer: DISCLAIMER,
                id: c.id,
                category: c.category,
                certificate_no: c.certificate_no,
                level: c.level,
                title: c.title,
                summary: c.summary,
                services: c.services,
                partner_name: c.partner_name,
                issued_at: c.issued_at,
                expires_at: c.expires_at,
                inactive_reason: c.inactive_reason,
            })
        })
        .collect();
    views.map(Json)
}

/// Dibuka siapa saja dari kode QR di sertifikat.
pub async fn certificate_page(
    State(state): State<AppApi>,
    Path(number): Path<String>,
) -> AppResult<impl IntoResponse> {
    let certificate = certificates::find_certificate(state.pool(), &number).await?;
    let (status, color) = certificate
        .inactive_reason
        .map_or(("Aktif", "#157347"), |reason| (reason, "#b02a37"));
    let html = include_str!("certificate.html")
        .replace("{{status}}", &escape(status))
        .replace("{{color}}", color)
        .replace("{{title}}", &escape(&certificate.title))
        .replace("{{number}}", &escape(&certificate.certificate_no))
        .replace("{{area}}", &escape(&area_of(&certificate)?))
        .replace(
            "{{expires}}",
            &certificate.expires_at.format("%d/%m/%Y").to_string(),
        )
        .replace("{{disclaimer}}", DISCLAIMER)
        .replace("{{name}}", &escape(&certificate.partner_name));
    Ok(([(header::CACHE_CONTROL, "no-store")], Html(html)))
}
