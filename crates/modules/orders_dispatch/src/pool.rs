//! Satu-satunya sumber jawaban "siapa yang bisa datang, dan kapan". Pilihan jam di aplikasi,
//! pemeriksaan saat memesan, dan penawaran ke mitra memakai hitungan yang sama, jadi jam yang
//! tampil memang ada mitranya.

use std::collections::{HashMap, HashSet};

use catalog_pricing::find_services;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use partner::{PartnerNeed, PoolPartner, list_capable_partners, regency_of};
use shared::{AppResult, LatLng, eta_minutes};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    repo::{self, PartnerJobRow},
    schedule::{BOOKABLE_DAYS, VISIT_SLOTS, is_slot_open, local_time},
    state_machine::VisitSlot,
};

/// Perkiraan jarak bila posisi salah satu pihak tidak diketahui.
const SAME_DISTRICT_KM: f64 = 3.0;
const SAME_REGENCY_KM: f64 = 12.0;
/// "Paling cepat" hanya dijanjikan bila ada mitra siap sedekat ini.
const ASAP_MAX_KM: f64 = 10.0;
/// Mitra disebut sama dekatnya bila selisihnya di bawah ini; di dalamnya mutu yang menentukan.
const DISTANCE_BUCKET_KM: f64 = 2.0;
/// Jeda menyiapkan alat sebelum berangkat.
const PREP_MINUTES: i64 = 15;
/// Jeda minimal antara pekerjaan "paling cepat" dan jadwal berikutnya.
const ASAP_CLEAR_HOURS: i32 = 2;
/// Mitra menunggu di lokasi sampai lunas; setelah ini tim yang menangani tagihannya.
pub(crate) const WAIT_PAYMENT_HOURS: i64 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub mitra_id: Uuid,
    pub km: f64,
    pub quality: i32,
    pub is_online: bool,
}

#[derive(Debug, Clone)]
pub struct SlotOption {
    pub slot: VisitSlot,
    pub is_available: bool,
}

#[derive(Debug, Clone)]
pub struct DayOption {
    pub date: NaiveDate,
    pub slots: Vec<SlotOption>,
}

#[derive(Debug, Clone)]
pub struct VisitOptions {
    /// Perkiraan menit sampai mitra tiba; `None` bila tidak ada yang siap sekarang.
    pub asap_eta_minutes: Option<i64>,
    pub days: Vec<DayOption>,
}

impl VisitOptions {
    #[must_use]
    pub fn is_available(&self, date: NaiveDate, slot: VisitSlot) -> bool {
        if slot == VisitSlot::Asap {
            return self.asap_eta_minutes.is_some();
        }
        self.days
            .iter()
            .filter(|day| day.date == date)
            .flat_map(|day| &day.slots)
            .any(|option| option.slot == slot && option.is_available)
    }
}

/// Kunjungan yang dicarikan mitra: pesanannya sendiri dan rumah lain di grupnya bukan bentrokan.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchedVisit {
    pub order_id: Option<Uuid>,
    pub group_id: Option<Uuid>,
}

impl SearchedVisit {
    const fn of_order(order_id: Option<Uuid>) -> Self {
        Self {
            order_id,
            group_id: None,
        }
    }
}

/// Mitra yang cocok beserta pekerjaan yang sedang mereka pegang.
struct Pool {
    partners: Vec<PoolPartner>,
    jobs: Vec<PartnerJobRow>,
}

impl PartnerJobRow {
    fn is_working(&self) -> bool {
        matches!(
            self.status.as_str(),
            "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS"
        )
    }

    fn is_booked(&self) -> bool {
        self.status == "ASSIGNED" || self.is_working()
    }
}

/// Mitra yang belum pernah menyelesaikan pesanan hanya boleh memegang satu: bila ternyata tidak
/// bisa bekerja, paling banyak satu pelanggan yang kecewa.
async fn load_pool(
    pool: &PgPool,
    need: &PartnerNeed<'_>,
    visit: SearchedVisit,
    now: DateTime<Utc>,
) -> AppResult<Pool> {
    let mut partners = list_capable_partners(pool, need).await?;
    let ids: Vec<Uuid> = partners.iter().map(|p| p.id).collect();
    let flagged: HashSet<Uuid> = repo::list_mitras_avoiding_customer(pool, need.customer_id)
        .await?
        .into_iter()
        .collect();
    let experienced: HashSet<Uuid> = repo::list_mitras_with_completed_job(pool, &ids)
        .await?
        .into_iter()
        .collect();
    let mut jobs = repo::list_partner_jobs(pool, &ids).await?;
    jobs.retain(|job| {
        Some(job.order_id) != visit.order_id
            && (visit.group_id.is_none() || job.group_id != visit.group_id)
            && (job.is_booked()
                || job
                    .work_done_at
                    .is_some_and(|at| now - at < Duration::hours(WAIT_PAYMENT_HOURS)))
    });
    let stuck: HashSet<Uuid> = jobs
        .iter()
        .filter(|job| job.is_stuck)
        .map(|job| job.mitra_id)
        .collect();
    let holding: HashSet<Uuid> = jobs.iter().map(|job| job.mitra_id).collect();
    partners.retain(|p| {
        !flagged.contains(&p.id)
            && !stuck.contains(&p.id)
            && (experienced.contains(&p.id) || !holding.contains(&p.id))
    });
    Ok(Pool { partners, jobs })
}

fn distance_of(partner: &PoolPartner, need: &PartnerNeed<'_>) -> f64 {
    match (partner.position(), need.location) {
        (Some(from), Some(home)) => from.distance_km(home),
        _ if partner.district_code == need.district_code => SAME_DISTRICT_KM,
        _ => SAME_REGENCY_KM,
    }
}

/// Terdekat dulu; di jarak yang mirip, yang harinya lebih kosong lalu yang bermutu lebih tinggi.
fn rank(
    partners: Vec<&PoolPartner>,
    need: &PartnerNeed<'_>,
    day_load: &HashMap<Uuid, usize>,
) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = partners
        .into_iter()
        .map(|p| Candidate {
            mitra_id: p.id,
            km: distance_of(p, need),
            quality: p.quality_score,
            is_online: p.is_online,
        })
        .collect();
    let bucket = |c: &Candidate| (c.km / DISTANCE_BUCKET_KM).floor() as i64;
    let load = |c: &Candidate| day_load.get(&c.mitra_id).copied().unwrap_or(0);
    candidates.sort_by(|a, b| {
        bucket(a)
            .cmp(&bucket(b))
            .then(load(a).cmp(&load(b)))
            .then(b.quality.cmp(&a.quality))
            .then(a.km.total_cmp(&b.km))
    });
    candidates
}

impl Pool {
    /// Online, selfie segar, tidak sedang bekerja, dan tidak ada jadwal sebentar lagi.
    fn ready(&self, need: &PartnerNeed<'_>, now: DateTime<Utc>) -> AppResult<Vec<Candidate>> {
        let (today, hour) = local_time(now, need.district_code)?;
        let mut busy = HashSet::new();
        for job in &self.jobs {
            let blocks_now = match VisitSlot::parse(&job.visit_slot)?.hours() {
                _ if job.status != "ASSIGNED" => true,
                None => true,
                Some((start, end)) => {
                    job.visit_date == today && end > hour && start <= hour + ASAP_CLEAR_HOURS
                }
            };
            if blocks_now {
                busy.insert(job.mitra_id);
            }
        }
        let free = self
            .partners
            .iter()
            .filter(|p| p.is_online && p.has_fresh_selfie(now) && !busy.contains(&p.id))
            .collect();
        Ok(rank(free, need, &HashMap::new()))
    }

    /// Jam kerjanya cocok dan jam itu belum terisi; tidak harus sedang online.
    fn free_at(&self, date: NaiveDate, slot: VisitSlot, now: DateTime<Utc>) -> Vec<&PoolPartner> {
        let Some((start, end)) = slot.hours() else {
            return Vec::new();
        };
        let taken: HashSet<Uuid> = self
            .jobs
            .iter()
            .filter(|j| j.is_booked() && j.visit_date == date && j.visit_slot == slot.as_str())
            .map(|j| j.mitra_id)
            .collect();
        self.partners
            .iter()
            .filter(|p| {
                p.is_recently_active(now) && p.works_at(date, start, end) && !taken.contains(&p.id)
            })
            .collect()
    }
}

/// Mitra untuk satu waktu kunjungan, terbaik lebih dulu.
pub async fn list_candidates(
    pool: &PgPool,
    need: &PartnerNeed<'_>,
    date: NaiveDate,
    slot: VisitSlot,
    visit: SearchedVisit,
    now: DateTime<Utc>,
) -> AppResult<Vec<Candidate>> {
    let partners = load_pool(pool, need, visit, now).await?;
    if slot == VisitSlot::Asap {
        return partners.ready(need, now);
    }
    let mut day_load: HashMap<Uuid, usize> = HashMap::new();
    for job in &partners.jobs {
        if job.is_booked() && job.visit_date == date {
            *day_load.entry(job.mitra_id).or_default() += 1;
        }
    }
    let able = rank(partners.free_at(date, slot, now), need, &day_load);
    // Mitra yang masih menimbang tawaran lain di jam yang sama hanya dipakai bila tidak ada lagi.
    let reserved: HashSet<Uuid> =
        repo::list_reserved_mitras(pool, date, slot.as_str(), visit.group_id)
            .await?
            .into_iter()
            .collect();
    let free: Vec<Candidate> = able
        .iter()
        .filter(|c| !reserved.contains(&c.mitra_id))
        .cloned()
        .collect();
    Ok(if free.is_empty() { able } else { free })
}

/// Pilihan waktu yang benar-benar ada mitranya, dikurangi pesanan lain yang sedang dicarikan.
pub async fn list_visit_options(
    pool: &PgPool,
    need: &PartnerNeed<'_>,
    except_order: Option<Uuid>,
    now: DateTime<Utc>,
) -> AppResult<VisitOptions> {
    let partners = load_pool(pool, need, SearchedVisit::of_order(except_order), now).await?;
    let mut waiting = repo::list_waiting_visits(pool, regency_of(need.district_code)).await?;
    let codes: Vec<String> = waiting.iter().map(|w| w.service_code.clone()).collect();
    let services = find_services(pool, &codes).await?;
    waiting.retain(|w| {
        Some(w.order_id) != except_order
            && services
                .get(&w.service_code)
                .is_some_and(|s| s.category == need.category)
    });
    let demand = |date: Option<NaiveDate>, slot: VisitSlot| {
        waiting
            .iter()
            .filter(|w| date.is_none_or(|d| d == w.visit_date) && w.visit_slot == slot.as_str())
            .count()
    };

    let near: Vec<Candidate> = partners
        .ready(need, now)?
        .into_iter()
        .filter(|c| c.km <= ASAP_MAX_KM)
        .collect();
    let asap_eta_minutes = near
        .first()
        .filter(|_| near.len() > demand(None, VisitSlot::Asap))
        .map(|nearest| round_up_to_five(eta_minutes(nearest.km) + PREP_MINUTES));

    let (today, _) = local_time(now, need.district_code)?;
    let mut days = Vec::new();
    for offset in 0..BOOKABLE_DAYS {
        let date = today + Duration::days(offset);
        let mut slots = Vec::with_capacity(VISIT_SLOTS.len());
        for slot in VISIT_SLOTS {
            let is_available = is_slot_open(date, slot, need.district_code, now)?
                && partners.free_at(date, slot, now).len() > demand(Some(date), slot);
            slots.push(SlotOption { slot, is_available });
        }
        days.push(DayOption { date, slots });
    }
    Ok(VisitOptions {
        asap_eta_minutes,
        days,
    })
}

fn round_up_to_five(minutes: i64) -> i64 {
    (minutes + 4) / 5 * 5
}

/// Mitra yang sudah memegang pesanan ini masih bisa datang di jadwal baru.
pub async fn can_keep_partner(
    pool: &PgPool,
    need: &PartnerNeed<'_>,
    mitra_id: Uuid,
    order_id: Uuid,
    date: NaiveDate,
    slot: VisitSlot,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let partners = load_pool(pool, need, SearchedVisit::of_order(Some(order_id)), now).await?;
    Ok(partners
        .free_at(date, slot, now)
        .iter()
        .any(|p| p.id == mitra_id))
}

/// Titik alamat pesanan, bila pelanggan menandainya di peta.
#[must_use]
pub fn point(lat: Option<f64>, lng: Option<f64>) -> Option<LatLng> {
    lat.zip(lng).map(|(lat, lng)| LatLng { lat, lng })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: LatLng = LatLng {
        lat: -6.2442,
        lng: 106.7989,
    };

    fn partner(lat: Option<f64>, quality: i32) -> PoolPartner {
        PoolPartner {
            id: Uuid::new_v4(),
            district_code: "31.74.07".to_owned(),
            quality_score: quality,
            is_online: true,
            last_online_at: None,
            last_selfie_at: Some(Utc::now()),
            lat,
            lng: lat.map(|_| HOME.lng),
            work_days: (1..=7).collect(),
            work_start: 8,
            work_end: 20,
            off_from: None,
            off_until: None,
        }
    }

    fn need() -> PartnerNeed<'static> {
        PartnerNeed {
            category: "ac",
            service: "cuci",
            variant: "SPLIT_1",
            district_code: "31.74.07",
            location: Some(HOME),
            gender: None,
            customer_id: Uuid::nil(),
        }
    }

    fn job(mitra_id: Uuid, status: &str, date: NaiveDate, slot: &str) -> PartnerJobRow {
        PartnerJobRow {
            group_id: None,
            order_id: Uuid::new_v4(),
            mitra_id,
            status: status.to_owned(),
            visit_date: date,
            visit_slot: slot.to_owned(),
            work_done_at: None,
            is_stuck: false,
        }
    }

    #[test]
    fn nearest_wins_and_quality_decides_between_equals() {
        let near_ok = partner(Some(HOME.lat + 0.01), 80);
        let near_best = partner(Some(HOME.lat + 0.012), 95);
        let far = partner(Some(HOME.lat + 0.06), 100);
        let ranked = rank(vec![&far, &near_ok, &near_best], &need(), &HashMap::new());
        let order: Vec<Uuid> = ranked.iter().map(|c| c.mitra_id).collect();
        assert_eq!(order, vec![near_best.id, near_ok.id, far.id]);
    }

    #[test]
    fn a_booked_slot_blocks_only_that_slot() {
        let p = partner(None, 90);
        let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let pool = Pool {
            jobs: vec![job(p.id, "ASSIGNED", day, "PAGI")],
            partners: vec![p],
        };
        let free = |slot| pool.free_at(day, slot, Utc::now()).len();
        assert_eq!((free(VisitSlot::Pagi), free(VisitSlot::Siang)), (0, 1));
    }

    #[test]
    fn a_visit_starting_soon_blocks_an_immediate_job() {
        let now: DateTime<Utc> = "2026-12-14T02:30:00Z".parse().unwrap(); // 09.30 WIB
        let today = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let mut p = partner(None, 90);
        p.last_selfie_at = Some(now);
        let with_job = |status: &str, slot: &str| {
            let pool = Pool {
                jobs: vec![job(p.id, status, today, slot)],
                partners: vec![p.clone()],
            };
            pool.ready(&need(), now).unwrap().len()
        };
        assert_eq!(with_job("ASSIGNED", "SIANG"), 0);
        assert_eq!(with_job("ASSIGNED", "SORE"), 1);
        assert_eq!(with_job("IN_PROGRESS", "SORE"), 0);
    }
}
