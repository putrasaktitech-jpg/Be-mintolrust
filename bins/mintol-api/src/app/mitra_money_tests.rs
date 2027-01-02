use axum::http::{Method, StatusCode};
use ledger_payments::{
    LedgerPosting, ledger::mitra_payable_code, post_balanced_journal_tx, repo as ledger_repo,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{order_tests::open_partner, tests::Phone};

pub(super) const PIN: &str = "738201";

/// Pekerjaan lunas dengan upah 92.000 dan tip, masing-masing dari pelanggan yang disebut.
pub(super) async fn paid_job(phone: &Phone, mitra_id: Uuid, customer_id: Uuid, tip: i64) {
    sqlx::query(
        "INSERT INTO orders_dispatch.orders (
             code, customer_id, mitra_id, service_code, price_per_unit_rp, status, subtotal_rp,
             app_fee_rp, partner_commission_rp, locked_total_rp, mitra_share_rp, start_code_4digit,
             district_code, visit_date, visit_slot, search_expires_at, contact_name, assigned_at,
             paid_at, tip_rp, tip_paid_at)
         VALUES ($1, $2, $3, 'cuci', 100000, 'COMPLETED', 100000, 5000, 8000, 105000, 92000,
                 '1234', '19.71.01', CURRENT_DATE, 'PAGI', NOW(), 'Bu Wati', NOW(), NOW(), $4, NOW())",
    )
    .bind(format!("T{}", &Uuid::new_v4().simple().to_string()[..10]))
    .bind(customer_id)
    .bind(mitra_id)
    .bind(tip)
    .execute(&phone.pool)
    .await
    .unwrap();
    let entry = |code: String, owner_id, account_type: &str, debit_rp, credit_rp| LedgerPosting {
        account_code: code,
        owner_id,
        account_type: account_type.to_owned(),
        debit_rp,
        credit_rp,
    };
    let amount = 92_000 + tip;
    let id = Uuid::new_v4();
    let mut tx = phone.pool.begin().await.unwrap();
    post_balanced_journal_tx(
        &mut tx,
        &format!("test:{id}"),
        "TEST",
        id,
        "Upah untuk tes",
        &[
            entry(
                "EXPENSE:SAFETY_COMPENSATION".to_owned(),
                None,
                "EXPENSE",
                amount,
                0,
            ),
            entry(
                mitra_payable_code(mitra_id),
                Some(mitra_id),
                "LIABILITY",
                0,
                amount,
            ),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

pub(super) async fn partner_with_bank(
    phone: &Phone,
    district: &str,
) -> (super::tests::Session, Uuid) {
    let session = open_partner(phone, district).await;
    let mitra_id: Uuid = sqlx::query_scalar(
        "INSERT INTO partner.mitra_bank_accounts (
             mitra_id, bank_code, account_number, holder_name, status, payout_cooldown_until)
         SELECT id, 'ID_BCA', '1234567890', name, 'VERIFIED', NOW()
         FROM partner.mitras WHERE account_id = $1
         RETURNING mitra_id",
    )
    .bind(session.account_id)
    .fetch_one(&phone.pool)
    .await
    .unwrap();
    let pin = json!({ "pin": PIN });
    let (status, body) = phone
        .call(Method::POST, "/pin", Some(&session.access), pin)
        .await;
    assert!(status.is_success(), "{body}");
    (session, mitra_id)
}

async fn get(phone: &Phone, path: &str, access: &str) -> Value {
    let (status, body) = phone
        .call(Method::GET, path, Some(access), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn partner_sees_earnings_and_withdraws_them_with_a_pin() {
    let phone = Phone::new().await;
    let (session, mitra_id) = partner_with_bank(&phone.other(), "19.71.01").await;
    let access = session.access.as_str();

    let empty = get(&phone, "/mitra/summary", access).await;
    assert_eq!(empty["todayEarnings"], 0);
    assert_eq!(empty["acceptanceRate"], Value::Null);
    assert_eq!(empty["weeklyQuest"]["achieved"], false);

    let friend = Uuid::new_v4();
    paid_job(&phone, mitra_id, friend, 10_000).await;
    paid_job(&phone, mitra_id, friend, 0).await;
    let summary = get(&phone, "/mitra/summary", access).await;
    assert_eq!(summary["todayEarnings"], 194_000);
    assert_eq!(summary["todayCompleted"], 2);
    assert_eq!(summary["completionRate"], 1.0);
    let wallet = get(&phone, "/mitra/wallet", access).await;
    assert_eq!(wallet["balance"], 194_000);
    assert_eq!(
        (&wallet["payoutFee"], &wallet["appCutPercent"]),
        (&json!(2_500), &json!(8))
    );
    assert_eq!(wallet["week"]["total"], 194_000);
    assert_eq!(wallet["week"]["days"].as_array().unwrap().len(), 7);
    assert_eq!(wallet["history"][1]["amount"], 102_000);

    let ask = |pin: &'static str, amount: i64| {
        let phone = &phone;
        async move {
            phone
                .call_with_pin("/mitra/payouts", access, pin, json!({ "amount": amount }))
                .await
        }
    };
    let (status, refused) = ask("", 60_000).await;
    assert_eq!(
        (status, &refused["code"]),
        (StatusCode::FORBIDDEN, &json!("PIN_REQUIRED"))
    );
    let (_, refused) = ask("111222", 60_000).await;
    assert_eq!(refused["code"], "PIN_WRONG");
    assert_eq!(ask(PIN, 49_999).await.0, StatusCode::BAD_REQUEST);
    let (status, refused) = ask(PIN, 194_001).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["message"], "Saldo tersedia Rp194.000.");

    let (status, paid) = ask(PIN, 60_000).await;
    assert_eq!(status, StatusCode::CREATED, "{paid}");
    assert_eq!(
        (&paid["status"], &paid["channelName"]),
        (&json!("PAID"), &json!("BCA"))
    );
    assert_eq!(
        (&paid["fee"], &paid["netAmount"]),
        (&json!(2_500), &json!(57_500))
    );
    assert!(
        !paid["accountNumber"]
            .as_str()
            .unwrap()
            .contains("1234567890")
    );
    let wallet = get(&phone, "/mitra/wallet", access).await;
    assert_eq!(
        (&wallet["balance"], &wallet["paidOut"]),
        (&json!(134_000), &json!(60_000))
    );
    // Potongan mitra tercatat sebagai pendapatan, dan hanya uang bersih yang keluar.
    let lines: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT a.code, e.debit_rp, e.credit_rp FROM ledger_payments.ledger_entries e
         JOIN ledger_payments.ledger_accounts a ON a.id = e.ledger_account_id
         JOIN ledger_payments.ledger_journals j ON j.id = e.journal_id
         WHERE j.reference_id = $1::uuid",
    )
    .bind(paid["id"].as_str().unwrap())
    .fetch_all(&phone.pool)
    .await
    .unwrap();
    assert!(lines.contains(&("REVENUE:PAYOUT_FEE".to_owned(), 0, 2_500)));
    assert!(lines.contains(&("ASSET:BANK_DISBURSEMENT".to_owned(), 0, 57_500)));

    // Lima pekerjaan dari tiga pelanggan berbeda membebaskan biaya tarik tiga kali.
    for _ in 0..3 {
        paid_job(&phone, mitra_id, Uuid::new_v4(), 0).await;
    }
    let quest = get(&phone, "/mitra/summary", access).await["weeklyQuest"].clone();
    assert_eq!(
        (&quest["achieved"], &quest["freePayoutsRemaining"]),
        (&json!(true), &json!(3))
    );
    assert_eq!(quest["rewardLabel"], "Bebas biaya tarik Rp2.500 (3×)");
    let (_, free) = ask(PIN, 50_000).await;
    assert_eq!(
        (&free["fee"], &free["freeByQuest"]),
        (&json!(0), &json!(true))
    );
    let wallet = get(&phone, "/mitra/wallet", access).await;
    assert_eq!(
        (&wallet["freePayoutsRemaining"], &wallet["payoutFee"]),
        (&json!(2), &json!(0))
    );
}

#[tokio::test]
#[ignore = "Memerlukan PostgreSQL dan Redis Docker lokal aktif"]
async fn waiting_payout_blocks_another_and_only_its_owner_can_cancel() {
    let phone = Phone::new().await;
    let (session, mitra_id) = partner_with_bank(&phone.other(), "19.01.01").await;
    let access = session.access.as_str();
    paid_job(&phone, mitra_id, Uuid::new_v4(), 0).await;
    // Permintaan yang belum sempat dikirim, mis. karena bank sedang terganggu.
    let mut tx = phone.pool.begin().await.unwrap();
    let item = ledger_repo::insert_requested_payout_tx(
        &mut tx,
        chrono::Utc::now().date_naive(),
        &ledger_repo::NewPayoutItem {
            mitra_id,
            amount_rp: 50_000,
            bank_code: "ID_BCA".to_owned(),
            account_number_masked: "******7890".to_owned(),
        },
        2_500,
        false,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let wallet = get(&phone, "/mitra/wallet", access).await;
    assert_eq!(
        (&wallet["balance"], &wallet["pendingPayout"]),
        (&json!(42_000), &json!(50_000))
    );
    let again = json!({ "amount": 50_000 });
    let (status, refused) = phone
        .call_with_pin("/mitra/payouts", access, PIN, again)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");

    let cancel = format!("/mitra/payouts/{}/cancel", item.id);
    let (stranger, _) = partner_with_bank(&phone.stranger(), "19.02.01").await;
    let (status, _) = phone
        .call(Method::POST, &cancel, Some(&stranger.access), Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        get(&phone, "/mitra/payouts", &stranger.access).await,
        json!([])
    );

    let (status, cancelled) = phone
        .call(Method::POST, &cancel, Some(access), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "REJECTED");
    assert_eq!(cancelled["adminNote"], "Dibatalkan oleh partner");
    let (status, _) = phone
        .call(Method::POST, &cancel, Some(access), Value::Null)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        get(&phone, "/mitra/wallet", access).await["balance"],
        92_000
    );
}
