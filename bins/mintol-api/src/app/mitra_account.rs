//! Pendaftaran, data kerja, rekening, dan kabar di aplikasi mitra.

use std::collections::BTreeSet;

use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use catalog_pricing::{
    ServiceInfo, list_open_services, list_service_categories,
    wilayah::{DistrictPlace, Place, find_district},
};
use chrono::{DateTime, NaiveDate, Utc};
use partner::{
    MitraRow,
    onboarding::{self, NewRegistration},
    posts::{self, Post},
    repo::BankAccountRow,
    skills::{active_services, requires_original_skck},
    work::{self, WorkChange},
};
use serde::{Deserialize, Serialize};
use shared::AppResult;
use trust_ops::{MediaObjectRow, UploadPurpose, require_owned_upload};
use uuid::Uuid;

use super::{
    AppApi, AppJson, AppQuery, Mitra, account::mitra_status, addresses::sent,
    catalog::payout_channel_name, orders::invalid, payment::pin_of, public::is_ac_type,
};

#[derive(Serialize)]
pub struct AreaView {
    province: Place,
    regency: Place,
    district: Place,
}

impl From<DistrictPlace> for AreaView {
    fn from(place: DistrictPlace) -> Self {
        Self {
            province: place.province,
            regency: place.regency,
            district: place.district,
        }
    }
}

#[derive(Serialize)]
pub struct FileView {
    id: Uuid,
    url: String,
}

fn file_view(state: &AppApi, id: Option<Uuid>) -> Option<FileView> {
    id.map(|id| FileView {
        id,
        url: state.file_url(id),
    })
}

fn app_gender(saved: &str) -> Option<&'static str> {
    match saved {
        "P" => Some("PEREMPUAN"),
        "L" => Some("LAKI_LAKI"),
        _ => None,
    }
}

fn saved_gender(sent: &str) -> AppResult<&'static str> {
    match sent {
        "PEREMPUAN" => Ok("P"),
        "LAKI_LAKI" => Ok("L"),
        _ => Err(invalid("Jenis kelamin tidak dikenal.")),
    }
}

fn known_ac_types(codes: Vec<String>) -> AppResult<Vec<String>> {
    if codes.iter().all(|code| is_ac_type(code)) {
        let unique: BTreeSet<String> = codes.into_iter().collect();
        Ok(unique.into_iter().collect())
    } else {
        Err(invalid("Tipe AC tidak dikenal."))
    }
}

/// Jasa yang dijual di keahlian mitra ini.
pub(super) async fn offered_services(
    state: &AppApi,
    mitra: &MitraRow,
) -> AppResult<Vec<ServiceInfo>> {
    let mut services = list_open_services(state.pool()).await?;
    services.retain(|s| mitra.categories.contains(&s.category));
    Ok(services)
}

/// Nama keahlian yang dikenal mitra, mis. "Kulkas & mesin cuci".
pub(super) async fn skill_names(state: &AppApi, mitra: &MitraRow) -> AppResult<Vec<String>> {
    let categories = list_service_categories(state.pool()).await?;
    Ok(categories
        .into_iter()
        .filter(|c| mitra.categories.contains(&c.id))
        .map(|c| c.partner_name)
        .collect())
}

struct BankInput {
    account_number: String,
    holder_name: String,
}

fn bank_input(number: &str, holder: &str) -> AppResult<BankInput> {
    let account_number: String = number
        .chars()
        .filter(|c| !matches!(c, ' ' | '.' | '-'))
        .collect();
    if !(5..=20).contains(&account_number.len())
        || !account_number.chars().all(|c| c.is_ascii_digit())
    {
        return Err(invalid("Nomor rekening hanya angka, 5–20 digit."));
    }
    let holder_name = holder.trim().to_owned();
    if !(2..=80).contains(&holder_name.chars().count()) {
        return Err(invalid("Isi nama pemilik rekening (2–80 huruf)."));
    }
    Ok(BankInput {
        account_number,
        holder_name,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationView {
    status: &'static str,
    name: Option<String>,
    gender: Option<&'static str>,
    phone_number: String,
    nik_saved: bool,
    district: Option<AreaView>,
    ac_types: Vec<String>,
    categories: Vec<String>,
    category_names: Vec<String>,
    payout_channel_code: Option<String>,
    bank_account_number: Option<String>,
    bank_account_holder_name: Option<String>,
    submitted_at: Option<DateTime<Utc>>,
    rejection_reason: Option<String>,
    qualified: bool,
    /// Resi SKCK tidak diterima untuk keahliannya.
    skck_required_upfront: bool,
    skck_is_receipt: bool,
    skck_due_at: Option<DateTime<Utc>>,
    skck_verified_at: Option<DateTime<Utc>>,
    ktp_photo: Option<FileView>,
    selfie_photo: Option<FileView>,
    skck_photo: Option<FileView>,
    video_consent_photo: Option<FileView>,
}

async fn registration_view(state: &AppApi, account_id: Uuid) -> AppResult<Json<RegistrationView>> {
    let pool = state.pool();
    let mitra = onboarding::ensure_mitra(pool, account_id).await?;
    let (files, skck_required_upfront, banks, category_names) = tokio::try_join!(
        onboarding::find_registration(pool, mitra.id),
        requires_original_skck(pool, mitra.id),
        work::bank_accounts(pool, mitra.id, Utc::now()),
        skill_names(state, &mitra),
    )?;
    // Formulir menampilkan rekening yang terakhir diisi.
    let bank = banks.waiting.map(|(bank, _)| bank).or(banks.current);
    let bank = bank.as_ref();
    Ok(Json(RegistrationView {
        status: mitra_status(Some(&mitra)),
        gender: app_gender(&mitra.gender),
        phone_number: mitra.phone_e164.trim_start_matches('+').to_owned(),
        nik_saved: files.is_nik_saved,
        district: find_district(&mitra.district_code)?.map(AreaView::from),
        ac_types: files.ac_types,
        qualified: !mitra.categories.is_empty(),
        name: Some(mitra.name).filter(|name| !name.is_empty()),
        categories: mitra.categories,
        category_names,
        payout_channel_code: bank.map(|b| channel_code(&b.bank_code)),
        bank_account_number: bank.map(|b| b.account_number.clone()),
        bank_account_holder_name: bank.map(|b| b.holder_name.clone()),
        submitted_at: files.submitted_at,
        rejection_reason: files.rejection_reason,
        skck_required_upfront,
        skck_is_receipt: files.skck_is_receipt,
        skck_due_at: files.skck_due_at,
        skck_verified_at: files.skck_verified_at,
        ktp_photo: file_view(state, files.ktp_media_id),
        selfie_photo: file_view(state, files.selfie_media_id),
        skck_photo: file_view(state, files.skck_media_id),
        video_consent_photo: file_view(state, files.video_consent_media_id),
    }))
}

pub async fn registration(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<RegistrationView>> {
    registration_view(&state, account_id).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationBody {
    name: String,
    gender: Option<String>,
    nik: Option<String>,
    district_code: String,
    ac_types: Vec<String>,
    payout_channel_code: String,
    bank_account_number: String,
    bank_account_holder_name: String,
    ktp_upload_id: Option<Uuid>,
    selfie_upload_id: Option<Uuid>,
    skck_upload_id: Option<Uuid>,
    skck_is_receipt: Option<bool>,
    video_consent_upload_id: Option<Uuid>,
    #[serde(default)]
    accept_terms: bool,
}

async fn owned_file(
    state: &AppApi,
    account_id: Uuid,
    id: Option<Uuid>,
    purpose: UploadPurpose,
) -> AppResult<Option<MediaObjectRow>> {
    match id {
        Some(id) => require_owned_upload(state.pool(), account_id, id, purpose, None)
            .await
            .map(Some),
        None => Ok(None),
    }
}

pub async fn submit_registration(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<RegistrationBody>,
) -> AppResult<Json<RegistrationView>> {
    if !body.accept_terms {
        return Err(invalid("Setujui S&K Partner untuk mendaftar."));
    }
    let name = body.name.trim();
    if !(3..=80).contains(&name.chars().count()) {
        return Err(invalid("Isi nama sesuai e-KTP (3–80 huruf)."));
    }
    if find_district(&body.district_code)?.is_none() {
        return Err(invalid("Kecamatan tidak ditemukan."));
    }
    let gender = body.gender.as_deref().map(saved_gender).transpose()?;
    let ac_types = known_ac_types(body.ac_types)?;
    let bank = bank_input(&body.bank_account_number, &body.bank_account_holder_name)?;
    let (ktp, selfie, skck, video_consent) = tokio::try_join!(
        owned_file(&state, account_id, body.ktp_upload_id, UploadPurpose::Ktp),
        owned_file(
            &state,
            account_id,
            body.selfie_upload_id,
            UploadPurpose::Selfie
        ),
        owned_file(&state, account_id, body.skck_upload_id, UploadPurpose::Skck),
        owned_file(
            &state,
            account_id,
            body.video_consent_upload_id,
            UploadPurpose::VideoConsent
        ),
    )?;
    state
        .partner
        .register_from_app(
            account_id,
            &NewRegistration {
                name,
                gender,
                nik: body.nik.as_deref().filter(|nik| !nik.trim().is_empty()),
                district_code: &body.district_code,
                ac_types: &ac_types,
                bank_code: &body.payout_channel_code,
                account_number: &bank.account_number,
                holder_name: &bank.holder_name,
                ktp: ktp.as_ref(),
                selfie: selfie.as_ref(),
                skck: skck.as_ref(),
                skck_is_receipt: body.skck_is_receipt,
                video_consent: video_consent.as_ref(),
            },
        )
        .await?;
    registration_view(&state, account_id).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkckBody {
    upload_id: Uuid,
    #[serde(default)]
    is_receipt: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkckView {
    skck_photo: Option<FileView>,
    skck_is_receipt: bool,
    skck_due_at: Option<DateTime<Utc>>,
    skck_verified_at: Option<DateTime<Utc>>,
}

pub async fn submit_skck(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<SkckBody>,
) -> AppResult<Json<SkckView>> {
    let photo = require_owned_upload(
        state.pool(),
        account_id,
        body.upload_id,
        UploadPurpose::Skck,
        None,
    )
    .await?;
    let files = state
        .partner
        .save_skck(account_id, &photo, body.is_receipt)
        .await?;
    Ok(Json(SkckView {
        skck_photo: file_view(&state, files.skck_media_id),
        skck_is_receipt: files.skck_is_receipt,
        skck_due_at: files.skck_due_at,
        skck_verified_at: files.skck_verified_at,
    }))
}

#[derive(Serialize)]
pub struct ScheduleView {
    /// 0 = Minggu sampai 6 = Sabtu.
    days: Vec<i32>,
    start: i32,
    end: i32,
    #[serde(rename = "offFrom")]
    off_from: Option<NaiveDate>,
    #[serde(rename = "offUntil")]
    off_until: Option<NaiveDate>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BankView {
    channel_code: String,
    channel_name: String,
    account_number: String,
    account_holder: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    requested_at: Option<DateTime<Utc>>,
}

/// Kode bank yang dikenal aplikasi (`ID_BCA`) dari kode yang tersimpan (`014`).
fn channel_code(bank_code: &str) -> String {
    super::catalog::payout_channel_code(bank_code)
}

fn bank_view(bank: BankAccountRow, requested_at: Option<DateTime<Utc>>) -> BankView {
    BankView {
        channel_code: channel_code(&bank.bank_code),
        channel_name: payout_channel_name(&bank.bank_code),
        account_number: bank.account_number,
        account_holder: bank.holder_name,
        requested_at,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkView {
    status: &'static str,
    district: Option<AreaView>,
    ac_types: Vec<String>,
    categories: Vec<String>,
    category_names: Vec<String>,
    services: Vec<String>,
    allowed_services: Vec<String>,
    bio: Option<String>,
    gender: Option<&'static str>,
    schedule: ScheduleView,
    payout: Option<BankView>,
    pending_payout: Option<BankView>,
}

async fn work_view(state: &AppApi, account_id: Uuid) -> AppResult<Json<WorkView>> {
    let pool = state.pool();
    let mitra = onboarding::ensure_mitra(pool, account_id).await?;
    let offered = service_codes(state, &mitra).await?;
    let (details, allowed_services, banks, category_names) = tokio::try_join!(
        work::find_details(pool, mitra.id),
        work::allowed_services(pool, &mitra, &offered),
        work::bank_accounts(pool, mitra.id, Utc::now()),
        skill_names(state, &mitra),
    )?;
    let mut days: Vec<i32> = mitra.work_days.iter().map(|day| day % 7).collect();
    days.sort_unstable();
    Ok(Json(WorkView {
        status: mitra_status(Some(&mitra)),
        district: find_district(&mitra.district_code)?.map(AreaView::from),
        ac_types: details.ac_types,
        category_names,
        services: if mitra.services.is_empty() {
            allowed_services.clone()
        } else {
            active_services(&mitra)
        },
        allowed_services,
        categories: mitra.categories,
        bio: details.bio,
        gender: app_gender(&mitra.gender),
        schedule: ScheduleView {
            days,
            start: mitra.work_start,
            end: mitra.work_end,
            off_from: mitra.off_from,
            off_until: mitra.off_until,
        },
        payout: banks.current.map(|bank| bank_view(bank, None)),
        pending_payout: banks.waiting.map(|(bank, at)| bank_view(bank, Some(at))),
    }))
}

async fn service_codes(state: &AppApi, mitra: &MitraRow) -> AppResult<Vec<String>> {
    let services = offered_services(state, mitra).await?;
    Ok(services.into_iter().map(|s| s.code).collect())
}

pub async fn get_work(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<WorkView>> {
    work_view(&state, account_id).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkBody {
    district_code: Option<String>,
    ac_types: Option<Vec<String>>,
    services: Option<Vec<String>>,
    bio: Option<String>,
    gender: Option<String>,
    work_days: Option<Vec<i32>>,
    work_start: Option<i32>,
    work_end: Option<i32>,
    #[serde(default, deserialize_with = "sent")]
    off_from: Option<Option<NaiveDate>>,
    #[serde(default, deserialize_with = "sent")]
    off_until: Option<Option<NaiveDate>>,
}

pub async fn change_work(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppJson(body): AppJson<WorkBody>,
) -> AppResult<Json<WorkView>> {
    if let Some(code) = &body.district_code
        && find_district(code)?.is_none()
    {
        return Err(invalid("Kecamatan tidak ditemukan."));
    }
    let is_off_sent = body.off_from.is_some() || body.off_until.is_some();
    let change = WorkChange {
        ac_types: body.ac_types.map(known_ac_types).transpose()?,
        services: body.services,
        bio: body.bio.map(|bio| bio.trim().to_owned()),
        gender: body
            .gender
            .as_deref()
            .map(saved_gender)
            .transpose()?
            .map(str::to_owned),
        // Aplikasi memakai 0 untuk Minggu, sedangkan data kita 7.
        work_days: body
            .work_days
            .map(|days| days.iter().map(|d| if *d == 0 { 7 } else { *d }).collect()),
        work_start: body.work_start,
        work_end: body.work_end,
        off: is_off_sent.then(|| body.off_from.flatten().zip(body.off_until.flatten())),
        district_code: body.district_code,
    };
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    let offered = service_codes(&state, &mitra).await?;
    work::change_work(state.pool(), &mitra, &change, &offered).await?;
    work_view(&state, account_id).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BankBody {
    payout_channel_code: String,
    bank_account_number: String,
    bank_account_holder_name: String,
}

pub async fn change_bank(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    headers: HeaderMap,
    AppJson(body): AppJson<BankBody>,
) -> AppResult<Json<WorkView>> {
    let bank = bank_input(&body.bank_account_number, &body.bank_account_holder_name)?;
    state
        .identity
        .verify_pin_login(account_id, pin_of(&headers))
        .await?;
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    work::change_bank_account(
        state.pool(),
        &mitra,
        &body.payout_channel_code,
        &bank.account_number,
        &bank.holder_name,
    )
    .await?;
    work_view(&state, account_id).await
}

pub async fn cancel_bank_change(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<WorkView>> {
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    work::cancel_bank_change(state.pool(), mitra.id).await?;
    work_view(&state, account_id).await
}

#[derive(Deserialize)]
pub struct PostQuery {
    kind: String,
}

pub async fn list_posts(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    AppQuery(query): AppQuery<PostQuery>,
) -> AppResult<Json<Vec<Post>>> {
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    posts::list_posts(state.pool(), mitra.id, &query.kind)
        .await
        .map(Json)
}

#[derive(Serialize)]
pub struct UnreadView {
    pengumuman: i64,
}

pub async fn unread_posts(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<UnreadView>> {
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    let pengumuman = posts::count_unread_announcements(state.pool(), mitra.id).await?;
    Ok(Json(UnreadView { pengumuman }))
}

#[derive(Serialize)]
pub struct ReadView {
    read: bool,
}

pub async fn read_post(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ReadView>> {
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    posts::mark_read(state.pool(), mitra.id, id).await?;
    Ok(Json(ReadView { read: true }))
}

/// Selalu kosong: aplikasi belum punya layar untuk melaporkan harga suku cadang.
#[derive(Serialize)]
pub struct PriceHintView {
    hint: Option<()>,
}

pub async fn price_hint(_: Mitra) -> Json<PriceHintView> {
    Json(PriceHintView { hint: None })
}
