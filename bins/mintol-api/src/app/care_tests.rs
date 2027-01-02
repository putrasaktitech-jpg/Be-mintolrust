use axum::http::{Method, StatusCode};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use orders_dispatch::{plans, reminders::sweep_reminders};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    mitra_account_tests::App,
    mitra_job_tests::sql,
    order_tests::{new_order, open_partner, place},
    tests::Phone,
};

async fn finish(phone: &Phone, order: &Value, days_ago: i64) {
    let statement = format!(
        "UPDATE orders_dispatch.orders SET status = 'COMPLETED',
                paid_at = NOW() - INTERVAL '{days_ago} days' WHERE id = $1::uuid"
    );
    sql(phone, &statement, order["id"].as_str().unwrap()).await;
}

async fn news_titles(phone: &Phone, account_id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload_json->>'title' FROM trust_ops.outbox_events
         WHERE payload_json->>'account_id' = $1 ORDER BY created_at",
    )
    .bind(account_id.to_string())
    .fetch_all(&phone.pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn a_finished_order_becomes_a_plan_that_orders_by_itself() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    open_partner(&other, "12.75.01").await;
    let customer = App {
        session: phone.login("customer").await,
        phone: &phone,
    };
    let stranger = App {
        session: other.login("customer").await,
        phone: &other,
    };
    let order = place(
        &phone,
        Some(&customer.session.access),
        new_order("12.75.01"),
    )
    .await;
    let path = format!("/customer/orders/{}/plan", order["id"].as_str().unwrap());
    customer
        .refused(Method::POST, &path, json!({}), "sudah selesai")
        .await;
    finish(&phone, &order, 1).await;
    stranger
        .refused(Method::POST, &path, json!({}), "tidak ditemukan")
        .await;
    customer
        .refused(
            Method::POST,
            &path,
            json!({ "intervalDays": 5 }),
            "interval",
        )
        .await;
    let (status, plan) = customer.send(Method::POST, &path, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{plan}");
    assert_eq!(
        (&plan["intervalDays"], &plan["visit"]["slot"]),
        (&json!(90), &json!("SIANG"))
    );
    customer
        .refused(Method::POST, &path, json!({}), "sudah punya jadwal")
        .await;

    let plan_path = format!("/customer/plans/{}", plan["id"].as_str().unwrap());
    for (method, suffix, body) in [
        (Method::POST, "/skip", json!({})),
        (Method::PATCH, "", json!({ "intervalDays": 30 })),
        (Method::DELETE, "", Value::Null),
    ] {
        stranger
            .refused(
                method,
                &format!("{plan_path}{suffix}"),
                body,
                "tidak ditemukan",
            )
            .await;
    }
    let date = |plan: &Value| -> NaiveDate { plan["nextDate"].as_str().unwrap().parse().unwrap() };
    let skipped = customer
        .ok(Method::POST, &format!("{plan_path}/skip"), json!({}))
        .await;
    assert_eq!(date(&skipped) - date(&plan), Duration::days(90));
    let monthly = customer
        .ok(Method::PATCH, &plan_path, json!({ "intervalDays": 30 }))
        .await;
    assert_eq!(date(&skipped) - date(&monthly), Duration::days(60));

    // Empat hari sebelumnya belum dipesan; tiga hari sebelumnya dipesan sekali saja.
    sql(
        &phone,
        "UPDATE orders_dispatch.service_plans SET next_date = CURRENT_DATE + 5 WHERE id = $1::uuid",
        plan["id"].as_str().unwrap(),
    )
    .await;
    let account_id = customer.session.account_id;
    let stored = plans::list_plans(&phone.pool, account_id).await.unwrap();
    let soon: DateTime<Utc> = stored[0].next_date.and_hms_opt(5, 0, 0).unwrap().and_utc();
    let pool = &phone.pool;
    let run = async |now| plans::run_plan(pool, &stored[0], now).await.unwrap();
    assert!(!run(soon - Duration::days(4)).await);
    assert!(run(soon - Duration::days(3)).await);
    assert!(!run(soon - Duration::days(3)).await);
    let orders = customer.get("/customer/orders?group=aktif").await;
    let made = orders.as_array().unwrap();
    assert_eq!(made.len(), 1, "{orders}");
    assert_eq!(made[0]["intake"][0]["value"], "Di atap atau dak");
    let titles = news_titles(&phone, account_id).await;
    assert!(
        titles.iter().any(|t| t.starts_with("Jadwal berkala")),
        "{titles:?}"
    );
    let list = customer.get("/customer/plans").await;
    assert_eq!(date(&list[0]), stored[0].next_date + Duration::days(30));

    customer.ok(Method::DELETE, &plan_path, Value::Null).await;
    assert_eq!(customer.get("/customer/plans").await, json!([]));
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn reminders_follow_the_home_notes_and_never_nag() {
    let phone = Phone::new().await;
    let customer = App {
        session: phone.login("customer").await,
        phone: &phone,
    };
    customer
        .refused(
            Method::PUT,
            "/customer/home-items/tidak_ada",
            json!({ "units": 1 }),
            "tidak punya pengingat",
        )
        .await;
    customer
        .refused(
            Method::PUT,
            "/customer/home-items/cuci",
            json!({ "units": 31 }),
            "0–30",
        )
        .await;
    let items = customer
        .ok(
            Method::PUT,
            "/customer/home-items/cuci",
            json!({ "units": 2, "monthsAgo": 2 }),
        )
        .await;
    assert_eq!(
        (&items[0]["service"], &items[0]["units"]),
        (&json!("cuci"), &json!(2))
    );
    assert!(items[0]["lastDoneAt"].is_string());

    let noon = |days: i64| {
        (Utc::now().date_naive() + Duration::days(days))
            .and_hms_opt(5, 0, 0)
            .unwrap()
            .and_utc()
    };
    let account_id = customer.session.account_id;
    let mut counts = Vec::new();
    // Belum waktunya, malam hari, waktunya, esoknya, lalu sebulan kemudian.
    for now in [
        noon(1),
        noon(40) + Duration::hours(12),
        noon(40),
        noon(41),
        noon(72),
    ] {
        // Kunci putaran bisa sedang dipegang tes lain.
        for _ in 0..3 {
            sweep_reminders(&phone.pool, now).await.unwrap();
        }
        counts.push(news_titles(&phone, account_id).await.len());
    }
    assert_eq!(counts, [0, 0, 1, 1, 2]);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn the_assistant_recommends_open_services_and_notes_missing_ones() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    open_partner(&other, "12.76.01").await;
    let customer = App {
        session: phone.login("customer").await,
        phone: &phone,
    };
    let stranger = App {
        session: other.login("customer").await,
        phone: &other,
    };
    let start = "/customer/diagnosis";
    let (status, chat) = customer.send(Method::POST, start, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{chat}");
    let options = chat["entries"][0]["turn"]["options"].as_array().unwrap();
    assert!(options.contains(&json!("AC bermasalah")) && options.contains(&json!("Lainnya")));
    assert_eq!(customer.get("/customer/diagnosis/history").await, json!([]));

    let path = format!("{start}/{}", chat["sessionId"].as_str().unwrap());
    let reply = format!("{path}/answer");
    stranger
        .refused(Method::GET, &path, Value::Null, "tidak ditemukan")
        .await;
    stranger
        .refused(
            Method::POST,
            &reply,
            json!({ "text": "Ya" }),
            "tidak ditemukan",
        )
        .await;
    let mut view = Value::Null;
    for text in ["AC bermasalah", "Netes air", "Lebih dari 6 bulan / lupa"] {
        view = customer
            .ok(Method::POST, &reply, json!({ "text": text }))
            .await;
    }
    assert_eq!(view["recommended"]["id"], "cuci", "{view}");
    assert_eq!(
        (&view["done"], &view["unserved"]),
        (&json!(true), &Value::Null)
    );
    customer
        .refused(
            Method::POST,
            &reply,
            json!({ "text": "Lagi" }),
            "sudah selesai",
        )
        .await;
    let last = customer.get("/customer/diagnosis/last").await;
    assert_eq!(last["session"]["sessionId"], chat["sessionId"]);
    let history = customer.get("/customer/diagnosis/history").await;
    assert_eq!(history[0]["title"], "AC bermasalah");

    // Kategori yang belum punya mitra di tes mana pun.
    let complaint = json!({ "complaint": "mau meal prep seminggu" });
    let (_, missing) = customer.send(Method::POST, start, complaint).await;
    assert_eq!(missing["unserved"]["category"], "masak", "{missing}");
    assert_eq!(missing["unserved"]["notify"], false);
    let missing_path = format!("{start}/{}", missing["sessionId"].as_str().unwrap());
    let notify = format!("{missing_path}/notify");
    stranger
        .refused(Method::POST, &notify, Value::Null, "tidak ditemukan")
        .await;
    customer.ok(Method::POST, &notify, Value::Null).await;
    assert_eq!(
        customer.get(&missing_path).await["unserved"]["notify"],
        true
    );

    for _ in 0..2 {
        let noted = customer
            .ok(
                Method::POST,
                "/customer/demands",
                json!({ "category": "masak" }),
            )
            .await;
        assert_eq!(noted, json!({ "category": "masak", "notify": true }));
    }
    customer
        .refused(
            Method::POST,
            "/customer/demands",
            json!({ "category": "ac" }),
            "sudah bisa dipesan",
        )
        .await;
}
