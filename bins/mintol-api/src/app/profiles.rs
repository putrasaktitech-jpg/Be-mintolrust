//! Profil mitra yang dilihat pelanggan, dan mitra favoritnya. Tanpa kontak dan rekening.

use axum::{
    Json,
    extract::{Path, State},
};
use catalog_pricing::{CartLine, ServiceInfo, quote_cart, wilayah::find_district};
use chrono::{DateTime, Utc};
use orders_dispatch::partner_reviews::{self, RatingSummary, ReviewRow};
use partner::{MitraRow, favorites, onboarding, work};
use realtime_comms::order_events::polite_name;
use serde::Serialize;
use shared::AppResult;
use uuid::Uuid;

use super::{
    AppApi, Customer, Mitra,
    mitra_account::{offered_services, skill_names},
    public::ac_type_label,
};

/// Lencana mutu baru tampil sesudah cukup pekerjaan dengan skor baik; skor rendah tidak
/// ditampilkan ke pelanggan.
const BADGE_MIN_JOBS: i64 = 3;
const BADGE_MIN_SCORE: i32 = 85;
const WASH_SERVICE: &str = "cuci";

#[derive(Serialize)]
pub struct RatingCategories {
    kebersihan: Option<f64>,
    ketepatan: Option<f64>,
    komunikasi: Option<f64>,
    harga: Option<f64>,
}

#[derive(Serialize)]
pub struct RatingView {
    average: Option<f64>,
    count: i64,
    categories: RatingCategories,
}

impl From<RatingSummary> for RatingView {
    fn from(rating: RatingSummary) -> Self {
        Self {
            average: rating.average,
            count: rating.count,
            categories: RatingCategories {
                kebersihan: rating.kebersihan,
                ketepatan: rating.ketepatan,
                komunikasi: rating.komunikasi,
                harga: rating.harga,
            },
        }
    }
}

#[derive(Serialize)]
pub struct TagCount {
    tag: String,
    count: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewView {
    stars: i32,
    tags: Vec<String>,
    comment: Option<String>,
    /// Nama depan saja supaya pelanggan tidak bisa dilacak dari ulasannya.
    reviewer_name: Option<String>,
    created_at: DateTime<Utc>,
}

impl From<ReviewRow> for ReviewView {
    fn from(row: ReviewRow) -> Self {
        let has_name = !row.contact_name.trim().is_empty();
        Self {
            stars: row.stars,
            tags: row.tags,
            comment: Some(row.comment).filter(|c| !c.is_empty()),
            reviewer_name: has_name.then(|| polite_name(&row.contact_name)),
            created_at: row.created_at,
        }
    }
}

#[derive(Serialize)]
pub struct ServiceLink {
    id: String,
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileView {
    id: Uuid,
    name: String,
    area: Option<String>,
    bio: Option<String>,
    online: bool,
    verified_at: Option<DateTime<Utc>>,
    joined_at: DateTime<Utc>,
    jobs_done: i64,
    quality_badge: bool,
    rating: RatingView,
    top_tags: Vec<TagCount>,
    recent_reviews: Vec<ReviewView>,
    ac_types: Vec<String>,
    skills: Vec<String>,
    services: Vec<ServiceLink>,
    cuci_price_from: Option<i64>,
    /// Hanya untuk pelanggan.
    #[serde(skip_serializing_if = "Option::is_none")]
    favorite: Option<bool>,
}

fn area_label(mitra: &MitraRow) -> AppResult<Option<String>> {
    Ok(find_district(&mitra.district_code)?
        .map(|place| format!("{}, {}", place.district.name, place.regency.name)))
}

fn public_name(mitra: &MitraRow) -> String {
    match mitra.name.trim() {
        "" => "Partner Mintol".to_owned(),
        name => name.to_owned(),
    }
}

/// Harga cuci AC termurah di antara tipe yang dikuasai, sama dengan yang dibayar di checkout.
fn wash_price_from(services: &[ServiceInfo], ac_types: &[String]) -> Option<i64> {
    let wash = services.iter().find(|s| s.code == WASH_SERVICE)?;
    let menu = std::collections::HashMap::from([(wash.code.clone(), wash.clone())]);
    ac_types
        .iter()
        .filter_map(|variant| {
            let line = CartLine {
                service: wash.code.clone(),
                variant: variant.clone(),
                units: 1,
            };
            quote_cart(&menu, &line, &[]).ok()
        })
        .map(|quote| quote.breakdown.locked_total.0)
        .min()
}

async fn profile_view(
    state: &AppApi,
    mitra: MitraRow,
    favorite: Option<bool>,
) -> AppResult<ProfileView> {
    let pool = state.pool();
    let (record, tags, reviews, details, mut services, skills) = tokio::try_join!(
        partner_reviews::track_record(pool, mitra.id),
        partner_reviews::top_tags(pool, mitra.id),
        partner_reviews::recent_reviews(pool, mitra.id),
        work::find_details(pool, mitra.id),
        offered_services(state, &mitra),
        skill_names(state, &mitra),
    )?;
    services.retain(|s| mitra.services.is_empty() || mitra.services.contains(&s.code));
    Ok(ProfileView {
        id: mitra.id,
        name: public_name(&mitra),
        area: area_label(&mitra)?,
        bio: details.bio,
        online: mitra.is_online,
        verified_at: details.reviewed_at,
        joined_at: details.created_at,
        jobs_done: record.jobs_done,
        quality_badge: record.jobs_done >= BADGE_MIN_JOBS && mitra.quality_score >= BADGE_MIN_SCORE,
        rating: record.rating.into(),
        top_tags: tags
            .into_iter()
            .map(|(tag, count)| TagCount { tag, count })
            .collect(),
        recent_reviews: reviews.into_iter().map(ReviewView::from).collect(),
        cuci_price_from: wash_price_from(&services, &details.ac_types),
        ac_types: details
            .ac_types
            .iter()
            .map(|code| ac_type_label(code).to_owned())
            .collect(),
        skills,
        services: services
            .into_iter()
            .map(|s| ServiceLink {
                id: s.code,
                name: s.name,
            })
            .collect(),
        favorite,
    })
}

pub async fn own_profile(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<ProfileView>> {
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    profile_view(&state, mitra, None).await.map(Json)
}

pub async fn mitra_profile(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ProfileView>> {
    let mitra = favorites::find_public_mitra(state.pool(), id).await?;
    let saved = favorites::list_favorites(state.pool(), account_id).await?;
    profile_view(&state, mitra, Some(saved.contains(&id)))
        .await
        .map(Json)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FavoriteMitra {
    id: Uuid,
    name: String,
    area: Option<String>,
    online: bool,
    jobs_done: i64,
    rating: Option<f64>,
    rating_count: i64,
}

pub async fn list_favorites(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<Vec<FavoriteMitra>>> {
    let pool = state.pool();
    let mut views = Vec::new();
    for id in favorites::list_favorites(pool, account_id).await? {
        let mitra = favorites::find_public_mitra(pool, id).await?;
        let record = partner_reviews::track_record(pool, id).await?;
        views.push(FavoriteMitra {
            id,
            name: public_name(&mitra),
            area: area_label(&mitra)?,
            online: mitra.is_online,
            jobs_done: record.jobs_done,
            rating: record.rating.average,
            rating_count: record.rating.count,
        });
    }
    Ok(Json(views))
}

#[derive(Serialize)]
pub struct FavoriteState {
    favorite: bool,
}

pub async fn add_favorite(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<FavoriteState>> {
    favorites::add_favorite(state.pool(), account_id, id).await?;
    Ok(Json(FavoriteState { favorite: true }))
}

pub async fn remove_favorite(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<FavoriteState>> {
    favorites::remove_favorite(state.pool(), account_id, id).await?;
    Ok(Json(FavoriteState { favorite: false }))
}
