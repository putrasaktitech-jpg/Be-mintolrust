//! Siapa ditawari pesanan, dan apa yang terjadi bila tidak ada yang mau atau jadwalnya pindah.
//! Setiap tes memakai kode kota sendiri supaya mitranya tidak bercampur.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use catalog_pricing::CatalogService;
use chrono::{Duration, NaiveDate, Utc};
use orders_dispatch::{OrdersService, repo, service::CreateOrderInput, sweep_searching_orders};
use shared::{AppConfig, AppError};
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};
use uuid::Uuid;

static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

struct City {
    svc: OrdersService,
    pool: PgPool,
    district: String,
    /// Jauh dari titik tes lain: mitra dalam 10 km ikut ditawari walau beda kota.
    lat: f64,
}

struct Mitra {
    id: Uuid,
    account_id: Uuid,
}

fn tomorrow() -> NaiveDate {
    (Utc::now() + Duration::hours(7)).date_naive() + Duration::days(1)
}

impl City {
    async fn new(code: &str, lat: f64) -> Self {
        let url = AppConfig::from_env().unwrap().database_url.unwrap();
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect(&url)
            .await
            .unwrap();
        MIGRATOR.run(&pool).await.unwrap();
        sqlx::query(
            "UPDATE catalog_pricing.services SET is_active = TRUE WHERE code = 'cuci-ac-split'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let district = format!("31.{code}.01");
        // Sisa dari putaran tes sebelumnya.
        sqlx::query("UPDATE partner.mitras SET status = 'SUSPENDED' WHERE district_code = $1")
            .bind(&district)
            .execute(&pool)
            .await
            .unwrap();
        Self {
            svc: OrdersService {
                pool: pool.clone(),
                catalog: CatalogService { pool: pool.clone() },
            },
            pool,
            district,
            lat,
        }
    }

    async fn mitra(&self, quality: i32, work_end: i32) -> Mitra {
        let account_id = Uuid::new_v4();
        let suffix = Uuid::new_v4().as_u128() % 900_000_000 + 100_000_000;
        let id = sqlx::query_scalar(
            "INSERT INTO partner.mitras (
                 phone_e164, account_id, name, gender, status, quality_score, categories,
                 services, is_online, last_online_at, last_selfie_at, district_code,
                 work_days, work_start, work_end)
             VALUES ($1, $2, 'Teknisi Uji', 'L', 'ACTIVE', $3, ARRAY['servis-ac'],
                     '{}', TRUE, NOW(), NOW(), $4, '{1,2,3,4,5,6,7}', 8, $5)
             RETURNING id",
        )
        .bind(format!("+6285{suffix}"))
        .bind(account_id)
        .bind(quality)
        .bind(&self.district)
        .bind(work_end)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        Mitra { id, account_id }
    }

    async fn order(&self, slot: &str, preferred: Option<Uuid>) -> (Uuid, Uuid) {
        let customer = Uuid::new_v4();
        let date = if slot == "ASAP" {
            tomorrow() - Duration::days(1)
        } else {
            tomorrow()
        };
        let order = self
            .svc
            .create_order(
                customer,
                &CreateOrderInput {
                    service_code: "cuci-ac-split".to_owned(),
                    variant_code: Some("0.5-1pk".to_owned()),
                    units: Some(1),
                    items: None,
                    promo_code: None,
                    preferred_mitra_id: preferred,
                    district_code: self.district.clone(),
                    lat: self.lat,
                    lng: 120.0,
                    dest_address_line: None,
                    dest_district_code: None,
                    dest_lat: None,
                    dest_lng: None,
                    visit_date: date,
                    visit_slot: slot.to_owned(),
                    partner_gender: None,
                    recipient_relation: None,
                    intake_json: None,
                },
            )
            .await
            .unwrap();
        (customer, order.id)
    }

    async fn pending(&self, order_id: Uuid) -> Vec<Uuid> {
        repo::list_order_offers(&self.pool, order_id)
            .await
            .unwrap()
            .into_iter()
            .filter(|o| o.status == "PENDING")
            .map(|o| o.mitra_id)
            .collect()
    }

    async fn accept(&self, mitra: &Mitra, order_id: Uuid) {
        let offer = self.offer_of(mitra, order_id).await;
        self.svc
            .accept_mitra_offer(mitra.account_id, offer)
            .await
            .unwrap();
    }

    async fn decline(&self, mitra: &Mitra, order_id: Uuid) {
        let offer = self.offer_of(mitra, order_id).await;
        self.svc
            .decline_mitra_offer(mitra.account_id, offer, None)
            .await
            .unwrap();
    }

    async fn offer_of(&self, mitra: &Mitra, order_id: Uuid) -> Uuid {
        let offers = self.svc.list_mitra_offers(mitra.account_id).await.unwrap();
        offers.iter().find(|o| o.order_id == order_id).unwrap().id
    }

    async fn find(&self, order_id: Uuid) -> repo::OrderRow {
        repo::find_order_by_id(&self.pool, order_id)
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn preferred_partner_is_asked_alone_before_the_rest() {
    let city = City::new("Q1", -1.0).await;
    let favorite = city.mitra(70, 20).await;
    city.mitra(99, 20).await;
    city.mitra(98, 20).await;

    let (_, order) = city.order("ASAP", Some(favorite.id)).await;
    assert_eq!(city.pending(order).await, vec![favorite.id]);

    // Pilihan pelanggan menolak: yang lain ditawari bersamaan, ia tidak ditawari lagi.
    city.decline(&favorite, order).await;
    sweep_searching_orders(&city.pool).await.unwrap();
    let asked = city.pending(order).await;
    assert_eq!(asked.len(), 2);
    assert!(!asked.contains(&favorite.id));
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn a_visit_tomorrow_goes_to_one_partner_at_a_time_then_asks_for_another_slot() {
    let city = City::new("Q2", -2.0).await;
    let best = city.mitra(99, 20).await;
    let second = city.mitra(80, 20).await;

    let (customer, order) = city.order("PAGI", None).await;
    assert_eq!(city.pending(order).await, vec![best.id]);
    city.decline(&best, order).await;
    sweep_searching_orders(&city.pool).await.unwrap();
    assert_eq!(city.pending(order).await, vec![second.id]);
    city.decline(&second, order).await;

    // Semua sudah menolak dan jeda menunggu mitra baru sudah lewat.
    sqlx::query(
        "UPDATE orders_dispatch.order_offers SET created_at = NOW() - INTERVAL '2 hours'
         WHERE order_id = $1",
    )
    .bind(order)
    .execute(&city.pool)
    .await
    .unwrap();
    sweep_searching_orders(&city.pool).await.unwrap();
    let waiting = city.find(order).await;
    assert_eq!(waiting.status, "SEARCHING");
    assert!(waiting.needs_slot_at.is_some());

    // Jam baru membuka pencarian lagi, termasuk ke mitra yang tidak bisa di jam lama.
    city.svc
        .reschedule_customer_order(customer, order, tomorrow(), "SORE")
        .await
        .unwrap();
    assert!(city.find(order).await.needs_slot_at.is_none());
    assert_eq!(city.pending(order).await, vec![best.id]);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn moving_the_visit_keeps_the_partner_only_if_they_can_come() {
    let city = City::new("Q3", -3.0).await;
    let day_worker = city.mitra(99, 17).await;

    let (customer, order) = city.order("PAGI", None).await;
    city.accept(&day_worker, order).await;
    let stranger = city
        .svc
        .reschedule_customer_order(Uuid::new_v4(), order, tomorrow(), "SIANG")
        .await;
    assert!(matches!(stranger, Err(AppError::Forbidden)));
    city.svc
        .reschedule_customer_order(customer, order, tomorrow(), "SIANG")
        .await
        .unwrap();
    assert_eq!(city.find(order).await.mitra_id, Some(day_worker.id));
    let again = city
        .svc
        .reschedule_customer_order(customer, order, tomorrow(), "SORE")
        .await;
    assert!(matches!(again, Err(AppError::Conflict(_))));

    let other = City::new("Q4", -4.0).await;
    let day_worker = other.mitra(99, 17).await;
    let (customer, order) = other.order("PAGI", None).await;
    other.accept(&day_worker, order).await;
    let evening = other.mitra(80, 20).await;
    let quality_before: i32 = quality(&other.pool, day_worker.id).await;
    other
        .svc
        .reschedule_customer_order(customer, order, tomorrow(), "MALAM")
        .await
        .unwrap();
    let moved = other.find(order).await;
    assert_eq!((moved.status.as_str(), moved.mitra_id), ("SEARCHING", None));
    assert_eq!(other.pending(order).await, vec![evening.id]);
    assert_eq!(quality(&other.pool, day_worker.id).await, quality_before);
}

async fn quality(pool: &PgPool, mitra_id: Uuid) -> i32 {
    sqlx::query_scalar("SELECT quality_score FROM partner.mitras WHERE id = $1")
        .bind(mitra_id)
        .fetch_one(pool)
        .await
        .unwrap()
}
