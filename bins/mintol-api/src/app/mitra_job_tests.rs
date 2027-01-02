use axum::http::{Method, StatusCode};
use partner::shift::MITRA_TERMS_VERSION;
use serde_json::{Value, json};

use super::{
    order_tests::{PNG, deliver_news, new_order, open_partner, place},
    tests::{Phone, Session},
};

const HOME: (f64, f64) = (-5.4210, 105.2600);
/// Kota lain, di luar jangkauan mitra yang posisinya dekat `HOME`.
const FAR_HOME: (f64, f64) = (-3.7900, 102.2600);

/// Foto yang diambil langsung dari kamera aplikasi mitra.
pub(super) async fn take_photo(phone: &Phone, access: &str, purpose: &str) -> String {
    let access = Some(access);
    let ask = json!({ "purpose": purpose });
    let (status, token) = phone
        .call(Method::POST, "/uploads/capture-token", access, ask)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{token}");
    let token = token["captureToken"].as_str().unwrap();
    let path = format!("/uploads?purpose={purpose}&captureToken={token}");
    let (status, saved) = phone.send(Method::POST, &path, access, PNG.to_vec()).await;
    assert_eq!(status, StatusCode::CREATED);
    let saved: Value = serde_json::from_slice(&saved).unwrap();
    saved["id"].as_str().unwrap().to_owned()
}

pub(super) async fn sql(phone: &Phone, statement: &str, id: &str) {
    sqlx::query(statement)
        .bind(id)
        .execute(&phone.pool)
        .await
        .unwrap();
}

fn located_order(district: &str, home: (f64, f64), slot: &str) -> Value {
    let mut body = new_order(district);
    body["location"] = json!({ "lat": home.0, "lng": home.1 });
    if slot == "ASAP" {
        body.as_object_mut().unwrap().remove("visit");
    } else {
        body["visit"]["slot"] = json!(slot);
    }
    body
}

struct Job<'a> {
    phone: &'a Phone,
    partner: &'a Session,
    path: String,
}

impl Job<'_> {
    async fn post(&self, action: &str, body: Value) -> (StatusCode, Value) {
        let path = format!("{}/{action}", self.path);
        let access = Some(self.partner.access.as_str());
        self.phone.call(Method::POST, &path, access, body).await
    }

    async fn ok(&self, action: &str, body: Value) -> Value {
        let (status, body) = self.post(action, body).await;
        assert_eq!(status, StatusCode::OK, "{action}: {body}");
        body
    }

    async fn refused(&self, action: &str, body: Value, status: StatusCode, words: &str) {
        let (got, body) = self.post(action, body).await;
        assert_eq!(got, status, "{action}: {body}");
        let message = body["message"].as_str().unwrap();
        assert!(message.contains(words), "{message}");
    }
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_goes_online_works_and_gets_the_order_paid() {
    let district = "18.71.01";
    let phone = Phone::new().await;
    let partner_phone = phone.other();
    let partner = open_partner(&partner_phone, district).await;
    let theirs = Some(partner.access.as_str());
    let account = partner.account_id.to_string();

    // Syarat online diperiksa satu per satu: S&K, lalu selfie.
    sql(
        &phone,
        "UPDATE partner.mitras SET is_online = FALSE, last_selfie_at = NULL WHERE account_id = $1::uuid",
        &account,
    )
    .await;
    let go = json!({ "online": true });
    let online = async || {
        phone
            .call(Method::POST, "/mitra/online", theirs, go.clone())
            .await
    };
    let (status, refused) = online().await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(refused["message"].as_str().unwrap().contains("S&K Partner"));
    let accept_terms = format!(
        "UPDATE partner.mitras SET terms_version = '{MITRA_TERMS_VERSION}' WHERE account_id = $1::uuid"
    );
    sql(&phone, &accept_terms, &account).await;
    let (_, refused) = online().await;
    assert!(refused["message"].as_str().unwrap().contains("selfie"));
    let selfie = json!({ "uploadId": take_photo(&phone, &partner.access, "SELFIE").await });
    let (status, saved) = phone
        .call(Method::POST, "/mitra/selfie", theirs, selfie)
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(saved["selfieValidUntil"].is_string());
    assert_eq!(online().await, (StatusCode::OK, json!({ "online": true })));
    let abroad = json!({ "lat": 48.85, "lng": 2.35 });
    let (status, _) = phone
        .call(Method::POST, "/mitra/location", theirs, abroad)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let near = json!({ "lat": HOME.0 + 0.01, "lng": HOME.1 });
    let (status, _) = phone
        .call(Method::POST, "/mitra/location", theirs, near.clone())
        .await;
    assert_eq!(status, StatusCode::OK);

    let customer = phone.login("customer").await;
    let access = Some(customer.access.as_str());
    let mut body = located_order(district, HOME, "ASAP");
    body["paymentMethod"] = json!("QRIS");
    let order = place(&phone, access, body).await;
    let id = order["id"].as_str().unwrap();

    let (status, offers) = phone
        .call(Method::GET, "/mitra/offers", theirs, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{offers}");
    let offer = &offers[0];
    assert!(offer["wage"].as_i64().unwrap() > 0);
    assert_eq!(
        offer["wage"].as_i64().unwrap() + offer["partnerCommission"].as_i64().unwrap(),
        order["subtotal"].as_i64().unwrap()
    );
    assert!((offer["distance"]["km"].as_f64().unwrap() - 1.1).abs() < 0.2);
    // Alamat persis belum dibuka sebelum diterima.
    assert!(offer.get("addressLine").is_none() && offer.get("location").is_none());
    let accept = format!(
        "/mitra/offers/{}/accept",
        offer["offerId"].as_str().unwrap()
    );
    let stranger = open_partner(&phone.stranger(), "18.72.01").await;
    let (status, _) = phone
        .call(Method::POST, &accept, Some(&stranger.access), Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, taken) = phone.call(Method::POST, &accept, theirs, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    assert_eq!(taken["status"], "ASSIGNED");
    assert_eq!(taken["addressLine"], "Jl. Melati No. 5");
    assert!(taken["customerPhone"].is_string() && taken.get("startCode").is_none());

    let job = Job {
        phone: &phone,
        partner: &partner,
        path: format!("/mitra/jobs/{id}"),
    };
    let conflict = StatusCode::CONFLICT;
    job.refused(
        "advance",
        json!({ "to": "ARRIVED" }),
        conflict,
        "tidak berurutan",
    )
    .await;
    job.refused("location", near.clone(), conflict, "menuju pelanggan")
        .await;
    job.ok("advance", json!({ "to": "ON_THE_WAY" })).await;
    job.ok("location", near).await;
    let track = format!("/customer/orders/{id}");
    let (_, seen) = phone.call(Method::GET, &track, access, Value::Null).await;
    assert!(seen["tracking"]["distanceKm"].is_number(), "{seen}");

    let missing = json!({ "to": "ARRIVED" });
    job.refused("advance", missing, StatusCode::BAD_REQUEST, "belum terbaca")
        .await;
    let far = json!({ "to": "ARRIVED", "lat": HOME.0 + 0.01, "lng": HOME.1 });
    job.refused("advance", far, conflict, "maks. 500 m").await;
    let faked = json!({ "to": "ARRIVED", "lat": HOME.0, "lng": HOME.1, "mocked": true });
    job.refused("advance", faked, conflict, "GPS palsu").await;
    let here = json!({ "to": "ARRIVED", "lat": HOME.0, "lng": HOME.1 });
    job.ok("advance", here).await;
    let (_, seen) = phone.call(Method::GET, &track, access, Value::Null).await;
    assert_eq!(seen["tracking"], Value::Null);

    job.refused(
        "advance",
        json!({ "to": "IN_PROGRESS" }),
        conflict,
        "Pindai kode",
    )
    .await;
    let code = seen["startCode"].as_str().unwrap().to_owned();
    let wrong = if code == "1111" { "2222" } else { "1111" };
    let guess = json!({ "to": "IN_PROGRESS", "code": wrong });
    job.refused("advance", guess, conflict, "salah").await;
    let start = json!({ "to": "IN_PROGRESS", "code": code });
    job.ok("advance", start).await;

    let done = json!({ "to": "AWAITING_PAYMENT" });
    job.refused("advance", done.clone(), conflict, "Foto dulu")
        .await;
    for (kind, purpose) in [("BEFORE", "JOB_BEFORE"), ("AFTER", "JOB_AFTER")] {
        let photo = take_photo(&phone, &partner.access, purpose).await;
        let odd = json!({ "uploadId": photo, "kind": kind, "slot": "ngawur" });
        job.refused("photos", odd, StatusCode::BAD_REQUEST, "tidak dikenal")
            .await;
        job.ok("photos", json!({ "uploadId": photo, "kind": kind }))
            .await;
    }
    let small = json!({ "description": "Freon", "amount": 150_000 });
    job.refused("extras", small, StatusCode::BAD_REQUEST, "wajib pakai foto")
        .await;
    let proof = take_photo(&phone, &partner.access, "JOB_BEFORE").await;
    let extra = json!({ "description": "Freon", "amount": 150_000, "photoUploadId": proof });
    let view = job.ok("extras", extra).await;
    assert_eq!(view["extras"][0]["status"], "PROPOSED");
    job.refused("advance", done.clone(), conflict, "menunggu jawaban")
        .await;
    let withdraw = format!(
        "extras/{}/withdraw",
        view["extras"][0]["id"].as_str().unwrap()
    );
    assert_eq!(job.ok(&withdraw, json!({})).await["extras"], json!([]));

    let finished = job.ok("advance", done).await;
    assert_eq!(finished["status"], "AWAITING_PAYMENT");
    // Pelanggan memilih QRIS, jadi kodenya langsung tampil di HP mitra.
    assert_eq!(finished["payment"]["state"], "va_created");
    assert_eq!(finished["payment"]["qris"]["amount"], order["total"]);
    assert_eq!(
        job.ok("qris", json!({})).await["payment"]["qris"]["expiresAt"],
        finished["payment"]["qris"]["expiresAt"]
    );
    job.refused("simulate-qris-paid", json!({}), conflict, "staging")
        .await;
    deliver_news(&phone, id).await;
    job.ok("remind-payment", json!({})).await;
    job.refused("remind-payment", json!({}), conflict, "10 menit")
        .await;
    deliver_news(&phone, id).await;
    let (_, inbox) = phone
        .call(Method::GET, "/notifications", access, Value::Null)
        .await;
    assert!(
        inbox["items"][0]["title"]
            .as_str()
            .unwrap()
            .contains("tinggal bayar")
    );

    let (_, jobs) = phone
        .call(Method::GET, "/mitra/jobs", theirs, Value::Null)
        .await;
    assert_eq!(jobs[0]["id"], id);
    let away = json!({ "online": false });
    phone
        .call(Method::POST, "/mitra/online", theirs, away)
        .await;
    let located: bool = sqlx::query_scalar(
        "SELECT current_location IS NOT NULL FROM partner.mitras WHERE account_id = $1",
    )
    .bind(partner.account_id)
    .fetch_one(&phone.pool)
    .await
    .unwrap();
    assert!(!located);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_can_step_back_and_others_cannot_touch_the_job() {
    let district = "17.71.01";
    let phone = Phone::new().await;
    let partner_phone = phone.other();
    let partner = open_partner(&partner_phone, district).await;
    let theirs = Some(partner.access.as_str());
    let customer = phone.login("customer").await;
    let access = Some(customer.access.as_str());

    let order = place(&phone, access, located_order(district, FAR_HOME, "SIANG")).await;
    let id = order["id"].as_str().unwrap();
    let (_, offers) = phone
        .call(Method::GET, "/mitra/offers", theirs, Value::Null)
        .await;
    let offer = format!("/mitra/offers/{}", offers[0]["offerId"].as_str().unwrap());
    let (status, _) = phone
        .call(
            Method::POST,
            &format!("{offer}/accept"),
            theirs,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let job = Job {
        phone: &phone,
        partner: &partner,
        path: format!("/mitra/jobs/{id}"),
    };
    let conflict = StatusCode::CONFLICT;
    let depart = json!({ "to": "ON_THE_WAY" });
    job.refused("advance", depart, conflict, "Berangkat bisa mulai pukul")
        .await;

    // Mitra lain tidak bisa membaca atau mengubah, dan tidak dibedakan dari yang tidak ada.
    let other_phone = phone.stranger();
    let other = open_partner(&other_phone, "17.01.01").await;
    let intruder = Job {
        phone: &phone,
        partner: &other,
        path: job.path.clone(),
    };
    let photo = take_photo(&phone, &other.access, "JOB_BEFORE").await;
    let missing = StatusCode::NOT_FOUND;
    for (action, body) in [
        ("advance", json!({ "to": "ON_THE_WAY" })),
        ("photos", json!({ "uploadId": photo, "kind": "BEFORE" })),
        (
            "extras",
            json!({ "description": "Freon", "amount": 20_000 }),
        ),
        ("release", json!({ "reason": "motor mogok" })),
        ("customer-absent", json!({})),
        ("customer-flag", json!({ "reasons": ["KASAR"] })),
        ("remind-payment", json!({})),
        ("qris", json!({})),
    ] {
        intruder
            .refused(action, body, missing, "tidak ditemukan")
            .await;
    }
    let steal = json!({ "reason": "HARASSMENT" });
    intruder
        .refused("safety-cancel", steal, conflict, "tidak sedang aktif")
        .await;
    let (status, _) = phone
        .call(Method::GET, &job.path, Some(&other.access), Value::Null)
        .await;
    assert_eq!(status, missing);
    // Foto mitra lain tidak bisa dipakai sebagai bukti.
    sql(
        &phone,
        "UPDATE orders_dispatch.orders SET status = 'ARRIVED', arrived_at = NOW() WHERE id = $1::uuid",
        id,
    )
    .await;
    let borrowed = json!({ "uploadId": photo, "kind": "BEFORE" });
    job.refused(
        "photos",
        borrowed,
        StatusCode::BAD_REQUEST,
        "tidak ditemukan",
    )
    .await;

    let reason = json!({ "reason": "motor saya mogok" });
    job.refused("release", reason.clone(), conflict, "sudah di lokasi")
        .await;
    job.refused("customer-absent", json!({}), conflict, "Tunggu dan hubungi")
        .await;
    let flag = json!({ "reasons": ["KASAR", "LAINNYA"], "note": "Membentak" });
    let flagged = job.ok("customer-flag", flag.clone()).await;
    assert_eq!(flagged["customerFlagged"], true);
    job.refused("customer-flag", flag, conflict, "sudah menandai")
        .await;
    sql(
        &phone,
        "UPDATE orders_dispatch.orders SET arrived_at = NOW() - INTERVAL '11 minutes' WHERE id = $1::uuid",
        id,
    )
    .await;
    let absent = job.ok("customer-absent", json!({})).await;
    assert_eq!(absent["cancelled"], true);
    assert_eq!(absent["cancellationFee"], 0);

    // Pelanggan yang ditandai tidak mendapat mitra yang sama lagi, dan di kota ini hanya ada dia.
    let again = located_order(district, FAR_HOME, "PAGI");
    let (status, full) = phone
        .call(Method::POST, "/customer/orders", access, again)
        .await;
    assert_eq!((status, &full["code"]), (conflict, &json!("VISIT_FULL")));

    // Berhenti demi keselamatan tidak dibayar bila tidak ada uang yang tertahan.
    let neighbour = phone.stranger().login("customer").await;
    let next = place(
        &phone,
        Some(&neighbour.access),
        located_order(district, FAR_HOME, "SORE"),
    )
    .await;
    let (_, offers) = phone
        .call(Method::GET, "/mitra/offers", theirs, Value::Null)
        .await;
    let offer = format!("/mitra/offers/{}", offers[0]["offerId"].as_str().unwrap());
    phone
        .call(
            Method::POST,
            &format!("{offer}/accept"),
            theirs,
            Value::Null,
        )
        .await;
    let unsafe_job = Job {
        phone: &phone,
        partner: &partner,
        path: format!("/mitra/jobs/{}", next["id"].as_str().unwrap()),
    };
    let stop = json!({ "reason": "UNSAFE_LOCATION", "note": "Banjir" });
    let stopped = unsafe_job.ok("safety-cancel", stop).await;
    assert_eq!(stopped["compensationFee"], 0);
    assert_eq!(stopped["compensationPendingReview"], false);
    assert!(stopped["reason"].as_str().unwrap().ends_with("— Banjir"));
}
