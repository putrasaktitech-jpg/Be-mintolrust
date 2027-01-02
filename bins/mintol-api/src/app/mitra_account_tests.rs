use axum::http::{Method, StatusCode};
use identity::legal::LEGAL_VERSION;
use partner::{skill_catalog::find_skill, skill_reviews::VideoDecision};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    mitra_job_tests::{sql, take_photo},
    mitra_money_tests::{PIN, paid_job, partner_with_bank},
    mitra_skill_tests::record,
    order_tests::{PNG, open_partner},
    tests::{Phone, Session},
};

const DISTRICT: &str = "11.01.01";

pub(super) struct App<'a> {
    pub phone: &'a Phone,
    pub session: Session,
}

impl App<'_> {
    pub async fn send(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let access = Some(self.session.access.as_str());
        self.phone.call(method, path, access, body).await
    }

    pub async fn get(&self, path: &str) -> Value {
        let (status, body) = self.send(Method::GET, path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    pub async fn ok(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, body) = self.send(method, path, body).await;
        assert!(status.is_success(), "{path}: {status} {body}");
        body
    }

    pub async fn refused(&self, method: Method, path: &str, body: Value, words: &str) {
        let (status, body) = self.send(method, path, body).await;
        assert!(status.is_client_error(), "{path}: {status} {body}");
        let message = body["message"].as_str().unwrap();
        assert!(message.contains(words), "{message}");
    }

    pub async fn upload(&self, purpose: &str) -> String {
        let path = format!("/uploads?purpose={purpose}");
        let access = Some(self.session.access.as_str());
        let (status, saved) = self
            .phone
            .send(Method::POST, &path, access, PNG.to_vec())
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let saved: Value = serde_json::from_slice(&saved).unwrap();
        saved["id"].as_str().unwrap().to_owned()
    }

    pub async fn mitra_id(&self) -> Uuid {
        sqlx::query_scalar("SELECT id FROM partner.mitras WHERE account_id = $1")
            .bind(self.session.account_id)
            .fetch_one(&self.phone.pool)
            .await
            .unwrap()
    }
}

fn random_nik(birth: &str) -> String {
    format!("317101{birth}{:04}", Uuid::new_v4().as_u128() % 9000 + 1000)
}

fn registration(nik: &str) -> Value {
    json!({
        "name": "Budi Santoso", "gender": "LAKI_LAKI", "nik": nik, "districtCode": DISTRICT,
        "acTypes": [], "payoutChannelCode": "ID_BCA", "bankAccountNumber": "123-456-7890",
        "bankAccountHolderName": "Budi Santoso", "acceptTerms": true
    })
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn new_partner_registers_and_waits_for_review() {
    let phone = Phone::new().await;
    let app = App {
        session: phone.login("mitra").await,
        phone: &phone,
    };
    let path = "/mitra/registration";
    let empty = app.get(path).await;
    assert_eq!(empty["status"], "REGISTERING");
    assert_eq!(empty["nikSaved"], false);
    assert_eq!(empty["ktpPhoto"], Value::Null);

    let nik = random_nik("050895");
    let mut body = registration(&nik);
    app.refused(Method::POST, path, body.clone(), "Setujui pemakaian data")
        .await;
    let agree = json!({ "kinds": ["IDENTITY", "SKCK"], "version": LEGAL_VERSION });
    app.ok(Method::POST, "/consents", agree).await;
    app.refused(Method::POST, path, body.clone(), "e-KTP").await;
    body["ktpUploadId"] = json!(app.upload("KTP").await);
    body["selfieUploadId"] = json!(take_photo(&phone, &app.session.access, "SELFIE").await);
    let mut young = body.clone();
    young["nik"] = json!(random_nik("050812"));
    app.refused(Method::POST, path, young, "21 tahun").await;

    // Belum lulus keahlian: berkasnya disimpan, tetapi belum masuk antrean periksa.
    let saved = app.ok(Method::POST, path, body.clone()).await;
    assert_eq!(saved["status"], "REGISTERING");
    assert_eq!(saved["qualified"], false);
    assert_eq!(saved["payoutChannelCode"], "ID_BCA");
    assert_eq!(saved["bankAccountNumber"], "1234567890");
    assert_eq!(saved["district"]["district"]["code"], DISTRICT);
    assert!(
        saved["ktpPhoto"]["url"]
            .as_str()
            .unwrap()
            .starts_with("/files/")
    );

    let account = app.session.account_id.to_string();
    let pass = "UPDATE partner.mitras SET categories = '{ac}' WHERE account_id = $1::uuid";
    sql(&phone, pass, &account).await;
    app.refused(Method::POST, path, body.clone(), "tipe AC")
        .await;
    body["acTypes"] = json!(["SPLIT_WALL_1PK"]);
    // NIK dan foto yang sudah tersimpan tidak perlu dikirim lagi.
    for key in ["nik", "ktpUploadId", "selfieUploadId"] {
        body.as_object_mut().unwrap().remove(key);
    }
    let saved = app.ok(Method::POST, path, body.clone()).await;
    assert_eq!(saved["status"], "PENDING_SKCK");
    let receipt = json!({ "uploadId": app.upload("SKCK").await, "isReceipt": true });
    let saved = app.ok(Method::POST, "/mitra/skck", receipt).await;
    assert!(saved["skckDueAt"].is_string());
    assert_eq!(app.get("/me").await["mitraStatus"], "PENDING_SKCK");
    let original = json!({ "uploadId": app.upload("SKCK").await });
    app.ok(Method::POST, "/mitra/skck", original).await;
    assert_eq!(app.get("/me").await["mitraStatus"], "PENDING_REVIEW");

    let (mitra_id, admin) = (app.mitra_id().await, Uuid::new_v4());
    let partners = &phone.api.partner;
    partners
        .reject(admin, mitra_id, "Foto KTP buram.")
        .await
        .unwrap();
    assert!(partners.approve(admin, mitra_id).await.is_err());
    let view = app.get(path).await;
    assert_eq!(view["status"], "REGISTERING");
    assert_eq!(view["rejectionReason"], "Foto KTP buram.");
    assert_eq!(
        app.ok(Method::POST, path, body.clone()).await["status"],
        "PENDING_REVIEW"
    );
    partners.approve(admin, mitra_id).await.unwrap();
    assert!(app.get(path).await["skckVerifiedAt"].is_string());
    app.refused(Method::POST, path, body, "Data partner aktif")
        .await;

    // KTP yang sama tidak bisa dipakai akun lain.
    let other = phone.other();
    let copy = App {
        session: other.login("mitra").await,
        phone: &other,
    };
    let agree = json!({ "kinds": ["IDENTITY"], "version": LEGAL_VERSION });
    copy.ok(Method::POST, "/consents", agree).await;
    let mut body = registration(&nik);
    body["ktpUploadId"] = json!(copy.upload("KTP").await);
    body["selfieUploadId"] = json!(take_photo(&other, &copy.session.access, "SELFIE").await);
    copy.refused(Method::POST, path, body, "sudah terdaftar")
        .await;
    // Foto KTP milik orang lain juga tidak bisa dipakai.
    let mut stolen = registration(&random_nik("050890"));
    stolen["ktpUploadId"] = view["ktpPhoto"]["id"].clone();
    copy.refused(Method::POST, path, stolen, "tidak ditemukan")
        .await;
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn passing_the_video_sends_the_saved_files_to_review() {
    let phone = Phone::new().await;
    let app = App {
        session: phone.login("mitra").await,
        phone: &phone,
    };
    let agree = json!({ "kinds": ["IDENTITY", "SKCK"], "version": LEGAL_VERSION });
    app.ok(Method::POST, "/consents", agree).await;
    let mut body = registration(&random_nik("050895"));
    body["ktpUploadId"] = json!(app.upload("KTP").await);
    body["selfieUploadId"] = json!(take_photo(&phone, &app.session.access, "SELFIE").await);
    let path = "/mitra/registration";
    let saved = app.ok(Method::POST, path, body).await;
    assert_eq!(saved["status"], "REGISTERING");

    let agreed = json!({ "pledgeAccepted": true });
    let video = record(&app, "cuci_mobil_motor", agreed).await;
    let (menu, _) = find_skill("cuci_mobil_motor").unwrap();
    let services: Vec<String> = menu.services().into_iter().map(str::to_owned).collect();
    phone
        .api
        .partner
        .decide_video(
            Uuid::new_v4(),
            video,
            VideoDecision::Approve,
            &services,
            "Alat lengkap",
        )
        .await
        .unwrap();
    assert_eq!(app.get(path).await["status"], "PENDING_SKCK");
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_changes_schedule_services_and_bank() {
    let phone = Phone::new().await;
    let (session, _) = partner_with_bank(&phone, "15.01.01").await;
    let app = App {
        session,
        phone: &phone,
    };
    let path = "/mitra/work";
    let work = app.get(path).await;
    assert_eq!(work["payout"]["channelName"], "BCA");
    let all = work["allowedServices"].as_array().unwrap().clone();
    assert!(all.len() > 1, "{work}");

    let change = json!({
        "workDays": [0, 6, 6], "workStart": 9, "workEnd": 17, "bio": " Rapi dan tepat waktu ",
        "services": [all[0]], "gender": "PEREMPUAN",
        "offFrom": "2027-02-01", "offUntil": "2027-02-05"
    });
    let work = app.ok(Method::PATCH, path, change).await;
    assert_eq!(
        work["schedule"],
        json!({ "days": [0, 6], "start": 9, "end": 17, "offFrom": "2027-02-01", "offUntil": "2027-02-05" })
    );
    assert_eq!(work["bio"], "Rapi dan tepat waktu");
    assert_eq!(work["gender"], "PEREMPUAN");
    assert_eq!(work["services"], json!([all[0]]));
    // Layanan yang dimatikan tetap bisa dinyalakan lagi, dan yang tidak dikirim tidak berubah.
    assert_eq!(work["allowedServices"].as_array().unwrap(), &all);
    let back = json!({ "services": all, "offFrom": null, "offUntil": null });
    let work = app.ok(Method::PATCH, path, back).await;
    assert_eq!(work["services"].as_array().unwrap().len(), all.len());
    assert_eq!(work["schedule"]["offFrom"], Value::Null);
    assert_eq!(work["schedule"]["start"], 9);

    for (wrong, words) in [
        (json!({ "workEnd": 9 }), "Jam selesai"),
        (json!({ "workDays": [] }), "hari kerja"),
        (
            json!({ "services": ["pijat_keluarga"] }),
            "di luar keahlianmu",
        ),
        (json!({ "services": [] }), "minimal satu layanan"),
        (json!({ "acTypes": ["X"] }), "Tipe AC"),
        (json!({ "bio": "a".repeat(161) }), "160"),
        (
            json!({ "offFrom": "2027-02-01", "offUntil": "2027-05-01" }),
            "60 hari",
        ),
    ] {
        app.refused(Method::PATCH, path, wrong, words).await;
    }

    let bank = json!({
        "payoutChannelCode": "ID_BNI", "bankAccountNumber": "99887766", "bankAccountHolderName": "Budi"
    });
    let path = "/mitra/work/payout-account";
    let access = app.session.access.as_str();
    let (status, _) = phone
        .call_with_pin(path, access, "000111", bank.clone())
        .await;
    assert!(status.is_client_error());
    let (status, work) = phone.call_with_pin(path, access, PIN, bank).await;
    assert_eq!(status, StatusCode::OK, "{work}");
    // Rekening lama tetap tampil selama yang baru masih diamankan.
    assert_eq!(work["payout"]["channelCode"], "ID_BCA");
    assert_eq!(work["pendingPayout"]["channelCode"], "ID_BNI");
    assert!(work["pendingPayout"]["requestedAt"].is_string());
    let work = app.ok(Method::DELETE, path, Value::Null).await;
    assert_eq!(work["payout"]["channelCode"], "ID_BCA");
    assert_eq!(work["pendingPayout"], Value::Null);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_reads_terms_and_announcements() {
    let phone = Phone::new().await;
    let app = App {
        session: phone.login("mitra").await,
        phone: &phone,
    };
    let terms = app.get("/mitra/terms").await;
    assert_eq!(terms["accepted"], false);
    let clauses = terms["clauses"].as_array().unwrap();
    assert_eq!(clauses.len(), 7);
    let wages = clauses[1]["body"].as_str().unwrap();
    assert!(wages.contains("8%") && wages.contains("5%"), "{wages}");
    let accepted = app.ok(Method::POST, "/mitra/terms/accept", Value::Null);
    assert_eq!(accepted.await["accepted"], true);

    let post = |kind: &str| partner::posts::NewPost {
        kind: kind.to_owned(),
        title: format!("Kabar {}", Uuid::new_v4()),
        body: "Isi kabar untuk mitra.".to_owned(),
        duration_minutes: None,
    };
    let admin = Uuid::new_v4();
    let news = post("PENGUMUMAN");
    let id = partner::posts::create_post(&phone.pool, admin, &news)
        .await
        .unwrap();
    let wrong = post("IKLAN");
    assert!(
        partner::posts::create_post(&phone.pool, admin, &wrong)
            .await
            .is_err()
    );
    let listed = app.get("/mitra/posts?kind=PENGUMUMAN").await;
    let mine = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(id))
        .unwrap();
    assert_eq!(mine["title"], news.title);
    assert_eq!(mine["readAt"], Value::Null);
    let unread = app.get("/mitra/posts/unread").await["pengumuman"]
        .as_i64()
        .unwrap();
    let read = format!("/mitra/posts/{id}/read");
    app.ok(Method::POST, &read, Value::Null).await;
    app.ok(Method::POST, &read, Value::Null).await;
    let listed = app.get("/mitra/posts?kind=PENGUMUMAN").await;
    let is_read = |p: &Value| p["id"] == json!(id) && p["readAt"].is_string();
    assert!(listed.as_array().unwrap().iter().any(is_read));
    partner::posts::archive_post(&phone.pool, id).await.unwrap();
    assert!(
        app.get("/mitra/posts/unread").await["pengumuman"]
            .as_i64()
            .unwrap()
            < unread
    );
    app.refused(Method::POST, &read, Value::Null, "tidak ditemukan")
        .await;
    assert_eq!(
        app.get("/mitra/prices/hint?q=freon").await["hint"],
        Value::Null
    );
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn customer_sees_partner_profile_and_keeps_favorites() {
    let phone = Phone::new().await;
    let partner_phone = phone.other();
    let partner = App {
        session: open_partner(&partner_phone, "18.73.03").await,
        phone: &partner_phone,
    };
    let customer = App {
        session: phone.login("customer").await,
        phone: &phone,
    };
    let id = partner.mitra_id().await;
    // Empat pekerjaan dari satu pelanggan hanya dihitung dua; nilainya dihitung yang terbaru.
    for _ in 0..4 {
        paid_job(&phone, id, customer.session.account_id, 0).await;
    }
    sqlx::query(
        "INSERT INTO orders_dispatch.order_ratings
             (order_id, mitra_id, stars, kebersihan, ketepatan, komunikasi, harga, tags, comment, created_at)
         SELECT id, mitra_id, n, n, n, n, n, '{Rapi}', 'Bagus', NOW() + n * INTERVAL '1 second'
         FROM (SELECT id, mitra_id, (1 + ROW_NUMBER() OVER ())::int AS n
               FROM orders_dispatch.orders WHERE mitra_id = $1) o",
    )
    .bind(id)
    .execute(&phone.pool)
    .await
    .unwrap();

    let path = format!("/customer/mitras/{id}");
    let profile = customer.get(&path).await;
    assert_eq!(profile["jobsDone"], 2);
    assert_eq!(profile["qualityBadge"], false);
    assert_eq!(profile["rating"]["average"], 5.0);
    assert_eq!(profile["rating"]["count"], 1);
    assert_eq!(profile["topTags"], json!([{ "tag": "Rapi", "count": 4 }]));
    assert_eq!(profile["recentReviews"][0]["reviewerName"], "Bu Wati");
    assert_eq!(profile["favorite"], false);
    let text = profile.to_string();
    assert!(
        !text.contains("phone") && !text.contains("account"),
        "{text}"
    );
    assert!(
        partner
            .get("/mitra/profile")
            .await
            .get("favorite")
            .is_none()
    );

    let favorite = format!("{path}/favorite");
    for _ in 0..2 {
        customer.ok(Method::PUT, &favorite, Value::Null).await;
    }
    let saved = customer.get("/customer/mitras/favorites").await;
    assert_eq!(saved.as_array().unwrap().len(), 1);
    assert_eq!(saved[0]["ratingCount"], 1);
    assert_eq!(customer.get(&path).await["favorite"], true);

    // Favorit orang lain tidak terlihat, dan mitra tidak bisa memfavoritkan dirinya.
    let own = App {
        session: partner_phone.login("customer").await,
        phone: &partner_phone,
    };
    assert_eq!(own.get("/customer/mitras/favorites").await, json!([]));
    own.refused(Method::PUT, &favorite, Value::Null, "diri sendiri")
        .await;
    let stop = "UPDATE partner.mitras SET status = 'SUSPENDED' WHERE id = $1::uuid";
    sql(&phone, stop, &id.to_string()).await;
    customer
        .refused(Method::GET, &path, Value::Null, "tidak ditemukan")
        .await;
    assert_eq!(customer.get("/customer/mitras/favorites").await, json!([]));
    customer.ok(Method::DELETE, &favorite, Value::Null).await;
}
