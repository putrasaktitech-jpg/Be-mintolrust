#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use adapters::SIMULATOR_CLIENT_ID;
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use chrono::Utc;
use serde_json::json;
use sqlx::PgPool;
use support::{
    build_app, call_json, finance_token, seed_mitra_with_bank, seed_order_awaiting_payment,
    send_webhook, simulator, today_wib,
};
use tokio::sync::Barrier;
use tower::ServiceExt;
use uuid::Uuid;

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn doku_webhook_3x_parallel_idempotent_append_only_tip_payout_and_reconcile(pool: PgPool) {
    let (app, _, jwt) = build_app(&pool, Arc::new(simulator()));
    let (mitra_acc, mitra_id) = seed_mitra_with_bank(&pool, false).await;
    let (mitra_cd_acc, mitra_cd_id) = seed_mitra_with_bank(&pool, true).await;

    let (order_id, _cust_id, cust_tok, locked_total_rp) =
        seed_order_awaiting_payment(&app, &pool, &jwt, mitra_acc, mitra_id).await;

    // Seed juga order untuk mitra cooldown agar saldo > 50k dan bisa diuji penahanan 24 jam
    let (order_cd_id, _, cust_cd_tok, locked_cd_rp) =
        seed_order_awaiting_payment(&app, &pool, &jwt, mitra_cd_acc, mitra_cd_id).await;

    // 1. Checkout QRIS default
    let (st_pay, inv) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_id}/pay"),
        Some(&cust_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_pay, StatusCode::CREATED);
    assert_eq!(inv["method"], "QRIS");
    let external_ref = inv["external_ref"].as_str().unwrap().to_owned();
    let inv_id = Uuid::parse_str(inv["id"].as_str().unwrap()).unwrap();

    // 2. Signature palsu wajib ditolak 401 Unauthorized
    let bad_wh = Request::builder()
        .method(Method::POST)
        .uri("/v1/webhooks/doku")
        .header("content-type", "application/json")
        .header("Client-Id", SIMULATOR_CLIENT_ID)
        .header("Request-Id", "req-palsu")
        .header(
            "Request-Timestamp",
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        )
        .header("Signature", "HMACSHA256=dGFtcGVyZWQ=")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "order": { "invoice_number": external_ref, "amount": locked_total_rp },
                "transaction": { "status": "SUCCESS" }
            }))
            .unwrap(),
        ))
        .unwrap();
    let bad_res = app.clone().oneshot(bad_wh).await.unwrap();
    assert_eq!(bad_res.status(), StatusCode::UNAUTHORIZED);

    // 3. Luncurkan 3x webhook duplikat secara PARALEL tepat di Barrier
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::with_capacity(3);
    for _ in 0..3 {
        let app_c = app.clone();
        let b = Arc::clone(&barrier);
        let reference = external_ref.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            send_webhook(&app_c, &reference, locked_total_rp, "SUCCESS").await
        }));
    }

    let mut fresh_count = 0_usize;
    for h in handles {
        let (st, res) = h.await.unwrap();
        assert_eq!(st, StatusCode::OK);
        if res["already_processed"] == false {
            fresh_count += 1;
        }
    }
    assert_eq!(fresh_count, 1, "Tepat 1 webhook memproses mutasi ledger");

    let journal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ledger_payments.ledger_journals WHERE reference_id = $1",
    )
    .bind(inv_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(journal_count, 1);

    // Pastikan trigger append-only memblokir UPDATE / DELETE di ledger_entries
    let entry_id: Uuid =
        sqlx::query_scalar("SELECT id FROM ledger_payments.ledger_entries LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    let mutate_res =
        sqlx::query("UPDATE ledger_payments.ledger_entries SET debit_rp = 999 WHERE id = $1")
            .bind(entry_id)
            .execute(&pool)
            .await;
    assert!(
        mutate_res.is_err(),
        "Trigger DB wajib memblokir UPDATE pada ledger_entries"
    );

    // 4. Tip Rp25.000 sukarela 100% masuk dompet mitra
    let (st_tip, tip_inv) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_id}/tip"),
        Some(&cust_tok),
        Some(json!({ "amount_rp": 25_000 })),
    )
    .await;
    assert_eq!(st_tip, StatusCode::CREATED);
    let (st_tip_wh, _) = send_webhook(
        &app,
        tip_inv["external_ref"].as_str().unwrap(),
        25_000,
        "SUCCESS",
    )
    .await;
    assert_eq!(st_tip_wh, StatusCode::OK);

    // Bayar juga order milik mitra cooldown
    let (st_p_cd, inv_cd) = call_json(
        &app,
        Method::POST,
        &format!("/v1/customer/orders/{order_cd_id}/pay"),
        Some(&cust_cd_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_p_cd, StatusCode::CREATED);
    let (st_wh_cd, _) = send_webhook(
        &app,
        inv_cd["external_ref"].as_str().unwrap(),
        locked_cd_rp,
        "SUCCESS",
    )
    .await;
    assert_eq!(st_wh_cd, StatusCode::OK);

    // Cek wallet mitra sehat: 92.000 (share cuci ac 100k) + 25.000 (tip) = 117.000
    let mitra_tok = jwt.sign_access_token(mitra_acc, "MITRA", "mitra").unwrap();
    let (st_w, wallet) = call_json(
        &app,
        Method::GET,
        "/v1/mitra/wallet",
        Some(&mitra_tok),
        None,
    )
    .await;
    assert_eq!(st_w, StatusCode::OK);
    assert_eq!(wallet["available_balance_rp"], 117_000);
    assert_eq!(wallet["payout_cooldown_active"], false);

    // 5. Batch payout BI-Fast oleh Admin: mitra_cd wajib di-skip karena cooldown 24 jam!
    let admin_tok = finance_token(&jwt);
    let today = today_wib();
    let (st_batch, batch) = call_json(
        &app,
        Method::POST,
        "/v1/admin/payout-batches",
        Some(&admin_tok),
        Some(json!({
            "period_start": today,
            "period_end": today,
            "min_payout_rp": 50_000
        })),
    )
    .await;
    assert_eq!(st_batch, StatusCode::CREATED);
    let batch_id = batch["id"].as_str().unwrap();
    let items = batch["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|it| it["mitra_id"] == mitra_id.to_string())
    );
    assert!(
        !items
            .iter()
            .any(|it| it["mitra_id"] == mitra_cd_id.to_string())
    );

    let (st_proc, proc_res) = call_json(
        &app,
        Method::POST,
        &format!("/v1/admin/payout-batches/{batch_id}/process"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_proc, StatusCode::OK);
    assert_eq!(proc_res["status"], "COMPLETED");

    // Saldo mitra sehat berkurang jadi Rp0 setelah payout
    let (st_w2, wallet2) = call_json(
        &app,
        Method::GET,
        "/v1/mitra/wallet",
        Some(&mitra_tok),
        None,
    )
    .await;
    assert_eq!(st_w2, StatusCode::OK);
    assert_eq!(wallet2["available_balance_rp"], 0);

    // 6. Rekonsiliasi harian wajib sehat (`unbalanced_journals == 0` dan `clearing_discrepancy_rp == 0`)
    let (st_rec, rec) = call_json(
        &app,
        Method::GET,
        "/v1/admin/reconciliation",
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_rec, StatusCode::OK);
    assert_eq!(rec["unbalanced_journals"], 0);
    assert_eq!(rec["clearing_discrepancy_rp"], 0);
    assert_eq!(rec["healthy"], true);
}
