use axum::http::{Method, StatusCode};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use trust_ops::EventNotifier;
use uuid::Uuid;

use super::tests::{Phone, Session};

const ORDERS: &str = "/customer/orders";
/// 1x1 piksel cukup: server mengenali gambar dari awal berkasnya.
pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\nuji";

/// Satu-satunya mitra yang bisa dipesan di kota ini.
pub async fn open_partner(phone: &Phone, district: &str) -> Session {
    sqlx::query("UPDATE partner.mitras SET status = 'SUSPENDED' WHERE left(district_code, 5) = $1")
        .bind(&district[..5])
        .execute(&phone.pool)
        .await
        .unwrap();
    // Pesanan sisa tes lain yang gagal ikut memperebutkan mitra di kota ini.
    sqlx::query(
        "UPDATE orders_dispatch.orders SET status = 'EXPIRED'
         WHERE status = 'SEARCHING' AND left(district_code, 5) = $1",
    )
    .bind(&district[..5])
    .execute(&phone.pool)
    .await
    .unwrap();
    let session = phone.login("mitra").await;
    sqlx::query(
        "INSERT INTO partner.mitras (
             phone_e164, account_id, name, gender, status, quality_score, categories, services,
             is_online, last_online_at, last_selfie_at, district_code, work_days, work_start,
             work_end, ac_types)
         VALUES ($1, $2, 'Budi Santoso', 'L', 'ACTIVE', 95, ARRAY['ac'], '{}', TRUE, NOW(), NOW(),
                 $3, '{1,2,3,4,5,6,7}', 8, 20, ARRAY['SPLIT_WALL_0_5PK'])",
    )
    .bind(format!(
        "+62{}",
        Uuid::new_v4().as_u128() % 1_000_000_000_000
    ))
    .bind(session.account_id)
    .bind(district)
    .execute(&phone.pool)
    .await
    .unwrap();
    session
}

pub fn new_order(district: &str) -> Value {
    json!({
        "service": "cuci", "acType": "SPLIT_WALL_0_5PK", "units": 2,
        "intake": [{ "id": "outdoor", "value": "Di atap atau dak" }],
        "contactName": "Bu Wati Sari", "addressLine": "Jl. Melati No. 5",
        "addressNote": "Pagar hijau", "districtCode": district,
        "visit": { "date": (Utc::now() + Duration::days(2)).date_naive(), "slot": "SIANG" }
    })
}

pub async fn place(phone: &Phone, access: Option<&str>, body: Value) -> Value {
    let (status, order) = phone.call(Method::POST, ORDERS, access, body).await;
    assert_eq!(status, StatusCode::CREATED, "{order}");
    order
}

async fn accept_only_offer(phone: &Phone, partner: &Session) {
    let offers = phone
        .api
        .orders
        .list_mitra_offers(partner.account_id)
        .await
        .unwrap();
    assert_eq!(offers.len(), 1);
    phone
        .api
        .orders
        .accept_mitra_offer(partner.account_id, offers[0].id)
        .await
        .unwrap();
}

async fn set_status(pool: &PgPool, order_id: &str, status: &str) {
    sqlx::query("UPDATE orders_dispatch.orders SET status = $2 WHERE id = $1::uuid")
        .bind(order_id)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

/// Menyampaikan kabar yang sudah masuk antrean untuk satu pesanan, seperti `mintol-worker`.
pub async fn deliver_news(phone: &Phone, order_id: &str) {
    let events: Vec<(String, Value)> = sqlx::query_as(
        "UPDATE trust_ops.outbox_events SET status = 'DONE'
         WHERE payload_json->>'order_id' = $1 AND status <> 'DONE'
         RETURNING topic, payload_json",
    )
    .bind(order_id)
    .fetch_all(&phone.pool)
    .await
    .unwrap();
    for (topic, payload) in events {
        phone.api.realtime.notify(&topic, &payload).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn customer_orders_follows_and_cancels() {
    let district = "73.71.09";
    let phone = Phone::new().await;
    let partner_phone = phone.other();
    let partner = open_partner(&partner_phone, district).await;
    let customer = phone.login("customer").await;
    let access = Some(customer.access.as_str());

    let quote = "/customer/quote?service=cuci&acType=SPLIT_WALL_0_5PK&units=2&extra=bongkar:SPLIT_WALL_0_5PK:1";
    let (status, quoted) = phone.call(Method::GET, quote, access, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{quoted}");
    assert_eq!(quoted["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        quoted["total"].as_i64().unwrap(),
        quoted["subtotal"].as_i64().unwrap() + quoted["appFee"].as_i64().unwrap()
    );
    let options = format!(
        "/customer/visit-options?service=cuci&acType=SPLIT_WALL_0_5PK&districtCode={district}"
    );
    let (status, options) = phone.call(Method::GET, &options, access, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{options}");
    assert_eq!(options["days"][1]["slots"][0]["window"], "08.00–11.00");
    assert_eq!(options["days"][1]["slots"][0]["available"], true);

    // Yang belum ada di server ini ditolak terang-terangan, bukan diabaikan.
    for (field, value) in [("usePoints", json!(true)), ("groupCode", json!("ABC123"))] {
        let mut body = new_order(district);
        body[field] = value;
        let (status, _) = phone.call(Method::POST, ORDERS, access, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{field}");
    }

    let mut body = new_order(district);
    body["items"] = json!([{ "service": "bongkar", "acType": "SPLIT_WALL_0_5PK", "units": 1,
        "intake": [{ "id": "outdoor", "value": "Tidak tahu" }, { "id": "menyala", "value": "Masih menyala" }] }]);
    let order = place(&phone, access, body).await;
    let id = order["id"].as_str().unwrap();
    assert_eq!(order["status"], "SEARCHING");
    assert_eq!(order["total"], quoted["total"]);
    assert_eq!(order["items"][0]["service"], "bongkar");
    assert_eq!(order["startCode"], Value::Null);
    assert_eq!(order["visit"]["zone"], "WITA");
    assert_eq!(order["partnersContacted"], 1);

    // Alamat dan nama dari pesanan pertama diingat.
    let (_, addresses) = phone
        .call(Method::GET, "/customer/addresses", access, Value::Null)
        .await;
    assert_eq!(addresses[0]["addressLine"], "Jl. Melati No. 5");
    assert_eq!(addresses[0]["isDefault"], true);
    let (_, me) = phone.call(Method::GET, "/me", access, Value::Null).await;
    assert_eq!(me["name"], "Bu Wati Sari");

    accept_only_offer(&phone, &partner).await;
    deliver_news(&phone, id).await;
    let path = format!("{ORDERS}/{id}");
    let (_, order) = phone.call(Method::GET, &path, access, Value::Null).await;
    assert_eq!(order["status"], "ASSIGNED");
    assert_eq!(order["mitra"]["firstName"], "Budi");
    assert!(
        order["mitra"]["phoneNumber"]
            .as_str()
            .unwrap()
            .starts_with("62")
    );
    assert_eq!(order["startCode"].as_str().unwrap().len(), 4);
    assert_eq!(order["cancellation"]["amount"], 0);

    let (_, inbox) = phone
        .call(Method::GET, "/notifications", access, Value::Null)
        .await;
    assert_eq!(inbox["unread"], 1);
    assert_eq!(inbox["items"][0]["data"]["orderId"], id);
    assert_eq!(inbox["items"][0]["orderStatus"], "ASSIGNED");
    let (status, _) = phone
        .call(Method::POST, "/notifications/read", access, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, shared) = phone
        .call(Method::GET, &format!("{path}/share"), access, Value::Null)
        .await;
    let link = shared["url"].as_str().unwrap();
    let (status, page) = phone.send(Method::GET, link, None, Vec::new()).await;
    let page = String::from_utf8(page).unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Budi Santoso") && !page.contains("Melati") && !page.contains("Rp"));
    let forged = link.replace("sig=", "sig=x");
    let (status, _) = phone.send(Method::GET, &forged, None, Vec::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Pesanan orang lain tidak bisa dibaca maupun diubah, dan tidak dibedakan dari yang tidak ada.
    let stranger = partner_phone.login("customer").await;
    let theirs = Some(stranger.access.as_str());
    for (method, suffix, body) in [
        (Method::GET, "", Value::Null),
        (Method::GET, "/share", Value::Null),
        (Method::GET, "/payment", Value::Null),
        (Method::GET, "/messages", Value::Null),
        (Method::POST, "/cancel", json!({ "reason": "iseng saja" })),
        (Method::POST, "/confirm-done", Value::Null),
        (Method::POST, "/messages", json!({ "body": "halo" })),
    ] {
        let target = format!("{path}{suffix}");
        let (status, _) = phone.call(method, &target, theirs, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{suffix}");
    }

    let reason = json!({ "reason": "Ganti rencana" });
    let (status, cancelled) = phone
        .call(Method::POST, &format!("{path}/cancel"), access, reason)
        .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "CANCELLED");
    assert_eq!(cancelled["cancelReason"], "Ganti rencana");
    assert_eq!(cancelled["cancellation"], Value::Null);
    for (group, count) in [("aktif", 0), ("batal", 1)] {
        let list = format!("{ORDERS}?group={group}");
        let (_, rows) = phone.call(Method::GET, &list, access, Value::Null).await;
        assert_eq!(rows.as_array().unwrap().len(), count, "{group}");
    }
    deliver_news(&phone, id).await;
    let (_, inbox) = phone
        .call(
            Method::GET,
            "/notifications",
            Some(&partner.access),
            Value::Null,
        )
        .await;
    assert_eq!(inbox["items"][0]["title"], "Pesanan dibatalkan");
    assert_eq!(inbox["items"][0]["done"], true);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn customer_chats_pays_rates_and_gets_a_receipt() {
    let district = "53.71.01";
    let phone = Phone::new().await;
    let partner_phone = phone.other();
    let partner = open_partner(&partner_phone, district).await;
    let customer = phone.login("customer").await;
    let access = Some(customer.access.as_str());
    let order = place(&phone, access, new_order(district)).await;
    let id = order["id"].as_str().unwrap();
    let path = format!("{ORDERS}/{id}");
    let messages = format!("{path}/messages");
    let hello = json!({ "body": "Halo, telepon saya 081234567890" });

    // Belum ada partner, belum ada lawan bicara.
    let (status, _) = phone
        .call(Method::POST, &messages, access, hello.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    accept_only_offer(&phone, &partner).await;
    let (status, sent) = phone.call(Method::POST, &messages, access, hello).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    assert_eq!(
        (&sent["mine"], &sent["flagged"]),
        (&json!(true), &json!(true))
    );
    assert!(!sent["body"].as_str().unwrap().contains("081234567890"));

    let theirs = Some(partner.access.as_str());
    let (_, chats) = phone
        .call(Method::GET, "/mitra/chats", theirs, Value::Null)
        .await;
    assert_eq!(chats[0]["title"], "Bu Wati Sari");
    assert_eq!(chats[0]["unread"], 1);
    let job = format!("/mitra/jobs/{id}/messages");
    let (_, thread) = phone.call(Method::GET, &job, theirs, Value::Null).await;
    assert_eq!(thread["open"], true);
    assert_eq!(thread["messages"][0]["mine"], false);
    let (_, chats) = phone
        .call(Method::GET, "/customer/chats", access, Value::Null)
        .await;
    assert_eq!(chats[0]["title"], "Budi Santoso");
    let (_, thread) = phone
        .call(Method::GET, &messages, access, Value::Null)
        .await;
    assert_eq!(thread["messages"][0]["read"], true);

    set_status(&phone.pool, id, "AWAITING_PAYMENT").await;
    let payment = format!("{path}/payment");
    let (_, view) = phone.call(Method::GET, &payment, access, Value::Null).await;
    assert_eq!(
        (&view["amount"], &view["bill"]),
        (&order["total"], &Value::Null)
    );
    let gopay = json!({ "method": "GOPAY" });
    let (status, _) = phone.call(Method::POST, &payment, access, gopay).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let qris = json!({ "method": "QRIS" });
    let (status, view) = phone.call(Method::POST, &payment, access, qris).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["bill"]["status"], "PENDING");
    assert_eq!(view["bill"]["amount"], order["total"]);
    assert!(view["bill"]["actionUrl"].is_string());
    let (status, _) = phone
        .call(Method::POST, &format!("{path}/pay"), access, Value::Null)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let receipt = format!("{path}/receipt");
    let (status, _) = phone.call(Method::GET, &receipt, access, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    sqlx::query(
        "UPDATE orders_dispatch.orders SET status = 'COMPLETED', paid_at = NOW(),
             warranty_until = NOW() + INTERVAL '30 days' WHERE id = $1::uuid",
    )
    .bind(id)
    .execute(&phone.pool)
    .await
    .unwrap();

    let check = json!({ "answers": [
        { "id": "hasil", "yes": true }, { "id": "rapi", "yes": true }, { "id": "tunai", "yes": false }
    ] });
    let (status, checked) = phone
        .call(Method::POST, &format!("{path}/result-check"), access, check)
        .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["resultCheck"]["answered"], true);
    let rating = format!("{path}/rating");
    for (bad, expected) in [
        (
            json!({ "stars": 5, "tip": 5000 }),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            json!({ "stars": 5, "tags": ["Ganteng"] }),
            StatusCode::BAD_REQUEST,
        ),
        (json!({ "stars": 6 }), StatusCode::BAD_REQUEST),
    ] {
        let (status, _) = phone.call(Method::POST, &rating, access, bad).await;
        assert_eq!(status, expected);
    }
    let good = json!({ "stars": 5, "categories": { "harga": 4 }, "tags": ["Ramah"], "tip": 0 });
    let (status, rated) = phone.call(Method::POST, &rating, access, good).await;
    assert_eq!(status, StatusCode::OK, "{rated}");
    assert_eq!(rated["rating"]["harga"], 4);
    assert_eq!(rated["rating"]["komunikasi"], 5);

    let (_, link) = phone.call(Method::GET, &receipt, access, Value::Null).await;
    let link = link["url"].as_str().unwrap();
    let (status, page) = phone.send(Method::GET, link, None, Vec::new()).await;
    let page = String::from_utf8(page).unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Bu Wati Sari") && page.contains("Garansi pekerjaan sampai"));
    assert!(!page.contains("{{"));
    // Tanda tangan kwitansi tidak membuka halaman lain.
    let other_page = link.replace("/receipts/", "/kunjungan/");
    let (status, _) = phone.send(Method::GET, &other_page, None, Vec::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn files_open_only_with_a_signed_link_and_live_proof_needs_the_camera() {
    let phone = Phone::new().await;
    let customer = phone.login("customer").await;
    let access = Some(customer.access.as_str());
    let upload = "/uploads?purpose=ORDER_INTAKE";
    let (status, saved) = phone.send(Method::POST, upload, access, PNG.to_vec()).await;
    assert_eq!(status, StatusCode::CREATED);
    let saved: Value = serde_json::from_slice(&saved).unwrap();
    let url = saved["url"].as_str().unwrap();
    let (status, data) = phone.send(Method::GET, url, None, Vec::new()).await;
    assert_eq!((status, data.as_slice()), (StatusCode::OK, PNG));
    let bare = url.split('?').next().unwrap();
    let (status, _) = phone.send(Method::GET, bare, None, Vec::new()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = phone
        .send(Method::POST, upload, access, b"bukan gambar".to_vec())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = phone
        .send(
            Method::POST,
            "/uploads?purpose=JOB_BEFORE",
            access,
            PNG.to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let partner = phone.other().login("mitra").await;
    let theirs = Some(partner.access.as_str());
    let selfie = "/uploads?purpose=SELFIE";
    let (status, _) = phone.send(Method::POST, selfie, theirs, PNG.to_vec()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let ask = json!({ "purpose": "SELFIE" });
    let (status, token) = phone
        .call(Method::POST, "/uploads/capture-token", theirs, ask)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{token}");
    let once = format!(
        "{selfie}&captureToken={}",
        token["captureToken"].as_str().unwrap()
    );
    for expected in [StatusCode::CREATED, StatusCode::BAD_REQUEST] {
        let (status, _) = phone.send(Method::POST, &once, theirs, PNG.to_vec()).await;
        assert_eq!(status, expected);
    }
}
