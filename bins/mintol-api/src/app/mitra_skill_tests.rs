use axum::http::{Method, StatusCode};
use partner::{
    offer_penalties::{decide_penalty, list_penalty_reviews},
    pool::{PartnerNeed, list_capable_partners},
    service_quality::{SanctionDecision, decide_sanction, list_sanction_reviews},
    skill_reviews::{VideoDecision, list_video_reviews},
    skills::{list_expired_videos, mark_video_purged},
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    mitra_account_tests::App,
    mitra_money_tests::{paid_job, partner_with_bank},
    order_tests::open_partner,
    tests::Phone,
};

const MP4: &[u8] = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom";

async fn film(app: &App<'_>) -> String {
    let ask = json!({ "purpose": "PRACTICAL" });
    let token = app.ok(Method::POST, "/uploads/capture-token", ask).await;
    let token = token["captureToken"].as_str().unwrap();
    let path = format!("/uploads?purpose=PRACTICAL&captureToken={token}");
    let access = Some(app.session.access.as_str());
    let (status, saved) = app
        .phone
        .send(Method::POST, &path, access, MP4.to_vec())
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let saved: Value = serde_json::from_slice(&saved).unwrap();
    saved["id"].as_str().unwrap().to_owned()
}

pub(super) async fn record(app: &App<'_>, menu: &str, body: Value) -> Uuid {
    let path = format!("/mitra/qualification/{menu}/video-session");
    let session = app.ok(Method::POST, &path, body).await;
    let id = session["sessionId"].as_str().unwrap();
    let path = format!("{path}/{id}/submit");
    let sent = json!({
        "uploadId": film(app).await, "durationSec": 31.4, "consentVerificationAccepted": true,
        "background": true
    });
    let result = app.ok(Method::POST, &path, sent).await;
    assert_eq!(result["status"], "NEEDS_REVIEW");
    id.parse().unwrap()
}

async fn run(phone: &Phone, statement: &str, id: Uuid) {
    sqlx::query(statement)
        .bind(id)
        .execute(&phone.pool)
        .await
        .unwrap();
}

async fn rate(app: &App<'_>, customer_id: Uuid, stars: i32) {
    let mitra_id = app.mitra_id().await;
    paid_job(app.phone, mitra_id, customer_id, 0).await;
    let order_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM orders_dispatch.orders WHERE mitra_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(mitra_id)
    .fetch_one(&app.phone.pool)
    .await
    .unwrap();
    app.phone
        .api
        .orders
        .submit_rating(customer_id, order_id, stars, 5, 5, 5, 5, &[], "")
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn video_opens_services_after_a_person_checks_it() {
    let phone = Phone::new().await;
    let app = App {
        session: phone.login("mitra").await,
        phone: &phone,
    };
    let menus = app.get("/mitra/qualifications").await;
    assert_eq!(menus.as_array().unwrap().len(), 12);
    assert_eq!(menus[0]["state"], "none");
    app.ok(
        Method::POST,
        "/mitra/qualifications/standards-ack",
        Value::Null,
    )
    .await;

    let base = "/mitra/qualification/servis_ac";
    let skill = app.get(base).await;
    assert!(
        skill["pledge"]["text"]
            .as_str()
            .unwrap()
            .contains("Data saya benar")
    );
    assert_eq!(skill["unlockedServices"], json!([]));
    assert_eq!(skill["tiers"][0]["state"], "available");

    let start = format!("{base}/video-session");
    app.refused(Method::POST, &start, json!({}), "pernyataan partner")
        .await;
    let agreed = json!({ "pledgeAccepted": true });
    let session = app.ok(Method::POST, &start, agreed.clone()).await;
    assert_eq!(session["minDurationSec"], 25);
    assert_eq!(session["guidedSteps"][1]["kind"], "pledge");
    let id = session["sessionId"].as_str().unwrap();
    let send = format!("{start}/{id}/submit");
    let checking = app.get(&format!("{start}/{id}/result")).await;
    assert_eq!(checking["status"], "CHECKING");

    let video = film(&app).await;
    let mut body = json!({
        "uploadId": video, "durationSec": 12, "consentVerificationAccepted": true
    });
    app.refused(Method::POST, &send, body.clone(), "terlalu singkat")
        .await;
    body["durationSec"] = json!(30);
    body["consentVerificationAccepted"] = json!(false);
    app.refused(Method::POST, &send, body.clone(), "wajib dicentang")
        .await;
    body["consentVerificationAccepted"] = json!(true);

    // Sesi dan video milik mitra lain tidak bisa dipakai atau dilihat.
    let other_phone = phone.other();
    let other = App {
        session: other_phone.login("mitra").await,
        phone: &other_phone,
    };
    other
        .refused(Method::POST, &send, body.clone(), "Foto tidak ditemukan")
        .await;
    other
        .refused(
            Method::GET,
            &format!("{start}/{id}/result"),
            Value::Null,
            "tidak ditemukan",
        )
        .await;

    let result = app.ok(Method::POST, &send, body.clone()).await;
    assert_eq!(result["status"], "NEEDS_REVIEW");
    app.refused(Method::POST, &send, body, "sudah selesai")
        .await;
    app.refused(Method::POST, &start, agreed.clone(), "sedang diperiksa")
        .await;
    assert_eq!(app.get(base).await["practical"]["status"], "needs_review");

    let admin = Uuid::new_v4();
    let video_id: Uuid = id.parse().unwrap();
    let waiting = list_video_reviews(&phone.pool).await.unwrap();
    assert!(waiting.iter().any(|v| v.id == video_id));
    let partner = &phone.api.partner;
    let review = partner.open_video_review(admin, video_id).await.unwrap();
    assert_eq!(review.opening_phrase, session["openingPhrase"]);
    assert!(review.video_url.is_some());
    let wrong = ["cuci_kulkas".to_owned()];
    assert!(
        partner
            .decide_video(admin, video_id, VideoDecision::Approve, &wrong, "Lengkap")
            .await
            .is_err()
    );
    let proven = ["cuci".to_owned(), "freon".to_owned()];
    partner
        .decide_video(
            admin,
            video_id,
            VideoDecision::Approve,
            &proven,
            "Alat lengkap",
        )
        .await
        .unwrap();
    assert!(
        partner
            .decide_video(admin, video_id, VideoDecision::Reject, &[], "Berubah")
            .await
            .is_err()
    );

    let skill = app.get(base).await;
    assert_eq!(skill["pledge"], Value::Null);
    assert_eq!(skill["qualified"], true);
    let mut unlocked = skill["unlockedServices"].as_array().unwrap().clone();
    unlocked.sort_by_key(|v| v.to_string());
    assert_eq!(json!(unlocked), json!(["cuci", "freon"]));
    let registration = app.get("/mitra/registration").await;
    assert_eq!(registration["qualified"], true);
    assert_eq!(registration["skckRequiredUpfront"], false);
    let done = app.get(&format!("{start}/{id}/result")).await;
    assert_eq!(done["status"], "PASSED");
    assert_eq!(done["serviceStatuses"]["cuci"], "ACTIVE");

    // Mematikan semua jasa tidak menghapus yang sudah terbukti.
    let toggle = format!("{base}/services");
    let off = app
        .ok(Method::POST, &toggle, json!({ "services": [] }))
        .await;
    assert_eq!(off["activeServices"], json!([]));
    assert_eq!(off["unlockedServices"].as_array().unwrap().len(), 2);
    assert_eq!(app.get("/mitra/work").await["services"], json!([]));
    let on = json!({ "services": ["cuci", "pasang"] });
    let on = app.ok(Method::POST, &toggle, on).await;
    assert_eq!(on["activeServices"], json!(["cuci"]));

    let certificates = app.get("/mitra/certificates").await;
    let path = certificates[0]["verifyPath"].as_str().unwrap();
    assert_eq!(certificates[0]["active"], false);
    let (status, page) = phone.send(Method::GET, path, None, Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8(page).unwrap();
    assert!(page.contains("Akun partner belum/tidak aktif.") && !page.contains("{{"));
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn rejected_video_waits_and_old_ones_are_purged() {
    let phone = Phone::new().await;
    let app = App {
        session: phone.login("mitra").await,
        phone: &phone,
    };
    let admin = Uuid::new_v4();
    let partner = &phone.api.partner;
    let agreed = json!({ "pledgeAccepted": true });
    let start = "/mitra/qualification/servis_ac/video-session";

    // Gagal pertama boleh langsung diulang; berikutnya menunggu.
    for is_second in [false, true] {
        let id = record(&app, "servis_ac", agreed.clone()).await;
        partner
            .decide_video(admin, id, VideoDecision::Retry, &[], "Gambar terlalu gelap")
            .await
            .unwrap();
        if is_second {
            app.refused(Method::POST, start, agreed.clone(), "Bisa rekam ulang")
                .await;
        }
        run(
            &phone,
            "UPDATE partner.skill_videos SET submitted_at = NOW() - INTERVAL '100 days' WHERE id = $1",
            id,
        )
        .await;
    }
    let mine = app.mitra_id().await;
    let expired = list_expired_videos(&phone.pool, 1000).await.unwrap();
    let videos: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM partner.skill_videos WHERE mitra_id = $1")
            .bind(mine)
            .fetch_all(&phone.pool)
            .await
            .unwrap();
    for id in &videos {
        assert!(expired.iter().any(|(video, _)| video == id));
        mark_video_purged(&phone.pool, *id).await.unwrap();
    }
    let expired = list_expired_videos(&phone.pool, 1000).await.unwrap();
    assert!(!expired.iter().any(|(video, _)| videos.contains(video)));

    // Jasa berkendara dan jasa klinik punya syarat sendiri.
    let sewage = "/mitra/qualification/sedot_wc/video-session";
    app.refused(Method::POST, sewage, agreed.clone(), "STNK")
        .await;
    let clinic = "/mitra/qualification/home_lab/video-session";
    app.refused(Method::POST, clinic, agreed, "klinik").await;
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn bad_first_rating_pauses_the_service_until_admin_lifts_it() {
    let phone = Phone::new().await;
    let other = phone.other();
    let customer_id = other.login("customer").await.account_id;
    let (session, mitra_id) = partner_with_bank(&phone, "16.73.01").await;
    let app = App {
        session,
        phone: &phone,
    };
    run(
        &phone,
        "INSERT INTO partner.mitra_services (mitra_id, service_code, created_at)
         SELECT $1, UNNEST(ARRAY['cuci', 'freon']), NOW() - INTERVAL '1 day'",
        mitra_id,
    )
    .await;
    rate(&app, customer_id, 1).await;

    let quality = app.get("/mitra/quality").await;
    assert_eq!(quality["level"], "baru");
    let sanction = &quality["services"][0];
    assert_eq!(sanction["service"], "cuci");
    assert_eq!(sanction["status"], "PAUSED");
    assert_eq!(sanction["menuId"], "servis_ac");
    assert_eq!(sanction["needsVideo"], false);
    let skill = app.get("/mitra/qualification/servis_ac").await;
    assert_eq!(skill["heldServices"], json!(["cuci"]));
    let only_cuci = json!({ "targetService": "cuci", "pledgeAccepted": true });
    let start = "/mitra/qualification/servis_ac/video-session";
    app.refused(Method::POST, start, only_cuci, "dijeda").await;
    assert!(!is_offered(&phone, mitra_id, "cuci").await);
    assert!(is_offered(&phone, mitra_id, "freon").await);

    let appeal = json!({ "service": "cuci", "note": "Unitnya sudah bocor sebelum saya datang." });
    let path = "/mitra/quality/appeal";
    app.ok(Method::POST, path, appeal.clone()).await;
    app.refused(Method::POST, path, appeal, "1 kali").await;
    let reviews = list_sanction_reviews(&phone.pool).await.unwrap();
    assert!(reviews.iter().any(|r| r.mitra_id == mitra_id));
    decide_sanction(
        &phone.pool,
        Uuid::new_v4(),
        mitra_id,
        "cuci",
        SanctionDecision::Lift,
        "Foto awal membuktikan",
    )
    .await
    .unwrap();
    assert_eq!(app.get("/mitra/quality").await["services"], json!([]));
    assert!(is_offered(&phone, mitra_id, "cuci").await);

    // Jasa yang dikeluarkan tidak bisa dibuka lagi dengan video.
    decide_sanction(
        &phone.pool,
        Uuid::new_v4(),
        mitra_id,
        "cuci",
        SanctionDecision::Remove,
        "Terbukti menipu",
    )
    .await
    .unwrap();
    let skill = app.get("/mitra/qualification/servis_ac").await;
    assert_eq!(skill["unlockedServices"], json!(["freon"]));
    let work = app.get("/mitra/work").await;
    assert!(
        !work["allowedServices"]
            .as_array()
            .unwrap()
            .contains(&json!("cuci"))
    );
}

async fn is_offered(phone: &Phone, mitra_id: Uuid, service: &str) -> bool {
    let district: String =
        sqlx::query_scalar("SELECT district_code FROM partner.mitras WHERE id = $1")
            .bind(mitra_id)
            .fetch_one(&phone.pool)
            .await
            .unwrap();
    let need = PartnerNeed {
        category: "ac",
        service,
        variant: "SPLIT_WALL_0_5PK",
        district_code: &district,
        location: None,
        gender: None,
        customer_id: Uuid::new_v4(),
    };
    let pool = list_capable_partners(&phone.pool, &need).await.unwrap();
    pool.iter().any(|m| m.id == mitra_id)
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn low_score_requires_the_short_lesson_again() {
    let phone = Phone::new().await;
    let other = phone.other();
    let customer_id = other.login("customer").await.account_id;
    let (session, mitra_id) = partner_with_bank(&phone, "16.71.01").await;
    let app = App {
        session,
        phone: &phone,
    };
    for _ in 0..4 {
        rate(&app, customer_id, 2).await;
    }
    run(
        &phone,
        "UPDATE orders_dispatch.orders SET customer_check_json = '{\"problems\": [\"Kotor\"]}',
             arrived_at = NOW() + INTERVAL '3 days' WHERE mitra_id = $1",
        mitra_id,
    )
    .await;
    let quality = app.get("/mitra/quality").await;
    // 25 (hasil) + 15 (telat) + 20 (rating)
    assert_eq!(quality["score"], 40);
    assert_eq!(quality["retrain"]["required"], true);
    run(
        &phone,
        "UPDATE partner.mitras SET terms_version = '2027-01-05' WHERE id = $1",
        mitra_id,
    )
    .await;
    let online = json!({ "online": true });
    app.refused(Method::POST, "/mitra/online", online, "materi")
        .await;

    let questions = quality["retrain"]["questions"].as_array().unwrap();
    let path = "/mitra/quality/retrain";
    app.refused(Method::POST, path, json!({ "answers": [] }), "belum tepat")
        .await;
    let material = &partner::skill_catalog::skill_catalog().unwrap().retrain;
    assert_eq!(questions.len(), material.questions.len());
    let answers: Vec<Value> = material
        .questions
        .iter()
        .map(|q| json!({ "questionId": q.id, "optionId": q.answer }))
        .collect();
    let quality = app
        .ok(Method::POST, path, json!({ "answers": answers }))
        .await;
    assert_eq!(quality["retrain"]["required"], false);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn ignoring_offers_pauses_them_and_appeal_restores() {
    let phone = Phone::new().await;
    let app = App {
        session: open_partner(&phone, "16.72.01").await,
        phone: &phone,
    };
    let mitra_id = app.mitra_id().await;
    let customer_id = phone.other().login("customer").await.account_id;
    for _ in 0..4 {
        paid_job(&phone, mitra_id, customer_id, 0).await;
    }
    run(
        &phone,
        "INSERT INTO orders_dispatch.order_offers (order_id, mitra_id, status, expires_at)
         SELECT id, mitra_id, 'PENDING', NOW() - INTERVAL '1 minute'
         FROM orders_dispatch.orders WHERE mitra_id = $1",
        mitra_id,
    )
    .await;
    orders_dispatch::sweep_searching_orders(&phone.pool)
        .await
        .unwrap();

    let status = app.get("/mitra/penalties").await;
    assert_eq!(status["inCooldown"], true);
    assert_eq!(status["level"], 1);
    assert!(!is_offered(&phone, mitra_id, "cuci").await);
    let penalty: Uuid = status["latestPenalty"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let path = format!("/mitra/penalties/{penalty}/appeal");
    app.refused(Method::POST, &path, json!({ "note": "salah" }), "10–500")
        .await;
    let note = json!({ "note": "HP saya rusak dan sedang diservis." });
    let stranger_phone = phone.stranger();
    let stranger = App {
        session: stranger_phone.login("mitra").await,
        phone: &stranger_phone,
    };
    stranger
        .refused(Method::POST, &path, note.clone(), "tidak ditemukan")
        .await;
    let status = app.ok(Method::POST, &path, note.clone()).await;
    assert_eq!(status["latestPenalty"]["canAppeal"], false);
    app.refused(Method::POST, &path, note, "sudah diajukan")
        .await;

    let reviews = list_penalty_reviews(&phone.pool).await.unwrap();
    assert!(reviews.iter().any(|p| p.id == penalty));
    decide_penalty(&phone.pool, Uuid::new_v4(), penalty, true, "Bukti diterima")
        .await
        .unwrap();
    let status = app.get("/mitra/penalties").await;
    assert_eq!(status["inCooldown"], false);
    assert_eq!(status["consecutiveMissedOffers"], 0);
    assert!(is_offered(&phone, mitra_id, "cuci").await);
}
