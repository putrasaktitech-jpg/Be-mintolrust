use axum::http::Method;
use chrono::{Duration, Utc};
use ledger_payments::finance_admin::CompensateDamageRequest;
use orders_dispatch::{
    damage::{held_wages, list_damage_reviews, reject_damage, sweep_damage},
    warranty::{list_claim_reviews, settle_claim, sweep_claims},
};
use partner::offer_penalties::{decide_penalty, list_penalty_reviews};
use serde_json::{Value, json};
use trust_ops::support::{list_queue, reply};
use uuid::Uuid;

use super::{
    mitra_account_tests::App,
    mitra_job_tests::sql,
    mitra_money_tests::{paid_job, partner_with_bank},
    tests::Phone,
};

const NOTE: &str = "Foto dan keterangannya sudah diperiksa.";

struct Story<'a> {
    customer: App<'a>,
    partner: App<'a>,
    mitra_id: Uuid,
    order_id: String,
}

/// Satu pesanan yang baru lunas dan masih bergaransi.
async fn finished_job<'a>(phone: &'a Phone, other: &'a Phone, district: &str) -> Story<'a> {
    let (session, mitra_id) = partner_with_bank(other, district).await;
    let customer = App {
        session: phone.login("customer").await,
        phone,
    };
    paid_job(phone, mitra_id, customer.session.account_id, 0).await;
    let order_id: Uuid =
        sqlx::query_scalar("SELECT id FROM orders_dispatch.orders WHERE mitra_id = $1")
            .bind(mitra_id)
            .fetch_one(&phone.pool)
            .await
            .unwrap();
    let order_id = order_id.to_string();
    let covered = "UPDATE orders_dispatch.orders
                   SET warranty_until = NOW() + INTERVAL '30 days' WHERE id = $1::uuid";
    sql(phone, covered, &order_id).await;
    Story {
        customer,
        partner: App {
            session,
            phone: other,
        },
        mitra_id,
        order_id,
    }
}

async fn stranger(phone: &Phone) -> App<'_> {
    App {
        session: phone.login("customer").await,
        phone,
    }
}

fn id_of(body: &Value) -> Uuid {
    body["id"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn warranty_claim_goes_from_report_to_confirmation() {
    let (phone, other, third) = (Phone::new().await, Phone::new().await, Phone::new().await);
    let s = finished_job(&phone, &other, "13.71.01").await;
    let (post, path) = (
        Method::POST,
        format!("/customer/orders/{}/warranty", s.order_id),
    );
    let mut body = json!({
        "description": "AC menetes lagi sejak kemarin", "preferredSlots": ["PAGI", "PAGI"],
        "photoUploadIds": [s.customer.upload("WARRANTY").await]
    });
    let outsider = stranger(&third).await;
    outsider
        .refused(post.clone(), &path, body.clone(), "tidak ditemukan")
        .await;
    // Foto milik akun lain tidak bisa dilampirkan.
    let own_photos = body["photoUploadIds"].clone();
    body["photoUploadIds"] = json!([outsider.upload("WARRANTY").await]);
    s.customer
        .refused(post.clone(), &path, body.clone(), "Foto tidak ditemukan")
        .await;
    body["photoUploadIds"] = own_photos;
    let claim = s.customer.ok(post.clone(), &path, body.clone()).await;
    assert_eq!(claim["status"], "OPEN");
    assert_eq!(claim["preferredSlots"], json!(["PAGI"]));
    s.customer
        .refused(post.clone(), &path, body, "masih diproses")
        .await;
    let id = id_of(&claim);

    let listed = s.partner.get("/mitra/warranty").await;
    assert_eq!(listed[0]["photos"].as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["order"]["contactName"], "Bu Wati");
    assert!(listed[0]["order"]["customerPhone"].is_string());

    let on_partner = |action: &str| format!("/mitra/warranty/{id}/{action}");
    let on_customer = |action: &str| format!("/customer/warranty/{id}/{action}");
    let done = json!({
        "note": "Pipa buangan diganti",
        "photoUploadIds": [s.partner.upload("WARRANTY").await]
    });
    s.partner
        .refused(
            post.clone(),
            &on_partner("resolve"),
            done.clone(),
            "Jadwalkan",
        )
        .await;
    let today = (Utc::now() + Duration::hours(7)).date_naive();
    let visit = |days: i64| json!({ "date": today + Duration::days(days), "slot": "MALAM" });
    s.partner
        .refused(
            post.clone(),
            &on_partner("schedule"),
            visit(9),
            "7 hari ke depan",
        )
        .await;
    let planned = s
        .partner
        .ok(post.clone(), &on_partner("schedule"), visit(2))
        .await;
    assert_eq!(planned["status"], "SCHEDULED");
    s.partner
        .refused(
            post.clone(),
            &on_partner("resolve"),
            done.clone(),
            "hari kunjungan",
        )
        .await;
    s.customer
        .refused(
            post.clone(),
            &on_customer("confirm"),
            json!({}),
            "belum ditandai",
        )
        .await;
    let arrived = "UPDATE orders_dispatch.warranty_claims SET visit_date = visit_date - 2
                   WHERE id = $1::uuid";
    sql(&phone, arrived, &id.to_string()).await;
    let resolved = s
        .partner
        .ok(post.clone(), &on_partner("resolve"), done)
        .await;
    assert_eq!(resolved["awaitingConfirmation"], true);
    outsider
        .refused(
            post.clone(),
            &on_customer("confirm"),
            json!({}),
            "tidak ditemukan",
        )
        .await;
    let confirmed = s
        .customer
        .ok(post.clone(), &on_customer("confirm"), json!({}))
        .await;
    assert!(confirmed["customerConfirmedAt"].is_string());

    // Masih bermasalah: tim Mintol yang memutuskan.
    let reason = json!({ "reason": "Masih menetes" });
    outsider
        .refused(
            post.clone(),
            &on_customer("escalate"),
            reason.clone(),
            "tidak ditemukan",
        )
        .await;
    let escalated = s.customer.ok(post, &on_customer("escalate"), reason).await;
    assert_eq!(escalated["escalationReason"], "Pelanggan: Masih menetes");
    let queue = list_claim_reviews(&phone.pool).await.unwrap();
    assert!(queue.iter().any(|c| c.id == id));
    settle_claim(&phone.pool, Uuid::new_v4(), id, NOTE)
        .await
        .unwrap();
    let order = s
        .customer
        .get(&format!("/customer/orders/{}", s.order_id))
        .await;
    assert_eq!(order["warranty"]["claim"]["status"], "RESOLVED");
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn silence_moves_claims_and_reports_forward() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let s = finished_job(&phone, &other, "14.71.01").await;
    let (claims, reports) = (
        format!("/customer/orders/{}/warranty", s.order_id),
        format!("/customer/orders/{}/damage", s.order_id),
    );
    let words = "Lantai kamar tergores saat unit dipindah";
    let claim = json!({ "description": words });
    let claim = s.customer.ok(Method::POST, &claims, claim).await;
    let report = json!({
        "description": words, "photoUploadIds": [s.customer.upload("DAMAGE").await]
    });
    let report = s.customer.ok(Method::POST, &reports, report).await;
    for (table, id) in [
        ("warranty_claims", id_of(&claim)),
        ("damage_reports", id_of(&report)),
    ] {
        let late = format!(
            "UPDATE orders_dispatch.{table} SET created_at = NOW() - INTERVAL '49 hours'
             WHERE id = $1::uuid"
        );
        sql(&phone, &late, &id.to_string()).await;
    }
    // Penyapu lain boleh mendahului; yang dinilai hasil akhirnya.
    sweep_claims(&phone.pool).await.unwrap();
    sweep_damage(&phone.pool).await.unwrap();
    let order = s
        .customer
        .get(&format!("/customer/orders/{}", s.order_id))
        .await;
    assert_eq!(order["warranty"]["claim"]["status"], "ESCALATED");
    assert_eq!(order["damage"]["status"], "ESCALATED");
    assert_eq!(order["damage"]["escalatedBy"], "timeout");
    let tickets = s.customer.get("/support").await;
    assert!(
        tickets[0]["message"]
            .as_str()
            .unwrap()
            .contains("tidak menanggapi")
    );
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn damage_report_holds_wages_until_decided() {
    let (phone, other, third) = (Phone::new().await, Phone::new().await, Phone::new().await);
    let s = finished_job(&phone, &other, "15.71.01").await;
    let serves = "INSERT INTO partner.mitra_services (mitra_id, service_code)
                  VALUES ($1::uuid, 'cuci') ON CONFLICT DO NOTHING";
    sql(&phone, serves, &s.mitra_id.to_string()).await;
    let post = Method::POST;
    let path = format!("/customer/orders/{}/damage", s.order_id);
    let empty = json!({ "description": "Vas bunga pecah kena tangga", "photoUploadIds": [] });
    s.customer
        .refused(post.clone(), &path, empty, "foto kerusakan")
        .await;
    let body = json!({
        "description": "Vas bunga pecah kena tangga",
        "photoUploadIds": [s.customer.upload("DAMAGE").await]
    });
    let outsider = stranger(&third).await;
    outsider
        .refused(post.clone(), &path, body.clone(), "tidak ditemukan")
        .await;
    let report = s.customer.ok(post.clone(), &path, body).await;
    let id = id_of(&report);
    let paused: String = sqlx::query_scalar(
        "SELECT status FROM partner.mitra_services WHERE mitra_id = $1 AND service_code = 'cuci'",
    )
    .bind(s.mitra_id)
    .fetch_one(&phone.pool)
    .await
    .unwrap();
    assert_eq!(paused, "PAUSED");

    let on_customer = |action: &str| format!("/customer/damage/{id}/{action}");
    s.customer
        .refused(
            post.clone(),
            &on_customer("escalate"),
            json!({}),
            "Tunggu tanggapan",
        )
        .await;
    let answer = json!({ "accept": false, "text": "Vasnya sudah retak sebelumnya" });
    let respond = format!("/mitra/damage/{id}/respond");
    let (_, rival_id) = partner_with_bank(&third, "15.72.01").await;
    assert_ne!(rival_id, s.mitra_id);
    let rival = App {
        session: third.login("mitra").await,
        phone: &third,
    };
    rival
        .refused(post.clone(), &respond, answer.clone(), "tidak ditemukan")
        .await;
    let answered = s.partner.ok(post.clone(), &respond, answer.clone()).await;
    assert_eq!(answered["status"], "DISPUTED");
    s.partner
        .refused(post.clone(), &respond, answer, "sudah ditanggapi")
        .await;
    for action in ["resolve", "escalate"] {
        outsider
            .refused(
                post.clone(),
                &on_customer(action),
                json!({}),
                "tidak ditemukan",
            )
            .await;
    }
    assert_eq!(held_wages(&phone.pool, s.mitra_id).await.unwrap(), 0);
    let note = json!({ "note": "Ada foto sebelum kerja" });
    s.customer
        .ok(post.clone(), &on_customer("escalate"), note)
        .await;
    let wallet = s.partner.get("/mitra/wallet").await;
    assert_eq!(wallet["damageHold"], 92_000);
    assert_eq!(wallet["balance"], 0);
    let queue = list_damage_reviews(&phone.pool).await.unwrap();
    assert!(queue.iter().any(|d| d.id == id));

    let admin = Uuid::new_v4();
    let pay = |amount_rp| CompensateDamageRequest {
        amount_rp,
        note: NOTE.to_owned(),
    };
    let ledger = &phone.api.ledger;
    assert!(
        ledger
            .compensate_damage(admin, id, &pay(1_000_001))
            .await
            .is_err()
    );
    let refund = ledger
        .compensate_damage(admin, id, &pay(250_000))
        .await
        .unwrap();
    assert_eq!(
        (refund.amount_rp, refund.status.as_str()),
        (250_000, "OPEN")
    );
    assert!(
        ledger
            .compensate_damage(admin, id, &pay(250_000))
            .await
            .is_err()
    );
    let wallet = s.partner.get("/mitra/wallet").await;
    assert_eq!(wallet["damageHold"], 0);
    assert_eq!(wallet["balance"], 92_000);
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn unproven_damage_reopens_the_service() {
    let (phone, other) = (Phone::new().await, Phone::new().await);
    let s = finished_job(&phone, &other, "63.71.01").await;
    let mitra = s.mitra_id.to_string();
    let serves = "INSERT INTO partner.mitra_services (mitra_id, service_code)
                  VALUES ($1::uuid, 'cuci') ON CONFLICT DO NOTHING";
    sql(&phone, serves, &mitra).await;
    let body = json!({
        "description": "Cat dinding terkelupas dekat unit",
        "photoUploadIds": [s.customer.upload("DAMAGE").await]
    });
    let path = format!("/customer/orders/{}/damage", s.order_id);
    let id = id_of(&s.customer.ok(Method::POST, &path, body).await);
    assert!(
        reject_damage(&phone.pool, Uuid::new_v4(), id, NOTE)
            .await
            .is_err()
    );
    let escalated =
        "UPDATE orders_dispatch.damage_reports SET status = 'ESCALATED' WHERE id = $1::uuid";
    sql(&phone, escalated, &id.to_string()).await;
    reject_damage(&phone.pool, Uuid::new_v4(), id, NOTE)
        .await
        .unwrap();
    let standing: (String, i32) = sqlx::query_as(
        "SELECT status, quality_level FROM partner.mitra_services
         WHERE mitra_id = $1 AND service_code = 'cuci'",
    )
    .bind(s.mitra_id)
    .fetch_one(&phone.pool)
    .await
    .unwrap();
    assert_eq!(standing, ("ACTIVE".to_owned(), 0));
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn wrong_person_report_stops_the_order_and_the_payouts() {
    let (phone, other, third) = (Phone::new().await, Phone::new().await, Phone::new().await);
    let s = finished_job(&phone, &other, "64.71.01").await;
    let path = format!("/orders/{}/report-impostor", s.order_id);
    let post = Method::POST;
    s.customer
        .refused(post.clone(), &path, json!({}), "sejak mitra tiba")
        .await;
    let working = "UPDATE orders_dispatch.orders SET status = 'IN_PROGRESS', paid_at = NULL,
                   started_at = NOW() - INTERVAL '11 minutes' WHERE id = $1::uuid";
    sql(&phone, working, &s.order_id).await;
    s.customer
        .refused(post.clone(), &path, json!({}), "sudah lewat")
        .await;
    let started = "UPDATE orders_dispatch.orders SET started_at = NOW() WHERE id = $1::uuid";
    sql(&phone, started, &s.order_id).await;
    stranger(&third)
        .await
        .refused(post.clone(), &path, json!({}), "tidak ditemukan")
        .await;
    let note = json!({ "note": "Wajahnya beda" });
    let stopped = s.customer.ok(post.clone(), &path, note).await;
    assert_eq!(stopped["cancelled"], true);
    let order = s
        .customer
        .get(&format!("/customer/orders/{}", s.order_id))
        .await;
    assert_eq!(order["status"], "CANCELLED");
    s.customer
        .refused(post, &path, json!({}), "sejak mitra tiba")
        .await;
    let blocked = partner::can_receive_payout(&phone.pool, s.mitra_id).await;
    assert!(blocked.unwrap_err().to_string().contains("dibekukan"));

    let reviews = list_penalty_reviews(&phone.pool).await.unwrap();
    let review = reviews.iter().find(|p| p.mitra_id == s.mitra_id).unwrap();
    decide_penalty(&phone.pool, Uuid::new_v4(), review.id, true, NOTE)
        .await
        .unwrap();
    partner::can_receive_payout(&phone.pool, s.mitra_id)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn support_thread_waits_for_an_answer_between_messages() {
    let (phone, other, third) = (Phone::new().await, Phone::new().await, Phone::new().await);
    let s = finished_job(&phone, &other, "65.71.01").await;
    let post = Method::POST;
    let outsider = stranger(&third).await;
    let body = json!({
        "category": "KEAMANAN", "message": "Saya merasa tidak aman", "orderId": s.order_id
    });
    outsider
        .refused(post.clone(), "/support", body.clone(), "tidak ditemukan")
        .await;
    let ticket = s.customer.ok(post.clone(), "/support", body.clone()).await;
    assert_eq!(ticket["reply"], Value::Null);
    let id = id_of(&ticket);
    let path = format!("/support/{id}/messages");
    let more = json!({ "message": "Tolong segera" });
    s.customer
        .refused(post.clone(), &path, more.clone(), "masih menunggu")
        .await;
    let queue = list_queue(&phone.pool).await.unwrap();
    assert_eq!(queue[0].category, "KEAMANAN");
    reply(&phone.pool, Uuid::new_v4(), id, "Sedang kami tangani.")
        .await
        .unwrap();
    outsider
        .refused(post.clone(), &path, more.clone(), "tidak ditemukan")
        .await;
    let ticket = s.customer.ok(post.clone(), &path, more).await;
    assert_eq!(ticket["reply"], "Sedang kami tangani.");
    assert_eq!(ticket["resolvedAt"], Value::Null);
    assert_eq!(ticket["thread"].as_array().unwrap().len(), 3);
    assert_eq!(outsider.get("/support").await, json!([]));

    // Mitra hanya bisa melaporkan pekerjaannya sendiri, dan laporannya terpisah.
    let job = s.partner.ok(post.clone(), "/support", body.clone()).await;
    assert_eq!(job["orderId"], s.order_id.as_str());
    assert_eq!(s.partner.get("/support").await.as_array().unwrap().len(), 1);
    for _ in 0..4 {
        s.customer.ok(post.clone(), "/support", body.clone()).await;
    }
    s.customer.refused(post, "/support", body, "").await;
}
