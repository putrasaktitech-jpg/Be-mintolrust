#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Bayar dari DOKU Wallet: sambungan akun, lalu uang yang ditahan, diambil, dan dilepas.
//! Setiap tes memakai database kosong miliknya sendiri.

mod support;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use adapters::{
    CreateWalletAccountInput, CustomerToken, UnbindWalletInput, WalletBinding, WalletError,
    WalletHoldCommand, WalletOp, WalletOpStatus, WalletOtpInput, WalletProvider, WalletResult,
};
use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use chrono::{Duration, Utc};
use identity::JwtKeys;
use ledger_payments::{LedgerService, WalletService, wallet_router};
use serde_json::{Value, json};
use sqlx::PgPool;
use support::{build_app, call_json, finance_token, seed_mitra_with_bank, simulator, today_wib};
use tower::ServiceExt;
use uuid::Uuid;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Answer {
    #[default]
    Normal,
    /// DOKU menjalankan perintahnya, tetapi jawabannya hilang di jalan.
    LostReply,
    /// Perintahnya tidak pernah sampai ke DOKU.
    NeverArrived,
    Refused,
}

/// DOKU tiruan dengan saldo dan tahanan sungguhan, supaya uang yang hilang atau dobel ketahuan.
#[derive(Default)]
struct Bank {
    balance: i64,
    /// Nomor tahanan ke nominal yang masih tertahan.
    holds: HashMap<String, i64>,
    /// Nomor perintah yang benar-benar dijalankan.
    executed: Vec<String>,
    captured: i64,
    tokens: u32,
    valid_token: String,
    link_alive: bool,
    status_down: bool,
    capture: Answer,
    hold: Answer,
}

#[derive(Default)]
struct FakeWallet(Mutex<Bank>);

fn rejected(code: &str) -> WalletError {
    WalletError::Rejected {
        code: code.to_owned(),
        message: "ditolak".to_owned(),
    }
}

impl Bank {
    fn check(&self, token: &str) -> WalletResult<()> {
        if token == self.valid_token {
            Ok(())
        } else {
            Err(rejected("4016301"))
        }
    }

    fn new_token(&mut self) -> CustomerToken {
        self.tokens += 1;
        self.valid_token = format!("token-{}", self.tokens);
        CustomerToken {
            access_token: self.valid_token.clone(),
            refresh_token: None,
            expires_at: Utc::now() + Duration::minutes(15),
        }
    }
}

fn reply<T>(answer: Answer, value: T) -> WalletResult<T> {
    if answer == Answer::LostReply {
        Err(WalletError::Unsure("timeout".to_owned()))
    } else {
        Ok(value)
    }
}

fn before(answer: Answer) -> WalletResult<()> {
    match answer {
        Answer::NeverArrived => Err(WalletError::Unsure("timeout".to_owned())),
        Answer::Refused => Err(rejected("4036505")),
        Answer::Normal | Answer::LostReply => Ok(()),
    }
}

#[async_trait]
impl WalletProvider for FakeWallet {
    async fn create_account(&self, _input: CreateWalletAccountInput) -> WalletResult<String> {
        Ok("REG-1".to_owned())
    }
    async fn verify_otp(&self, input: WalletOtpInput) -> WalletResult<Option<String>> {
        if input.otp != "123456" {
            return Err(rejected("4040015"));
        }
        Ok((input.reference_no == "REG-1").then(|| "https://doku.test/pin".to_owned()))
    }
    async fn bind(
        &self,
        external_ref: &str,
        _doku_account_id: &str,
        _redirect_url: &str,
    ) -> WalletResult<WalletBinding> {
        Ok(WalletBinding {
            link_id: Some("LINK-1".to_owned()),
            consent_url: format!("https://doku.test/setuju/{external_ref}"),
        })
    }
    async fn unbind(&self, _input: UnbindWalletInput) -> WalletResult<String> {
        Ok("UNLINK-1".to_owned())
    }
    async fn token_from_auth_code(&self, auth_code: &str) -> WalletResult<CustomerToken> {
        assert!(
            auth_code.starts_with("kode-"),
            "authCode harus sudah dibuka"
        );
        Ok(self.0.lock().unwrap().new_token())
    }
    async fn token_from_refresh(&self, _refresh_token: &str) -> WalletResult<CustomerToken> {
        Err(rejected("4010000"))
    }
    async fn auth_code_for(&self, _doku_account_id: &str) -> WalletResult<String> {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if self.0.lock().unwrap().link_alive {
            Ok("kode-baru".to_owned())
        } else {
            Err(rejected("4040000"))
        }
    }
    async fn balance(&self, token: &str) -> WalletResult<i64> {
        let bank = self.0.lock().unwrap();
        bank.check(token)?;
        Ok(bank.balance)
    }
    async fn hold(&self, external_ref: &str, amount_rp: i64, token: &str) -> WalletResult<String> {
        let mut bank = self.0.lock().unwrap();
        bank.check(token)?;
        let answer = std::mem::take(&mut bank.hold);
        before(answer)?;
        if bank.balance < amount_rp {
            return Err(rejected("4036314"));
        }
        bank.balance -= amount_rp;
        bank.holds.insert(external_ref.to_owned(), amount_rp);
        bank.executed.push(external_ref.to_owned());
        reply(answer, format!("REF-{external_ref}"))
    }
    async fn capture(&self, input: WalletHoldCommand, token: &str) -> WalletResult<()> {
        let mut bank = self.0.lock().unwrap();
        bank.check(token)?;
        let answer = std::mem::take(&mut bank.capture);
        before(answer)?;
        assert_eq!(input.hold_reference_no, format!("REF-{}", input.hold_ref));
        let held = bank
            .holds
            .remove(&input.hold_ref)
            .ok_or_else(|| rejected("4046501"))?;
        assert!(input.amount_rp <= held);
        bank.captured += input.amount_rp;
        bank.balance += held - input.amount_rp;
        bank.executed.push(input.external_ref);
        reply(answer, ())
    }
    async fn void(&self, input: WalletHoldCommand, token: &str) -> WalletResult<()> {
        let mut bank = self.0.lock().unwrap();
        bank.check(token)?;
        let held = bank
            .holds
            .remove(&input.hold_ref)
            .ok_or_else(|| rejected("4046701"))?;
        bank.balance += held;
        bank.executed.push(input.external_ref);
        Ok(())
    }
    async fn status(&self, external_ref: &str, _op: WalletOp) -> WalletOpStatus {
        let bank = self.0.lock().unwrap();
        if bank.status_down {
            WalletOpStatus::Unknown
        } else if bank.executed.iter().any(|r| r == external_ref) {
            WalletOpStatus::Done {
                reference_no: Some(format!("REF-{external_ref}")),
            }
        } else {
            WalletOpStatus::NotFound
        }
    }
}

struct World {
    app: Router,
    ledger: LedgerService,
    wallet: WalletService,
    bank: Arc<FakeWallet>,
    jwt: JwtKeys,
    pool: PgPool,
    mitra: (Uuid, Uuid),
}

struct Job {
    id: Uuid,
    account: Uuid,
    customer: String,
    mitra: String,
    total: i64,
    start_code: Value,
}

impl World {
    async fn new(pool: PgPool) -> Self {
        let (app, ledger, jwt) = build_app(&pool, Arc::new(simulator()));
        let bank = Arc::new(FakeWallet::default());
        {
            let mut b = bank.0.lock().unwrap();
            b.balance = 500_000;
            b.link_alive = true;
        }
        let wallet = WalletService {
            ledger: ledger.clone(),
            provider: bank.clone(),
            token_secret: "rahasia-uji".to_owned(),
            public_url: "https://api.uji.test".to_owned(),
            app_return_url: "krayo://saldo".to_owned(),
        };
        let app = app.nest(
            "/v1",
            wallet_router(Some(Arc::new(wallet.clone())), jwt.clone()),
        );
        let mitra = seed_mitra_with_bank(&pool, false).await;
        Self {
            app,
            ledger,
            wallet,
            bank,
            jwt,
            pool,
            mitra,
        }
    }

    async fn post(&self, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        call_json(&self.app, Method::POST, uri, Some(token), Some(body)).await
    }

    async fn customer(&self) -> (Uuid, String) {
        let id = Uuid::new_v4();
        let phone = format!("+6281{:09}", id.as_u128() % 900_000_000);
        sqlx::query(
            "INSERT INTO identity.accounts (id, phone_e164, role, name)
             VALUES ($1, $2, 'CUSTOMER', 'Wati Uji')",
        )
        .bind(id)
        .bind(phone)
        .execute(&self.pool)
        .await
        .unwrap();
        let token = self
            .jwt
            .sign_access_token(id, "CUSTOMER", "customer")
            .unwrap();
        (id, token)
    }

    async fn go_back(&self, query: &str) -> String {
        let req = Request::builder()
            .uri(format!("/v1/webhooks/doku/wallet-return?{query}"))
            .body(Body::empty())
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FOUND);
        res.headers()["location"].to_str().unwrap().to_owned()
    }

    /// Pelanggan yang sudah punya akun DOKU menyetujui di halaman DOKU; hasilnya kode konfirmasi.
    async fn consent(&self, token: &str, doku_id: &str) -> String {
        let (status, step) = self
            .post(
                "/v1/customer/doku-wallet/link/start",
                token,
                json!({ "doku_id": doku_id }),
            )
            .await;
        assert_eq!(
            (status, &step["next"]),
            (StatusCode::OK, &json!("WEB")),
            "{step}"
        );
        let link_ref = step["url"]
            .as_str()
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap()
            .to_owned();
        let url = self
            .go_back(&format!(
                "status=SUCCESS&partnerReferenceNo={link_ref}&authCode=kode-1"
            ))
            .await;
        url.strip_prefix("krayo://saldo?status=setuju&code=")
            .expect("harus kembali ke aplikasi dengan kode")
            .to_owned()
    }

    async fn confirm(&self, token: &str, code: &str) -> (StatusCode, Value) {
        self.post(
            "/v1/customer/doku-wallet/link/confirm",
            token,
            json!({ "code": code }),
        )
        .await
    }

    async fn order(&self, visit_date: &str, slot: &str) -> Job {
        let (account, customer) = self.customer().await;
        let code = self
            .consent(
                &customer,
                &format!("9{:09}", account.as_u128() % 900_000_000),
            )
            .await;
        assert_eq!(self.confirm(&customer, &code).await.0, StatusCode::OK);
        let (status, order) = self
            .post(
                "/v1/customer/orders",
                &customer,
                json!({
                    "service_code": "cuci-ac-split", "units": 1,
                    "preferred_mitra_id": self.mitra.1, "district_code": "31.74.07",
                    "lat": -6.2442, "lng": 106.7989,
                    "visit_date": visit_date, "visit_slot": slot
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{order}");
        Job {
            id: Uuid::parse_str(order["id"].as_str().unwrap()).unwrap(),
            account,
            customer,
            mitra: self
                .jwt
                .sign_access_token(self.mitra.0, "MITRA", "mitra")
                .unwrap(),
            total: order["locked_total_rp"].as_i64().unwrap(),
            start_code: order["start_code_4digit"].clone(),
        }
    }

    async fn choose(&self, job: &Job, enabled: bool) -> (StatusCode, Value) {
        self.post(
            &format!("/v1/customer/orders/{}/doku-wallet", job.id),
            &job.customer,
            json!({ "enabled": enabled }),
        )
        .await
    }

    async fn accept(&self, job: &Job) {
        // Tawaran dibuat langsung: mitra baru normalnya hanya boleh memegang satu pesanan.
        let offer: Uuid = sqlx::query_scalar(
            "INSERT INTO orders_dispatch.order_offers (order_id, mitra_id, status, expires_at)
             VALUES ($1, $2, 'PENDING', NOW() + INTERVAL '5 minutes')
             RETURNING id",
        )
        .bind(job.id)
        .bind(self.mitra.1)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        let (status, body) = self
            .post(
                &format!("/v1/mitra/offers/{offer}/accept"),
                &job.mitra,
                json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn advance(&self, job: &Job, body: Value) -> (StatusCode, Value) {
        self.post(
            &format!("/v1/mitra/jobs/{}/advance", job.id),
            &job.mitra,
            body,
        )
        .await
    }

    async fn photo(&self, job: &Job, kind: &str) {
        let (status, _) = self
            .post(
                &format!("/v1/mitra/jobs/{}/photos", job.id),
                &job.mitra,
                json!({ "kind": kind, "slot": "1", "r2_key": "foto.jpg" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    /// Pesanan DOKU Wallet yang uangnya sudah tertahan dan pekerjaannya sudah selesai.
    async fn finished_job(&self) -> Job {
        let job = self.order(&today_wib(), "ASAP").await;
        assert_eq!(self.choose(&job, true).await.0, StatusCode::OK);
        self.accept(&job).await;
        self.sweep().await;
        self.work(&job).await;
        job
    }

    async fn work(&self, job: &Job) {
        for body in [json!({}), json!({ "lat": -6.2442, "lng": 106.7989 })] {
            let (status, body) = self.advance(job, body).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        self.photo(job, "BEFORE").await;
        let start = json!({ "start_code_4digit": job.start_code });
        assert_eq!(self.advance(job, start).await.0, StatusCode::OK);
        self.photo(job, "AFTER").await;
        assert_eq!(self.advance(job, json!({})).await.0, StatusCode::OK);
    }

    async fn sweep(&self) {
        self.wallet.run_sweep().await.unwrap();
    }

    /// Melewati jeda coba-lagi tanpa menunggu sungguhan.
    async fn retry_now(&self) {
        sqlx::query("UPDATE orders_dispatch.orders SET wallet_next_at = NULL")
            .execute(&self.pool)
            .await
            .unwrap();
        self.sweep().await;
    }

    /// Memundurkan jam perintah terakhir, seolah sudah lewat batas tunggu.
    async fn age_open_op(&self) {
        sqlx::query(
            "UPDATE ledger_payments.wallet_holds SET op_at = op_at - INTERVAL '10 minutes'
             WHERE op IS NOT NULL",
        )
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn state(&self, job: &Job) -> (String, String) {
        sqlx::query_as("SELECT status, wallet_status FROM orders_dispatch.orders WHERE id = $1")
            .bind(job.id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn assert_state(&self, job: &Job, status: &str, wallet: &str) {
        assert_eq!(
            self.state(job).await,
            (status.to_owned(), wallet.to_owned())
        );
    }

    fn bank<T>(&self, read: impl FnOnce(&mut Bank) -> T) -> T {
        read(&mut self.bank.0.lock().unwrap())
    }

    async fn assert_books_healthy(&self) {
        let report = self.ledger.run_daily_reconciliation().await.unwrap();
        assert!(report.healthy, "{report:?}");
        assert_eq!(report.paid_invoices_total_rp, self.bank(|b| b.captured));
    }
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn new_account_needs_otp_pin_consent_and_the_same_mintol_account(pool: PgPool) {
    let w = World::new(pool).await;
    let (account, token) = w.customer().await;
    let start = "/v1/customer/doku-wallet/link/start";
    let otp = "/v1/customer/doku-wallet/link/otp";

    assert_eq!(
        w.post(start, &token, json!({})).await.0,
        StatusCode::BAD_REQUEST
    );
    let req = json!({ "email": "wati@contoh.test" });
    assert_eq!(w.post(start, &token, req.clone()).await.1["next"], "OTP");
    assert_eq!(w.post(start, &token, req).await.0, StatusCode::CONFLICT);
    let wrong = w.post(otp, &token, json!({ "otp": "000000" })).await;
    assert_eq!(wrong.0, StatusCode::BAD_REQUEST);
    let (_, step) = w.post(otp, &token, json!({ "otp": "123456" })).await;
    assert_eq!(step["url"], "https://doku.test/pin");

    let link_ref: String =
        sqlx::query_scalar("SELECT ref FROM ledger_payments.wallet_links WHERE account_id = $1")
            .bind(account)
            .fetch_one(&w.pool)
            .await
            .unwrap();
    let base = format!("status=SUCCESS&partnerReferenceNo={link_ref}");
    let consent_page = w.go_back(&format!("{base}&accountId=1234567890")).await;
    assert_eq!(consent_page, format!("https://doku.test/setuju/{link_ref}"));
    let failed = "krayo://saldo?status=gagal";
    assert_eq!(
        w.go_back("status=SUCCESS&partnerReferenceNo=asing").await,
        failed
    );
    assert_eq!(w.go_back(&base.replace("SUCCESS", "FAILED")).await, failed);
    let back = w.go_back(&format!("{base}&authCode=kode-1")).await;
    let code = back.split("code=").nth(1).unwrap();
    // Persetujuan kedua untuk tautan yang sama tidak pernah diterima.
    assert_eq!(w.go_back(&format!("{base}&authCode=kode-2")).await, failed);

    let (_, stranger) = w.customer().await;
    assert_eq!(w.confirm(&stranger, code).await.0, StatusCode::CONFLICT);
    let (status, wallet) = w.confirm(&token, code).await;
    assert_eq!(status, StatusCode::OK, "{wallet}");
    assert_eq!(wallet["linked"], true);
    assert_eq!(wallet["available_balance_rp"], 500_000);

    // DOKU Wallet yang sama tidak bisa dipakai akun Mintol lain.
    let code = w.consent(&stranger, "1234567890").await;
    assert_eq!(w.confirm(&stranger, &code).await.0, StatusCode::CONFLICT);

    let stored: String = sqlx::query_scalar(
        "SELECT to_jsonb(l)::text FROM ledger_payments.wallet_links l WHERE account_id = $1",
    )
    .bind(account)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert!(
        !stored.contains("token-") && !stored.contains("kode-"),
        "{stored}"
    );
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn money_is_held_before_departure_and_taken_once_after_work(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.order(&today_wib(), "ASAP").await;
    assert_eq!(w.choose(&job, true).await.1["wallet_status"], "WAITING");
    w.sweep().await;
    assert_eq!(
        w.bank(|b| b.balance),
        500_000,
        "belum ada mitra, uang tidak dikunci"
    );

    w.accept(&job).await;
    let (status, body) = w.advance(&job, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    w.sweep().await;
    w.assert_state(&job, "ASSIGNED", "HELD").await;
    assert_eq!(w.bank(|b| b.balance), 500_000 - job.total);

    w.work(&job).await;
    w.sweep().await;
    w.sweep().await;
    w.assert_state(&job, "COMPLETED", "DONE").await;
    assert_eq!(w.bank(|b| (b.captured, b.holds.len())), (job.total, 0));
    w.assert_books_healthy().await;
    let (_, wallet) = call_json(
        &w.app,
        Method::GET,
        "/v1/customer/doku-wallet",
        Some(&job.customer),
        None,
    )
    .await;
    assert_eq!(wallet["payments"][0]["amount_rp"], job.total);
    assert_eq!(wallet["held_balance_rp"], 0);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn lost_replies_never_charge_twice(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.order(&today_wib(), "ASAP").await;
    w.choose(&job, true).await;
    w.accept(&job).await;
    w.bank(|b| {
        b.hold = Answer::LostReply;
        b.status_down = true;
    });
    w.sweep().await;
    w.assert_state(&job, "ASSIGNED", "WAITING").await;
    w.retry_now().await;
    assert_eq!(w.bank(|b| b.holds.len()), 1, "tidak ada tahanan kedua");
    w.bank(|b| b.status_down = false);
    w.retry_now().await;
    w.assert_state(&job, "ASSIGNED", "HELD").await;

    w.work(&job).await;
    w.bank(|b| {
        b.capture = Answer::LostReply;
        b.status_down = true;
    });
    w.sweep().await;
    w.assert_state(&job, "AWAITING_PAYMENT", "HELD").await;
    // Selama belum pasti, pelanggan tidak ditagih lewat jalan lain.
    let pay = format!("/v1/customer/orders/{}/pay", job.id);
    assert_eq!(
        w.post(&pay, &job.customer, json!({})).await.0,
        StatusCode::CONFLICT
    );
    w.bank(|b| b.status_down = false);
    w.retry_now().await;
    w.assert_state(&job, "COMPLETED", "DONE").await;
    assert_eq!(w.bank(|b| b.captured), job.total);
    w.assert_books_healthy().await;
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn command_that_never_arrived_is_repeated_with_the_same_number(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.finished_job().await;
    w.bank(|b| b.capture = Answer::NeverArrived);
    w.sweep().await;
    let op_ref = "SELECT op_ref FROM ledger_payments.wallet_holds WHERE order_id = $1";
    let first: String = sqlx::query_scalar(op_ref)
        .bind(job.id)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    w.retry_now().await;
    assert_eq!(w.bank(|b| b.captured), 0, "masih dalam batas tunggu");
    w.age_open_op().await;
    w.retry_now().await;
    w.assert_state(&job, "COMPLETED", "DONE").await;
    assert_eq!(w.bank(|b| b.captured), job.total);
    assert!(w.bank(|b| b.executed.contains(&first)));
    w.assert_books_healthy().await;
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn refused_capture_returns_the_money_and_reopens_qris(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.finished_job().await;
    w.bank(|b| b.capture = Answer::Refused);
    w.sweep().await;
    w.assert_state(&job, "AWAITING_PAYMENT", "FAILED").await;
    assert_eq!(w.bank(|b| (b.balance, b.captured)), (500_000, 0));
    let pay = format!("/v1/customer/orders/{}/pay", job.id);
    let (status, qris) = w
        .post(&pay, &job.customer, json!({ "method": "QRIS" }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{qris}");

    // Pelanggan memilih DOKU Wallet lagi: tagihan QRIS ditutup, uang diambil sekali.
    assert_eq!(w.choose(&job, true).await.0, StatusCode::OK);
    w.sweep().await;
    w.assert_state(&job, "COMPLETED", "DONE").await;
    assert_eq!(w.bank(|b| b.captured), job.total);
    w.assert_books_healthy().await;
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn short_balance_blocks_departure_until_topped_up_or_changed(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.order(&today_wib(), "ASAP").await;
    w.bank(|b| b.balance = job.total - 1_000);
    let (status, body) = w.choose(&job, true).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("SALDO_KURANG"))
    );
    assert!(
        body["message"].as_str().unwrap().contains("Rp1.000"),
        "{body}"
    );

    w.bank(|b| b.balance = job.total);
    assert_eq!(w.choose(&job, true).await.0, StatusCode::OK);
    w.accept(&job).await;
    w.bank(|b| b.balance = 0);
    w.sweep().await;
    w.assert_state(&job, "ASSIGNED", "SHORT").await;
    let warned: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM trust_ops.outbox_events WHERE topic = 'WALLET_NOT_READY'",
    )
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!(warned, 1);
    assert_eq!(w.advance(&job, json!({})).await.0, StatusCode::CONFLICT);

    w.bank(|b| b.balance = job.total);
    w.retry_now().await;
    w.assert_state(&job, "ASSIGNED", "HELD").await;

    // Berubah pikiran sebelum mitra berangkat: uangnya kembali dan mitra tetap bisa jalan.
    assert_eq!(w.choose(&job, false).await.1["wallet_status"], "NONE");
    w.sweep().await;
    assert_eq!(w.bank(|b| (b.balance, b.holds.len())), (job.total, 0));
    assert_eq!(w.advance(&job, json!({})).await.0, StatusCode::OK);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn cancelled_or_distant_orders_do_not_keep_money_locked(pool: PgPool) {
    let w = World::new(pool).await;
    let far = (Utc::now() + Duration::days(4)).date_naive().to_string();
    let later = w.order(&far, "SIANG").await;
    w.choose(&later, true).await;
    w.accept(&later).await;
    w.sweep().await;
    w.assert_state(&later, "ASSIGNED", "WAITING").await;
    assert_eq!(w.bank(|b| b.balance), 500_000);
    // Mitra baru hanya memegang satu pesanan sampai yang pertama selesai.
    set_status(&w.pool, later.id, "COMPLETED").await;

    let job = w.order(&today_wib(), "ASAP").await;
    w.choose(&job, true).await;
    w.accept(&job).await;
    w.sweep().await;
    assert_eq!(w.bank(|b| b.holds.len()), 1);
    let cancel = format!("/v1/customer/orders/{}/cancel", job.id);
    let (status, body) = w
        .post(&cancel, &job.customer, json!({ "reason": "Tidak jadi" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    w.sweep().await;
    w.assert_state(&job, "CANCELLED", "DONE").await;
    assert_eq!(w.bank(|b| (b.balance, b.captured)), (500_000, 0));
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn cancellation_fee_takes_only_the_fee_from_the_hold(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.order(&today_wib(), "ASAP").await;
    w.choose(&job, true).await;
    w.accept(&job).await;
    w.sweep().await;
    sqlx::query(
        "UPDATE orders_dispatch.orders
         SET status = 'CANCELLED', cancelled_at = NOW(), cancelled_by = 'CUSTOMER',
             cancellation_fee_rp = 25000
         WHERE id = $1",
    )
    .bind(job.id)
    .execute(&w.pool)
    .await
    .unwrap();
    w.sweep().await;
    assert_eq!(w.bank(|b| (b.captured, b.balance)), (25_000, 475_000));
    w.sweep().await;
    w.assert_state(&job, "CANCELLED", "DONE").await;
    w.assert_books_healthy().await;
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn higher_total_is_held_again_without_losing_the_old_hold(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.order(&today_wib(), "ASAP").await;
    w.choose(&job, true).await;
    w.accept(&job).await;
    w.sweep().await;
    assert_eq!(w.advance(&job, json!({})).await.0, StatusCode::OK);
    let raise =
        "UPDATE orders_dispatch.orders SET locked_total_rp = locked_total_rp + 50000 WHERE id = $1";
    sqlx::query(raise)
        .bind(job.id)
        .execute(&w.pool)
        .await
        .unwrap();

    w.bank(|b| b.balance = 10_000);
    w.sweep().await;
    w.assert_state(&job, "ON_THE_WAY", "SHORT").await;
    assert_eq!(w.bank(|b| b.holds.values().sum::<i64>()), job.total);

    w.bank(|b| b.balance = 60_000);
    w.retry_now().await;
    w.assert_state(&job, "ON_THE_WAY", "HELD").await;
    assert_eq!(
        w.bank(|b| b.holds.values().sum::<i64>()),
        job.total + 50_000
    );
    assert_eq!(w.bank(|b| b.balance), 10_000);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn token_is_renewed_once_and_a_dead_link_falls_back_to_qris(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.order(&today_wib(), "ASAP").await;
    let before = w.bank(|b| b.tokens);
    let expire = "UPDATE ledger_payments.wallet_links SET access_token_expires_at = NOW()";
    sqlx::query(expire).execute(&w.pool).await.unwrap();
    let (a, b, c) = tokio::join!(
        w.wallet.summary(job.account),
        w.wallet.summary(job.account),
        w.wallet.summary(job.account)
    );
    for summary in [a, b, c] {
        assert_eq!(summary.unwrap().available_balance_rp, Some(500_000));
    }
    assert_eq!(w.bank(|b| b.tokens), before + 1);

    // DOKU menolak token lebih awal dari jadwalnya: diperbarui dan diulang sekali.
    w.bank(|b| b.valid_token = "dicabut".to_owned());
    let summary = w.wallet.summary(job.account).await.unwrap();
    assert_eq!(summary.available_balance_rp, Some(500_000));

    w.choose(&job, true).await;
    w.accept(&job).await;
    w.bank(|b| {
        b.valid_token = "dicabut".to_owned();
        b.link_alive = false;
    });
    w.sweep().await;
    w.assert_state(&job, "ASSIGNED", "FAILED").await;
    let summary = w.wallet.summary(job.account).await.unwrap();
    assert_eq!(summary.link_status.as_deref(), Some("EXPIRED"));
    let (status, body) = w.choose(&job, true).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "DOKU_BELUM_TERHUBUNG");
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn captured_money_is_booked_even_after_a_crash(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.finished_job().await;
    // Proses mati tepat setelah DOKU mengambil uang: hasilnya tercatat, pembukuannya belum.
    w.bank(|b| {
        b.capture = Answer::LostReply;
        b.status_down = true;
    });
    w.sweep().await;
    w.bank(|b| b.status_down = false);
    w.age_open_op().await;
    // Pesanan masih dalam jeda coba-lagi, jadi hanya penyapu pembukuan yang bekerja.
    w.sweep().await;
    w.assert_state(&job, "COMPLETED", "HELD").await;
    w.assert_books_healthy().await;
    w.retry_now().await;
    w.assert_state(&job, "COMPLETED", "DONE").await;
    assert_eq!(w.bank(|b| b.captured), job.total);
    let paid_refunds = finance_token(&w.jwt);
    let (_, refunds) = call_json(
        &w.app,
        Method::GET,
        "/v1/admin/refunds",
        Some(&paid_refunds),
        None,
    )
    .await;
    assert_eq!(refunds, json!([]));
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn unlink_needs_pin_and_no_held_money(pool: PgPool) {
    let w = World::new(pool).await;
    let job = w.order(&today_wib(), "ASAP").await;
    sqlx::query("INSERT INTO identity.account_pins (account_id, argon2_hash) VALUES ($1, $2)")
        .bind(job.account)
        .bind(identity::crypto::hash_pin_argon2id("246810").unwrap())
        .execute(&w.pool)
        .await
        .unwrap();
    let unlink = "/v1/customer/doku-wallet/unlink";
    let wrong = w
        .post(unlink, &job.customer, json!({ "pin": "111111" }))
        .await;
    assert_eq!(wrong.0, StatusCode::FORBIDDEN);

    w.choose(&job, true).await;
    w.accept(&job).await;
    w.sweep().await;
    let right = json!({ "pin": "246810" });
    assert_eq!(
        w.post(unlink, &job.customer, right.clone()).await.0,
        StatusCode::CONFLICT
    );
    w.choose(&job, false).await;
    w.sweep().await;
    assert_eq!(w.post(unlink, &job.customer, right).await.1["next"], "OTP");
    let otp = json!({ "otp": "123456" });
    let done = w
        .post("/v1/customer/doku-wallet/link/otp", &job.customer, otp)
        .await;
    assert_eq!(done.1["next"], "DONE", "{done:?}");
    assert!(!w.wallet.summary(job.account).await.unwrap().linked);
}

async fn set_status(pool: &PgPool, order_id: Uuid, status: &str) {
    sqlx::query("UPDATE orders_dispatch.orders SET status = $2 WHERE id = $1")
        .bind(order_id)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

/// Ganti ongkos mitra yang berhenti demi keselamatan: sekali per 30 hari langsung dari dana
/// tertahan, berikutnya diputuskan admin dan dana pelanggan dikembalikan utuh.
#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn safety_compensation_comes_from_the_hold_once_a_month(pool: PgPool) {
    let w = World::new(pool).await;
    let start_and_stop = async || {
        let job = w.order(&today_wib(), "ASAP").await;
        w.choose(&job, true).await;
        w.accept(&job).await;
        w.sweep().await;
        assert_eq!(w.advance(&job, json!({})).await.0, StatusCode::OK);
        let uri = format!("/v1/mitra/jobs/{}/safety-cancel", job.id);
        let (status, body) = w.post(&uri, &job.mitra, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        w.sweep().await;
        w.sweep().await;
        w.assert_state(&job, "CANCELLED", "DONE").await;
        job
    };
    start_and_stop().await;
    assert_eq!(w.bank(|b| (b.captured, b.balance)), (30_000, 470_000));
    let second = start_and_stop().await;
    assert_eq!(w.bank(|b| (b.captured, b.balance)), (30_000, 470_000));
    let compensation = async |order_id: Uuid| -> String {
        sqlx::query_scalar(
            "SELECT safety_compensation_status FROM orders_dispatch.orders WHERE id = $1",
        )
        .bind(order_id)
        .fetch_one(&w.pool)
        .await
        .unwrap()
    };
    assert_eq!(compensation(second.id).await, "REVIEW");
    let (status, wallet) = call_json(
        &w.app,
        Method::GET,
        "/v1/mitra/wallet",
        Some(&second.mitra),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(wallet["available_balance_rp"], 30_000);
    w.assert_books_healthy().await;
}
