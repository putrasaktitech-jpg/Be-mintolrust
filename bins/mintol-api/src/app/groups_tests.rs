use axum::http::{Method, StatusCode};
use chrono::{Duration, Utc};
use serde_json::{Value, json};

use super::{
    mitra_account_tests::App,
    order_tests::{new_order, open_partner},
    tests::Phone,
};

const DISTRICT: &str = "12.01.01";

async fn house(phone: &Phone) -> App<'_> {
    App {
        session: phone.login("customer").await,
        phone,
    }
}

fn joining(code: &Value, address: &str, units: i32) -> Value {
    let mut body = new_order(DISTRICT);
    body["groupCode"] = code.clone();
    body["addressLine"] = json!(address);
    body["units"] = json!(units);
    body["location"] = json!({ "lat": 1.7, "lng": 98.8 });
    body
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn neighbours_share_one_partner_and_a_discount() {
    let phones = (Phone::new().await, Phone::new().await, Phone::new().await);
    let partner_phone = phones.0.other();
    let partner = App {
        session: open_partner(&partner_phone, DISTRICT).await,
        phone: &partner_phone,
    };
    let (host, guest, outsider) = (
        house(&phones.0).await,
        house(&phones.1).await,
        house(&phones.2).await,
    );
    let visit = json!({ "date": (Utc::now() + Duration::days(2)).date_naive(), "slot": "SIANG" });
    let group = host
        .ok(
            Method::POST,
            "/customer/groups",
            json!({ "placeLabel": "Kos <b>Melati</b>", "districtCode": DISTRICT, "visit": visit }),
        )
        .await;
    assert_eq!(
        (&group["open"], &group["isHost"]),
        (&json!(true), &json!(true))
    );
    let code = &group["code"];
    let orders = "/customer/orders";

    let first = host
        .ok(Method::POST, orders, joining(code, "Kamar 1", 2))
        .await;
    assert_eq!(first["groupDiscount"], 0);
    // Aturan gabung: sekali per akun, kecamatan dan radius sama, dan muat di kuota unit.
    host.refused(
        Method::POST,
        orders,
        joining(code, "Kamar 9", 1),
        "sudah bergabung",
    )
    .await;
    let mut far = joining(code, "Kamar 2", 2);
    far["location"]["lat"] = json!(1.71);
    guest
        .refused(Method::POST, orders, far, "maks. 100 m")
        .await;
    guest
        .refused(
            Method::POST,
            orders,
            joining(code, "Kamar 2", 5),
            "tinggal 4 unit",
        )
        .await;
    let mut elsewhere = joining(code, "Kamar 2", 2);
    elsewhere["districtCode"] = json!("12.01.02");
    guest
        .refused(Method::POST, orders, elsewhere, "untuk alamat di")
        .await;

    let second = guest
        .ok(Method::POST, orders, joining(code, "Kamar 2", 2))
        .await;
    let saved = second["groupDiscount"].as_i64().unwrap();
    assert!(saved > 0, "{second}");
    let sum = second["subtotal"].as_i64().unwrap() + second["appFee"].as_i64().unwrap();
    assert_eq!(second["total"].as_i64().unwrap(), sum);
    assert_eq!(second["canReschedule"], false);
    let first_path = format!("{orders}/{}", first["id"].as_str().unwrap());
    let second_path = format!("{orders}/{}", second["id"].as_str().unwrap());
    let cheaper = host.get(&first_path).await;
    assert_eq!(
        cheaper["total"].as_i64().unwrap(),
        first["total"].as_i64().unwrap() - cheaper["groupDiscount"].as_i64().unwrap()
    );
    assert!(cheaper["groupDiscount"].as_i64().unwrap() > 0);
    guest
        .refused(
            Method::POST,
            &format!("{second_path}/reschedule"),
            json!({ "date": visit["date"], "slot": "SORE" }),
            "pesan bareng",
        )
        .await;

    // Satu tawaran berisi kedua rumah tanpa alamatnya; sekali terima, dua-duanya dipegang.
    let offers = partner.get("/mitra/offers").await;
    let offer = &offers[0];
    let stops = offer["group"]["stops"].as_array().unwrap();
    assert_eq!(stops.len(), 2, "{offer}");
    assert!(stops.iter().all(|s| s["addressLine"].is_null()));
    let accept = format!(
        "/mitra/offers/{}/accept",
        offer["offerId"].as_str().unwrap()
    );
    let job = partner.ok(Method::POST, &accept, Value::Null).await;
    assert_eq!(job["group"]["stops"][1]["addressLine"], "Kamar 2");
    for (app, path) in [(&host, &first_path), (&guest, &second_path)] {
        assert_eq!(app.get(path).await["status"], "ASSIGNED");
    }
    assert!(
        partner
            .get("/mitra/offers")
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Kode mulai tetangga hanya untuk pembuat grup, dan hanya setelah diizinkan pemiliknya.
    let lobby = format!("/customer/groups/{}", code.as_str().unwrap());
    let seen = |group: Value| group["members"][1]["delegatedStartCode"].clone();
    assert_eq!(seen(host.get(&lobby).await), Value::Null);
    let delegate = format!(
        "/customer/groups/orders/{}/delegate-code",
        second["id"].as_str().unwrap()
    );
    host.refused(
        Method::PATCH,
        &delegate,
        json!({ "delegate": true }),
        "tidak ditemukan",
    )
    .await;
    guest
        .ok(Method::PATCH, &delegate, json!({ "delegate": true }))
        .await;
    assert_eq!(
        seen(host.get(&lobby).await),
        guest.get(&second_path).await["startCode"]
    );
    let public = outsider.get(&lobby).await;
    assert_eq!(seen(public.clone()), Value::Null);
    assert_eq!(public["members"][0]["orderId"], Value::Null);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn an_invitation_page_remembers_the_phone_once() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let (host, guest) = (house(&phone).await, house(&other).await);
    let visit = json!({ "date": (Utc::now() + Duration::days(2)).date_naive(), "slot": "PAGI" });
    let body = json!({ "placeLabel": "Kos <b>Melati</b>", "districtCode": DISTRICT,
        "visit": visit, "locationMode": "CLUSTER" });
    let group = host.ok(Method::POST, "/customer/groups", body).await;
    let code = group["code"].as_str().unwrap();

    let (status, page) = phone.page(&format!("/bareng/{code}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Kos &lt;b&gt;Melati&lt;/b&gt;") && !page.contains("{{"));
    let claim = format!("/bareng/{code}/claim");
    let (_, page) = phone.page(&claim, Some("phone=12345")).await;
    assert!(page.contains("Nomor belum tersimpan"));
    let form = format!("phone={}", other.number.replace('+', ""));
    let (_, page) = phone.page(&claim, Some(&form)).await;
    assert!(page.contains("Undangan disimpan"), "{page}");

    let pending = "/customer/groups/pending-invite";
    assert_eq!(host.get(pending).await["group"], Value::Null);
    assert_eq!(guest.get(pending).await["group"]["code"], code);
    assert_eq!(guest.get(pending).await["group"], Value::Null);
}
