use axum::http::Method;
use orders_dispatch::repo::{lock_order_tx, mark_order_completed_tx};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    mitra_account_tests::App,
    mitra_job_tests::sql,
    order_tests::{new_order, open_partner, place},
    tests::Phone,
};

fn order_id(order: &Value) -> Uuid {
    order["id"].as_str().unwrap().parse().unwrap()
}

async fn pay(phone: &Phone, order: &Value) {
    let id = order_id(order);
    sql(
        phone,
        "UPDATE orders_dispatch.orders SET status = 'AWAITING_PAYMENT' WHERE id = $1::uuid",
        &id.to_string(),
    )
    .await;
    let mut tx = phone.pool.begin().await.unwrap();
    let row = lock_order_tx(&mut tx, id).await.unwrap();
    mark_order_completed_tx(&mut tx, &row, 30).await.unwrap();
    tx.commit().await.unwrap();
}

fn promo<'a>(list: &'a Value, title: &str) -> &'a Value {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["title"] == title)
        .unwrap_or_else(|| panic!("{title} tidak ada di {list}"))
}

async fn give_points(phone: &Phone, account_id: Uuid, points: i64) {
    let statement = format!(
        "INSERT INTO catalog_pricing.reward_events (account_id, kind, ref_id, points, day)
         VALUES ($1::uuid, 'ORDER_COMPLETED', '{}', {points}, CURRENT_DATE)",
        Uuid::new_v4()
    );
    sql(phone, &statement, &account_id.to_string()).await;
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn the_first_order_is_discounted_once_and_earns_vouchers() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    open_partner(&phone.other(), "12.77.01").await;
    // Sisa tes sebelumnya tidak boleh menghabiskan anggaran bulan ini.
    sql(
        &phone,
        "UPDATE catalog_pricing.promo_redemptions SET status = 'RELEASED'
         WHERE created_at < NOW() - INTERVAL '5 minutes' AND $1 <> ''",
        "-",
    )
    .await;
    let customer = App {
        session: phone.login("customer").await,
        phone: &phone,
    };
    let friend = App {
        session: other.login("customer").await,
        phone: &other,
    };
    let code = friend.get("/customer/rewards/referral").await["code"].clone();
    let referral = "/customer/rewards/referral";
    friend
        .refused(
            Method::POST,
            referral,
            json!({ "code": code }),
            "kode sendiri",
        )
        .await;
    let claimed = customer
        .ok(Method::POST, referral, json!({ "code": code }))
        .await;
    assert_eq!(
        (&claimed["claimed"], &claimed["canClaim"]),
        (&json!(true), &json!(false))
    );

    let draft = "/customer/promos?service=cuci&acType=SPLIT_WALL_0_5PK&units=2&slot=SIANG&districtCode=12.77.01";
    let list = customer.get(draft).await;
    let first = promo(&list, "Pesanan pertama");
    assert_eq!(first["eligible"], true, "{first}");
    assert_eq!(
        (&first["id"], &first["value"]),
        (&list["bestId"], &json!(40))
    );

    let mut body = new_order("12.77.01");
    body["promoId"] = first["id"].clone();
    let order = place(&phone, Some(&customer.session.access), body.clone()).await;
    let saved = first["discount"].as_i64().unwrap();
    assert_eq!(
        order["promo"],
        json!({ "label": "Pesanan pertama", "amount": saved })
    );
    let sum = order["subtotal"].as_i64().unwrap() + order["appFee"].as_i64().unwrap();
    assert_eq!(order["total"].as_i64().unwrap(), sum);

    // Jatahnya sedang dipakai pesanan ini, dan kembali setelah dibatalkan.
    let again = customer.get(draft).await;
    assert_eq!(promo(&again, "Pesanan pertama")["eligible"], false);
    body["visit"]["slot"] = json!("SORE");
    customer
        .refused(
            Method::POST,
            "/customer/orders",
            body.clone(),
            "pesanan pertama",
        )
        .await;
    let cancel = format!("/customer/orders/{}/cancel", order_id(&order));
    customer
        .ok(Method::POST, &cancel, json!({ "reason": "Salah alamat" }))
        .await;
    let order = place(&phone, Some(&customer.session.access), body).await;
    assert_eq!(order["promo"]["amount"], saved);
    pay(&phone, &order).await;

    let mine = customer.get("/customer/promos").await;
    assert_eq!(promo(&mine, "Pesanan pertama")["eligible"], false);
    assert_eq!(promo(&mine, "Voucher pesanan berikutnya")["personal"], true);
    let theirs = friend.get("/customer/promos").await;
    assert_eq!(promo(&theirs, "Voucher ajak teman")["maxDiscount"], 15_000);
    assert_eq!(friend.get(referral).await["rewarded"], 1);
    // Voucher orang lain tidak terlihat dan tidak bisa dipakai.
    let mut stolen = new_order("12.77.01");
    stolen["promoId"] = promo(&theirs, "Voucher ajak teman")["id"].clone();
    customer
        .refused(Method::POST, "/customer/orders", stolen, "tidak tersedia")
        .await;
    let earned = customer.get("/customer/rewards").await;
    assert_eq!(
        earned["points"].as_i64().unwrap(),
        100 + order["total"].as_i64().unwrap() / 1_000
    );
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn points_are_earned_spent_and_returned() {
    let phone = Phone::new().await;
    open_partner(&phone.other(), "12.78.01").await;
    let customer = App {
        session: phone.login("customer").await,
        phone: &phone,
    };
    for _ in 0..2 {
        let rewards = customer
            .ok(Method::POST, "/customer/rewards/checkin", Value::Null)
            .await;
        assert_eq!(
            (&rewards["points"], &rewards["streak"]),
            (&json!(110), &json!(1))
        );
    }
    let history = customer.get("/customer/rewards/history").await;
    assert_eq!(history["items"].as_array().unwrap().len(), 2);
    customer
        .refused(
            Method::POST,
            "/customer/rewards/exchange",
            json!({}),
            "Poin belum cukup",
        )
        .await;

    give_points(&phone, customer.session.account_id, 25_000).await;
    let exchanged = customer
        .ok(Method::POST, "/customer/rewards/exchange", json!({}))
        .await;
    assert_eq!(
        (&exchanged["points"], &exchanged["promo"]["value"]),
        (&json!(15_110), &json!(10_000))
    );
    customer
        .refused(
            Method::POST,
            "/customer/rewards/exchange",
            json!({}),
            "sekali sebulan",
        )
        .await;
    let rewards = customer.get("/customer/rewards").await;
    assert_eq!(rewards["level"]["name"], "Gold");

    let mut body = new_order("12.78.01");
    body["usePoints"] = json!(true);
    let order = place(&phone, Some(&customer.session.access), body).await;
    let used = order["pointsUsed"].as_i64().unwrap();
    assert!((1..=15_000).contains(&used), "{order}");
    assert_eq!(order["promo"], Value::Null);
    let sum = order["subtotal"].as_i64().unwrap() + order["appFee"].as_i64().unwrap();
    assert_eq!(order["total"].as_i64().unwrap(), sum - used);
    let points = async || {
        customer.get("/customer/rewards").await["points"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(points().await, 15_110 - used);
    let cancel = format!("/customer/orders/{}/cancel", order_id(&order));
    customer
        .ok(Method::POST, &cancel, json!({ "reason": "Salah alamat" }))
        .await;
    assert_eq!(points().await, 15_110);

    let plus = customer.get("/customer/plus").await;
    assert_eq!(plus["enabled"], false);
    customer
        .refused(
            Method::POST,
            "/customer/plus/subscribe",
            json!({}),
            "belum bisa dibayar",
        )
        .await;
}
