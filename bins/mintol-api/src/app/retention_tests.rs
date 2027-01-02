use axum::http::{Method, StatusCode};
use serde_json::Value;
use uuid::Uuid;

use super::{
    mitra_account_tests::App,
    mitra_job_tests::sql,
    order_tests::{new_order, open_partner, place},
    tests::Phone,
};

async fn text(phone: &Phone, query: &str, id: Uuid) -> Option<String> {
    sqlx::query_scalar(query)
        .bind(id)
        .fetch_one(&phone.pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_account_is_deleted_only_when_nothing_is_left_and_takes_its_files_along() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let partner = App {
        session: open_partner(&other, "12.72.01").await,
        phone: &other,
    };
    let customer = phone.login("customer").await;
    let order = place(&phone, Some(&customer.access), new_order("12.72.01")).await;
    let order_id = order["id"].as_str().unwrap().to_owned();
    let offers = partner.get("/mitra/offers").await;
    let accept = format!(
        "/mitra/offers/{}/accept",
        offers[0]["offerId"].as_str().unwrap()
    );
    partner.ok(Method::POST, &accept, Value::Null).await;
    let file: Uuid = partner.upload("KTP").await.parse().unwrap();
    let mitra_id = partner.mitra_id().await;

    partner
        .refused(Method::DELETE, "/me", Value::Null, "pekerjaan aktif")
        .await;
    sql(
        &phone,
        "UPDATE orders_dispatch.orders SET status = 'COMPLETED', paid_at = NOW() WHERE id = $1::uuid",
        &order_id,
    )
    .await;
    sql(
        &phone,
        "INSERT INTO orders_dispatch.warranty_claims (order_id, mitra_id, description, status)
         SELECT id, mitra_id, 'Bocor lagi', 'OPEN' FROM orders_dispatch.orders WHERE id = $1::uuid",
        &order_id,
    )
    .await;
    partner
        .refused(Method::DELETE, "/me", Value::Null, "garansi")
        .await;
    sql(
        &phone,
        "UPDATE orders_dispatch.warranty_claims SET status = 'RESOLVED' WHERE order_id = $1::uuid",
        &order_id,
    )
    .await;

    let access = Some(partner.session.access.as_str());
    let (status, body) = other.call(Method::DELETE, "/me", access, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let name = "SELECT name FROM partner.mitras WHERE id = $1 AND closed_at IS NOT NULL
                AND account_id IS NULL AND phone_e164 LIKE 'deleted:%' AND status = 'SUSPENDED'";
    assert_eq!(
        text(&other, name, mitra_id).await.unwrap(),
        "Partner Mintol"
    );
    let media = "SELECT status FROM trust_ops.media_objects WHERE id = $1";
    assert_eq!(text(&other, media, file).await.unwrap(), "DELETING");
    // Pesanan pelanggannya tidak ikut kosong.
    let address = "SELECT address_line FROM orders_dispatch.orders WHERE id = $1";
    let order_id: Uuid = order_id.parse().unwrap();
    assert_eq!(
        text(&phone, address, order_id).await.unwrap(),
        "Jl. Melati No. 5"
    );

    let access = Some(customer.access.as_str());
    let (status, body) = phone.call(Method::DELETE, "/me", access, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(text(&phone, address, order_id).await.unwrap(), "[dihapus]");
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn only_orders_past_a_year_lose_their_address() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    open_partner(&other, "12.73.01").await;
    let customer = phone.login("customer").await;
    let order = place(&phone, Some(&customer.access), new_order("12.73.01")).await;
    let id = order["id"].as_str().unwrap();
    let order_id: Uuid = id.parse().unwrap();
    let address =
        "SELECT address_line || intake_json::text FROM orders_dispatch.orders WHERE id = $1";
    for (age, is_cleared) in [(364, false), (366, true)] {
        let finish = format!(
            "UPDATE orders_dispatch.orders SET status = 'COMPLETED',
                    paid_at = NOW() - INTERVAL '{age} days' WHERE id = $1::uuid"
        );
        sql(&phone, &finish, id).await;
        orders_dispatch::retention::clear_old_orders(&phone.pool)
            .await
            .unwrap();
        let left = text(&phone, address, order_id).await.unwrap();
        assert_eq!(left == "[dihapus][]", is_cleared, "{left}");
    }
    // Aplikasi tetap bisa membuka pesanan lamanya.
    let path = format!("/customer/orders/{id}");
    let (status, body) = phone
        .call(Method::GET, &path, Some(&customer.access), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["totalPrice"], order["totalPrice"]);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_files_expire_as_promised() {
    let phone = Phone::new().await;
    let partner = App {
        session: open_partner(&phone, "12.74.01").await,
        phone: &phone,
    };
    let mitra_id = partner.mitra_id().await;
    let skck = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO partner.mitra_kyc_checks
             (mitra_id, provider_name, nik_hash, nik_encrypted, ktp_r2_key, selfie_r2_key,
              skck_r2_key, skck_media_id, skck_verified_at, status)
         VALUES ($1, 'manual', $2, 'x', 'ktp', 'selfie', 'skck', $3, NOW() - INTERVAL '6 days', 'VERIFIED')",
    )
    .bind(mitra_id)
    .bind(Uuid::new_v4().to_string())
    .bind(skck)
    .execute(&phone.pool)
    .await
    .unwrap();
    let take = async || {
        partner::retention::take_expired_documents(&phone.pool)
            .await
            .unwrap()
    };
    assert!(!take().await.contains(&skck));
    let id = mitra_id.to_string();
    sql(
        &phone,
        "UPDATE partner.mitra_kyc_checks SET skck_verified_at = NOW() - INTERVAL '8 days'
         WHERE mitra_id = $1::uuid",
        &id,
    )
    .await;
    assert!(take().await.contains(&skck));
    assert!(!take().await.contains(&skck));
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn legal_pages_open_without_login() {
    let phone = Phone::new().await;
    for document in ["privasi", "ketentuan", "mitra", "hapus-akun"] {
        let path = format!("/legal/{document}");
        let (status, page) = phone.send(Method::GET, &path, None, Vec::new()).await;
        assert_eq!(status, StatusCode::OK);
        let page = String::from_utf8(page.to_vec()).unwrap();
        assert!(page.contains("2027</p>"), "{document}");
    }
    let (status, _) = phone
        .send(Method::GET, "/legal/lain", None, Vec::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
