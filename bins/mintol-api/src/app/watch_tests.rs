use axum::http::Method;
use chrono::{DateTime, Duration, Utc};
use orders_dispatch::{
    visit_window_start,
    watch::{list_stuck_orders, watch_order},
};
use serde_json::Value;
use uuid::Uuid;

use super::{
    mitra_account_tests::App,
    mitra_job_tests::sql,
    order_tests::{new_order, open_partner, place},
    tests::Phone,
};

struct Job<'a> {
    customer: App<'a>,
    partner: App<'a>,
    id: String,
}

/// Pesanan hari ini yang sudah diterima satu-satunya mitra di kota itu.
async fn accepted_job<'a>(phone: &'a Phone, other: &'a Phone, district: &str) -> Job<'a> {
    let partner = App {
        session: open_partner(other, district).await,
        phone: other,
    };
    let customer = App {
        session: phone.login("customer").await,
        phone,
    };
    let order = place(phone, Some(&customer.session.access), new_order(district)).await;
    let offers = partner.get("/mitra/offers").await;
    let accept = format!(
        "/mitra/offers/{}/accept",
        offers[0]["offerId"].as_str().unwrap()
    );
    partner.ok(Method::POST, &accept, Value::Null).await;
    Job {
        customer,
        partner,
        id: order["id"].as_str().unwrap().to_owned(),
    }
}

impl Job<'_> {
    fn order_id(&self) -> Uuid {
        self.id.parse().unwrap()
    }

    async fn set(&self, change: &str) {
        let statement = format!("UPDATE orders_dispatch.orders SET {change} WHERE id = $1::uuid");
        sql(self.customer.phone, &statement, &self.id).await;
    }

    async fn watch(&self, now: DateTime<Utc>) {
        watch_order(&self.customer.phone.pool, self.order_id(), now)
            .await
            .unwrap();
    }

    async fn field<T>(&self, column: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(&format!(
            "SELECT {column} FROM orders_dispatch.orders WHERE id = $1"
        ))
        .bind(self.order_id())
        .fetch_one(&self.customer.phone.pool)
        .await
        .unwrap()
    }

    /// Judul kabar yang menunggu dikirim untuk satu akun.
    async fn news(&self, app: &App<'_>) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT payload_json->>'title' FROM trust_ops.outbox_events
             WHERE payload_json->>'account_id' = $1 ORDER BY created_at",
        )
        .bind(app.session.account_id.to_string())
        .fetch_all(&app.phone.pool)
        .await
        .unwrap()
    }
}

/// 10.00 WIB besok lusa, di luar jam tenang.
fn morning() -> DateTime<Utc> {
    let today = (Utc::now() + Duration::hours(7)).date_naive();
    (today + Duration::days(2))
        .and_hms_opt(3, 0, 0)
        .unwrap()
        .and_utc()
}

fn count(news: &[String], title: &str) -> usize {
    news.iter().filter(|n| n.contains(title)).count()
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_is_reminded_then_replaced_when_not_departing() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let job = accepted_job(&phone, &other, "21.71.01").await;
    job.set("visit_date = CURRENT_DATE + 3, visit_slot = 'PAGI'")
        .await;
    let date = job.field("visit_date").await;
    let slot = orders_dispatch::VisitSlot::Pagi;
    let start = visit_window_start(date, slot, "21.71.01").unwrap().unwrap();

    // Malam sebelumnya, lalu saat sudah boleh berangkat; masing-masing sekali.
    for _ in 0..2 {
        job.watch(start - Duration::hours(12)).await;
        job.watch(start - Duration::hours(1)).await;
    }
    let news = job.news(&job.partner).await;
    assert_eq!(count(&news, "Besok"), 1, "{news:?}");
    assert_eq!(count(&news, "Sudah bisa berangkat"), 1);

    job.watch(start + Duration::minutes(29)).await;
    assert_eq!(job.field::<String>("status").await, "ASSIGNED");
    // Uang pelanggan belum tertahan: bukan mitra yang terlambat.
    job.set("wallet_status = 'WAITING'").await;
    job.watch(start + Duration::minutes(31)).await;
    assert_eq!(job.field::<String>("status").await, "ASSIGNED");
    job.set("wallet_status = 'NONE'").await;
    job.watch(start + Duration::minutes(31)).await;
    assert_eq!(job.field::<String>("status").await, "SEARCHING");
    assert_eq!(job.field::<i32>("auto_reassign_count").await, 1);
    assert_eq!(
        job.field::<Option<DateTime<Utc>>>("depart_reminded_at")
            .await,
        None
    );
    let news = job.news(&job.partner).await;
    assert_eq!(count(&news, "dialihkan"), 1);
    let is_online: bool =
        sqlx::query_scalar("SELECT is_online FROM partner.mitras WHERE account_id = $1")
            .bind(job.partner.session.account_id)
            .fetch_one(&other.pool)
            .await
            .unwrap();
    assert!(!is_online);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn stuck_work_is_escalated_and_holds_payouts() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let job = accepted_job(&phone, &other, "21.72.01").await;
    job.set("status = 'IN_PROGRESS', started_at = NOW()").await;
    job.watch(Utc::now() + Duration::hours(5)).await;
    assert!(job.news(&job.customer).await.is_empty());
    for _ in 0..2 {
        job.watch(Utc::now() + Duration::hours(7)).await;
    }
    assert_eq!(
        count(&job.news(&job.customer).await, "Pekerjaan masih berjalan"),
        1
    );
    job.watch(Utc::now() + Duration::hours(25)).await;
    let news = job.news(&job.partner).await;
    assert_eq!(count(&news, "masuk pemeriksaan tim"), 1, "{news:?}");
    let stuck = list_stuck_orders(&phone.pool).await.unwrap();
    assert!(stuck.iter().any(|o| o.id == job.order_id()));

    let mitra_id: Uuid = job.field("mitra_id").await;
    let held = orders_dispatch::watch::ensure_no_escalated_job(&phone.pool, mitra_id).await;
    assert!(held.is_err());
    job.set("status = 'COMPLETED'").await;
    orders_dispatch::watch::ensure_no_escalated_job(&phone.pool, mitra_id)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn arrived_without_starting_is_cancelled_for_free() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let job = accepted_job(&phone, &other, "21.02.01").await;
    job.set("status = 'ARRIVED', arrived_at = NOW()").await;
    job.watch(Utc::now() + Duration::hours(5)).await;
    assert_eq!(job.field::<String>("status").await, "ARRIVED");
    job.watch(Utc::now() + Duration::hours(7)).await;
    assert_eq!(job.field::<String>("status").await, "CANCELLED");
    assert_eq!(job.field::<i64>("cancellation_fee_rp").await, 0);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn unpaid_bill_is_reminded_by_day_and_marked_overdue() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let job = accepted_job(&phone, &other, "12.71.01").await;
    let now = morning();
    let done = |hours: i64| (now - Duration::hours(hours)).to_rfc3339();
    job.set(&format!(
        "status = 'AWAITING_PAYMENT', work_done_at = '{}'",
        done(2)
    ))
    .await;
    job.watch(now + Duration::hours(13)).await;
    assert_eq!(job.field::<i32>("payment_reminders").await, 0);
    for _ in 0..2 {
        job.watch(now).await;
    }
    assert_eq!(job.field::<i32>("payment_reminders").await, 1);
    job.set(&format!("work_done_at = '{}'", done(73))).await;
    for _ in 0..2 {
        job.watch(now).await;
    }
    let news = job.news(&job.customer).await;
    assert_eq!(count(&news, "belum dibayar"), 3, "{news:?}");
    assert_eq!(count(&news, "jatuh tempo"), 1);
}
