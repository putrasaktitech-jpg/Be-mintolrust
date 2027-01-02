//! Penawaran pesanan ke mitra: siapa ditawari, berapa lama, dan apa yang terjadi bila tidak ada
//! yang mau.

use catalog_pricing::find_services;
use chrono::{DateTime, Duration, Utc};
use partner::PartnerNeed;
use shared::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    partner_quality::review_offers,
    pool::{Candidate, SearchedVisit, list_candidates, point},
    repo::{self, NewOffer, OrderRow},
    schedule::visit_window_start,
    state_machine::VisitSlot,
};

const OFFER_FANOUT: usize = 5;
const OFFER_TTL_MINUTES: i64 = 5;
/// Jadwal yang masih jauh: mitra boleh sedang bekerja atau istirahat.
const SCHEDULED_OFFER_TTL_MINUTES: i64 = 60;
/// Mitra pilihan pelanggan ditawari sendirian selama ini.
const PREFERRED_OFFER_TTL_MINUTES: i64 = 3;
/// Jadwal lebih jauh dari ini ditawarkan ke satu mitra dalam satu waktu.
const ONE_BY_ONE_BEFORE_HOURS: i64 = 6;

/// Pelanggan level Gold: sekian mitra terdekat diurutkan dari nilainya.
const TOP_RATED_POOL: usize = 30;
/// Mitra yang belum pernah dinilai.
const UNRATED_STARS: f64 = 4.5;

/// Kebutuhan mitra untuk satu pesanan. Varian dan jenis kelamin mengikuti jasa utamanya.
#[must_use]
pub fn need_of<'a>(order: &'a OrderRow, category: &'a str) -> PartnerNeed<'a> {
    PartnerNeed {
        category,
        service: &order.service_code,
        variant: &order.variant_code,
        district_code: &order.district_code,
        location: point(order.lat, order.lng),
        gender: order.partner_gender.as_deref(),
        customer_id: order.customer_id,
    }
}

/// Kategori jasa pesanan, termasuk jasa yang sudah tidak dijual.
pub async fn category_of(pool: &PgPool, service_code: &str) -> AppResult<String> {
    find_services(pool, &[service_code.to_owned()])
        .await?
        .remove(service_code)
        .map(|service| service.category)
        .ok_or_else(|| AppError::Internal(format!("Layanan {service_code} hilang dari katalog.")))
}

/// Menjaga tawaran sebuah pesanan tetap berjalan ke mitra yang belum pernah ditawari pesanan ini.
/// Pesanan yang sudah dekat ditawarkan ke beberapa mitra sekaligus, siapa cepat dia dapat; jadwal
/// yang masih jauh ke satu mitra dalam satu waktu supaya tidak diperebutkan.
pub async fn top_up_offers(pool: &PgPool, order_id: Uuid) -> AppResult<usize> {
    let now = Utc::now();
    let Some(order) = repo::find_order_by_id(pool, order_id).await? else {
        return Ok(0);
    };
    if order.status != "SEARCHING"
        || order.needs_slot_at.is_some()
        || order.search_expires_at <= now
    {
        return Ok(0);
    }
    let slot = VisitSlot::parse(&order.visit_slot)?;
    let searched = SearchedVisit {
        order_id: Some(order_id),
        group_id: order.group_id,
    };
    // Satu grup ditawarkan ke beberapa mitra sekaligus, karena banyak rumah yang menunggu.
    let far_away = order.group_id.is_none()
        && visit_window_start(order.visit_date, slot, &order.district_code)?
            .is_some_and(|start| start - now > Duration::hours(ONE_BY_ONE_BEFORE_HOURS));
    let limit = if far_away { 1 } else { OFFER_FANOUT };

    let previous = repo::list_order_offers(pool, order_id).await?;
    let pending: Vec<_> = previous
        .iter()
        .filter(|o| o.status == "PENDING" && o.expires_at > now)
        .collect();
    if pending.len() >= limit || pending.iter().any(|o| o.is_preferred) {
        return Ok(0);
    }

    let tried = repo::list_offered_mitra_ids(pool, order_id).await?;
    let category = category_of(pool, &order.service_code).await?;
    let need = need_of(&order, &category);
    let mut candidates: Vec<Candidate> =
        list_candidates(pool, &need, order.visit_date, slot, searched, now)
            .await?
            .into_iter()
            .filter(|c| !tried.contains(&c.mitra_id))
            .collect();

    if order.top_rated_first {
        put_top_rated_first(pool, &mut candidates).await?;
    }

    let expires_in = |minutes: i64| (now + Duration::minutes(minutes)).min(order.search_expires_at);
    let preferred = order
        .preferred_mitra_id
        .filter(|id| candidates.iter().any(|c| c.mitra_id == *id));
    let offers: Vec<NewOffer> = match preferred {
        Some(mitra_id) => vec![NewOffer {
            mitra_id,
            expires_at: expires_in(PREFERRED_OFFER_TTL_MINUTES),
            is_preferred: true,
            no_penalty: false,
        }],
        None => candidates
            .into_iter()
            .map(|c| NewOffer {
                mitra_id: c.mitra_id,
                expires_at: expires_in(if far_away {
                    SCHEDULED_OFFER_TTL_MINUTES
                } else {
                    OFFER_TTL_MINUTES
                }),
                is_preferred: false,
                // Tawaran untuk hari lain bukan kewajiban siaga: diam tidak dihukum.
                no_penalty: slot != VisitSlot::Asap || !c.is_online,
            })
            .take(limit)
            .collect(),
    };
    repo::insert_offers(pool, &order, &offers, limit).await
}

/// Hanya mitra terdekat yang diurutkan ulang, supaya yang datang tidak dari ujung kota.
async fn put_top_rated_first(pool: &PgPool, candidates: &mut [Candidate]) -> AppResult<()> {
    let nearest = candidates.len().min(TOP_RATED_POOL);
    let nearest = &mut candidates[..nearest];
    let ids: Vec<Uuid> = nearest.iter().map(|c| c.mitra_id).collect();
    let stars = repo::list_average_stars(pool, &ids).await?;
    let of = |c: &Candidate| stars.get(&c.mitra_id).copied().unwrap_or(UNRATED_STARS);
    nearest.sort_by(|a, b| of(b).total_cmp(&of(a)));
    Ok(())
}

/// Setelah mitra lepas dari pesanan: cari pengganti di jam yang sama. Bila tidak ada, pelanggan
/// memilih jam baru; pesanannya tidak dibatalkan sepihak.
pub async fn find_replacement(pool: &PgPool, order_id: Uuid) -> AppResult<()> {
    if top_up_offers(pool, order_id).await? == 0 {
        repo::ask_new_slot(pool, order_id).await?;
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct SweepReport {
    pub offered: usize,
    pub needs_slot: usize,
    pub expired: usize,
}

/// Satu putaran penyapu pesanan yang masih mencari mitra; aman dijalankan berulang.
pub async fn sweep_searching_orders(pool: &PgPool) -> AppResult<SweepReport> {
    let mut report = SweepReport::default();
    for mitra_id in repo::expire_unanswered_offers(pool).await? {
        if let Err(err) = review_offers(pool, mitra_id).await {
            tracing::error!(%mitra_id, error = %err, "penilaian tawaran mitra gagal");
        }
    }
    report.expired = repo::expire_orders_without_new_slot(pool).await?;
    for order_id in repo::list_unanswered_searches(pool).await? {
        if repo::ask_new_slot(pool, order_id).await? {
            report.needs_slot += 1;
        }
    }
    for order_id in repo::list_searching_order_ids(pool).await? {
        // Satu pesanan bermasalah tidak boleh menahan pencarian pesanan lain.
        match keep_searching(pool, order_id).await {
            Ok(Step::Offered(count)) => report.offered += count,
            Ok(Step::NeedsSlot) => report.needs_slot += 1,
            Ok(Step::Waiting) => {}
            Err(err) => tracing::error!(%order_id, error = %err, "pencarian mitra gagal"),
        }
    }
    Ok(report)
}

enum Step {
    Offered(usize),
    NeedsSlot,
    Waiting,
}

async fn keep_searching(pool: &PgPool, order_id: Uuid) -> AppResult<Step> {
    let offered = top_up_offers(pool, order_id).await?;
    if offered > 0 {
        return Ok(Step::Offered(offered));
    }
    if has_run_out_of_partners(pool, order_id, Utc::now()).await?
        && repo::ask_new_slot(pool, order_id).await?
    {
        return Ok(Step::NeedsSlot);
    }
    Ok(Step::Waiting)
}

/// Semua mitra yang bisa sudah ditawari dan tidak ada yang mau: pelanggan tidak perlu menunggu
/// batas pencarian habis untuk memilih jam lain.
async fn has_run_out_of_partners(
    pool: &PgPool,
    order_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let offers = repo::list_order_offers(pool, order_id).await?;
    if offers.iter().any(|o| o.status == "PENDING") {
        return Ok(false);
    }
    let Some(last) = offers.iter().map(|o| o.created_at).max() else {
        return Ok(false);
    };
    let Some(order) = repo::find_order_by_id(pool, order_id).await? else {
        return Ok(false);
    };
    let grace = if order.visit_slot == VisitSlot::Asap.as_str() {
        OFFER_TTL_MINUTES
    } else {
        SCHEDULED_OFFER_TTL_MINUTES
    };
    Ok(now - last >= Duration::minutes(grace))
}
