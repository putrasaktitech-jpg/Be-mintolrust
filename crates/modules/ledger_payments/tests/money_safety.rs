#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Tes regresi risiko finansial. Setiap tes memakai database kosong miliknya sendiri.

mod support;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use adapters::{
    BankAccountInput, BankAccountInquiry, CheckoutResult, CreateCheckoutInput, DisbursementInput,
    DisbursementOutcome, DisbursementStatusInput, LocalSimulatorPaymentProvider,
    NotificationHeaders, PaymentInquiry, PaymentInquiryStatus, PaymentNotification,
    PaymentProvider,
};
use async_trait::async_trait;
use axum::{
    Router,
    http::{Method, StatusCode},
};
use identity::JwtKeys;
use ledger_payments::LedgerService;
use serde_json::{Value, json};
use shared::{AppError, AppResult};
use sqlx::PgPool;
use support::{
    build_app, call_json, finance_token, seed_mitra_with_bank, send_webhook, simulator, today_wib,
};
use uuid::Uuid;

/// DOKU tiruan yang jawabannya bisa diatur, termasuk timeout dan notifikasi yang hilang.
struct FakeDoku {
    inner: LocalSimulatorPaymentProvider,
    transfers: Mutex<Vec<String>>,
    transfer_result: Mutex<Option<DisbursementOutcome>>,
    status_result: Mutex<Option<DisbursementOutcome>>,
    bank_holder: Mutex<Option<String>>,
    payments: Mutex<HashMap<String, i64>>,
}

#[async_trait]
impl PaymentProvider for FakeDoku {
    fn provider_name(&self) -> &'static str {
        "doku"
    }
    fn payout_enabled(&self) -> bool {
        true
    }
    async fn create_checkout(&self, input: CreateCheckoutInput) -> AppResult<CheckoutResult> {
        self.inner.create_checkout(input).await
    }
    fn verify_notification(
        &self,
        headers: &NotificationHeaders,
        body: &[u8],
    ) -> AppResult<PaymentNotification> {
        self.inner.verify_notification(headers, body)
    }
    async fn inquire_payment(&self, external_ref: &str) -> AppResult<PaymentInquiry> {
        let amount_rp = self.payments.lock().unwrap().get(external_ref).copied();
        Ok(PaymentInquiry {
            status: if amount_rp.is_some() {
                PaymentInquiryStatus::Paid
            } else {
                PaymentInquiryStatus::Pending
            },
            amount_rp,
        })
    }
    async fn inquire_bank_account(&self, input: BankAccountInput) -> AppResult<BankAccountInquiry> {
        let holder = self.bank_holder.lock().unwrap().clone();
        Ok(BankAccountInquiry {
            session_id: "sesi".to_owned(),
            holder_name: holder.unwrap_or(input.holder_name),
            fee_rp: Some(3_000),
        })
    }
    async fn disburse(&self, input: DisbursementInput) -> AppResult<DisbursementOutcome> {
        self.transfers.lock().unwrap().push(input.external_ref);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let result = self.transfer_result.lock().unwrap().clone();
        result.ok_or_else(|| AppError::ExternalService("timeout".to_owned()))
    }
    async fn inquire_disbursement(
        &self,
        _input: DisbursementStatusInput,
    ) -> AppResult<DisbursementOutcome> {
        let result = self.status_result.lock().unwrap().clone();
        result.ok_or_else(|| AppError::ExternalService("timeout".to_owned()))
    }
}

fn settled() -> DisbursementOutcome {
    DisbursementOutcome::Settled {
        provider_ref: Some("DOKU-1".to_owned()),
    }
}

fn fake_doku() -> Arc<FakeDoku> {
    Arc::new(FakeDoku {
        inner: simulator(),
        transfers: Mutex::new(Vec::new()),
        transfer_result: Mutex::new(Some(settled())),
        status_result: Mutex::new(None),
        bank_holder: Mutex::new(None),
        payments: Mutex::new(HashMap::new()),
    })
}

struct World {
    app: Router,
    ledger: LedgerService,
    jwt: JwtKeys,
    pool: PgPool,
    doku: Arc<FakeDoku>,
    admin: String,
}

struct Job {
    id: Uuid,
    customer: String,
    mitra: String,
    total: i64,
    start_code: Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Until {
    Searching,
    OnTheWay,
    Arrived,
    InProgress,
    AwaitingPayment,
}

impl World {
    fn new(pool: PgPool) -> Self {
        let doku = fake_doku();
        let (app, ledger, jwt) = build_app(&pool, doku.clone());
        let admin = finance_token(&jwt);
        Self {
            app,
            ledger,
            jwt,
            pool,
            doku,
            admin,
        }
    }

    async fn post(&self, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        call_json(&self.app, Method::POST, uri, Some(token), Some(body)).await
    }

    async fn get(&self, uri: &str, token: &str) -> (StatusCode, Value) {
        call_json(&self.app, Method::GET, uri, Some(token), None).await
    }

    async fn customer(&self) -> Uuid {
        let id = Uuid::new_v4();
        let phone = format!("+6281{:09}", id.as_u128() % 900_000_000);
        sqlx::query(
            "INSERT INTO identity.accounts (id, phone_e164, role) VALUES ($1, $2, 'CUSTOMER')",
        )
        .bind(id)
        .bind(phone)
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    async fn try_order(
        &self,
        customer_id: Uuid,
        mitra_id: Uuid,
        service: &str,
        promo: Option<&str>,
    ) -> (StatusCode, Value, String) {
        let token = self
            .jwt
            .sign_access_token(customer_id, "CUSTOMER", "customer")
            .unwrap();
        let (status, order) = self
            .post(
                "/v1/customer/orders",
                &token,
                json!({
                    "service_code": service, "units": 1, "promo_code": promo,
                    "preferred_mitra_id": mitra_id, "district_code": "31.74.07",
                    "lat": -6.2442, "lng": 106.7989,
                    "visit_date": today_wib(), "visit_slot": "ASAP"
                }),
            )
            .await;
        (status, order, token)
    }

    async fn job(
        &self,
        customer_id: Uuid,
        mitra: (Uuid, Uuid),
        service: &str,
        promo: Option<&str>,
        until: Until,
    ) -> Job {
        let (status, order, customer) = self.try_order(customer_id, mitra.1, service, promo).await;
        assert_eq!(status, StatusCode::CREATED, "{order}");
        let job = Job {
            id: Uuid::parse_str(order["id"].as_str().unwrap()).unwrap(),
            customer,
            mitra: self
                .jwt
                .sign_access_token(mitra.0, "MITRA", "mitra")
                .unwrap(),
            total: order["locked_total_rp"].as_i64().unwrap(),
            start_code: order["start_code_4digit"].clone(),
        };
        if until == Until::Searching {
            return job;
        }
        let offer: Uuid = sqlx::query_scalar(
            "SELECT id FROM orders_dispatch.order_offers WHERE order_id = $1 AND mitra_id = $2",
        )
        .bind(job.id)
        .bind(mitra.1)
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
        self.advance(&job, json!({})).await;
        if until == Until::OnTheWay {
            return job;
        }
        self.advance(&job, json!({})).await;
        if until == Until::Arrived {
            return job;
        }
        self.photo(&job, "BEFORE").await;
        self.advance(&job, json!({ "start_code_4digit": job.start_code }))
            .await;
        if until == Until::InProgress {
            return job;
        }
        self.photo(&job, "AFTER").await;
        self.advance(&job, json!({})).await;
        job
    }

    async fn advance(&self, job: &Job, body: Value) {
        let (status, res) = self
            .post(
                &format!("/v1/mitra/jobs/{}/advance", job.id),
                &job.mitra,
                body,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{res}");
    }

    async fn photo(&self, job: &Job, kind: &str) {
        let (status, res) = self
            .post(
                &format!("/v1/mitra/jobs/{}/photos", job.id),
                &job.mitra,
                json!({ "kind": kind, "slot": "1", "r2_key": "foto.jpg" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{res}");
    }

    async fn invoice(&self, job: &Job, method: &str) -> Value {
        let (status, invoice) = self
            .post(
                &format!("/v1/customer/orders/{}/pay", job.id),
                &job.customer,
                json!({ "method": method }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{invoice}");
        invoice
    }

    /// Pelanggan membayar di DOKU lalu DOKU mengirim notifikasi.
    async fn pay(&self, invoice: &Value, amount_rp: i64) -> (StatusCode, Value) {
        let reference = invoice["external_ref"].as_str().unwrap();
        self.doku
            .payments
            .lock()
            .unwrap()
            .insert(reference.to_owned(), amount_rp);
        send_webhook(&self.app, reference, amount_rp, "SUCCESS").await
    }

    async fn paid_job(&self, mitra: (Uuid, Uuid)) -> Job {
        let customer = self.customer().await;
        let job = self
            .job(
                customer,
                mitra,
                "cuci-ac-split",
                None,
                Until::AwaitingPayment,
            )
            .await;
        let invoice = self.invoice(&job, "QRIS").await;
        let (status, body) = self.pay(&invoice, job.total).await;
        assert_eq!((status, &body["status"]), (StatusCode::OK, &json!("PAID")));
        job
    }

    async fn wallet(&self, job: &Job) -> i64 {
        let (status, wallet) = self.get("/v1/mitra/wallet", &job.mitra).await;
        assert_eq!(status, StatusCode::OK);
        wallet["available_balance_rp"].as_i64().unwrap()
    }

    async fn reconciliation(&self) -> Value {
        let (status, report) = self.get("/v1/admin/reconciliation", &self.admin).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(report["unbalanced_journals"], 0, "{report}");
        assert_eq!(report["clearing_discrepancy_rp"], 0, "{report}");
        assert_eq!(report["payout_discrepancy_rp"], 0, "{report}");
        assert_eq!(report["refund_discrepancy_rp"], 0, "{report}");
        report
    }

    async fn create_batch(&self) -> (StatusCode, Value) {
        self.post(
            "/v1/admin/payout-batches",
            &self.admin,
            json!({ "period_start": today_wib(), "period_end": today_wib() }),
        )
        .await
    }

    async fn process_batch(&self, batch: &Value) -> (StatusCode, Value) {
        self.post(
            &format!(
                "/v1/admin/payout-batches/{}/process",
                batch["id"].as_str().unwrap()
            ),
            &self.admin,
            json!({}),
        )
        .await
    }

    async fn order_row(&self, order_id: Uuid) -> Value {
        sqlx::query_scalar("SELECT to_jsonb(o) FROM orders_dispatch.orders o WHERE id = $1")
            .bind(order_id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn double_payment_goes_to_refund_queue_and_never_to_mitra(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let job = w
        .job(
            customer,
            mitra,
            "cuci-ac-split",
            None,
            Until::AwaitingPayment,
        )
        .await;

    let qris = w.invoice(&job, "QRIS").await;
    let again = w.invoice(&job, "QRIS").await;
    assert_eq!(qris["id"], again["id"], "tagihan aktif dipakai ulang");
    let va = w.invoice(&job, "VA").await;
    assert_ne!(qris["id"], va["id"]);

    assert_eq!(w.pay(&va, job.total).await.1["status"], "PAID");
    let (status, second) = w.pay(&qris, job.total).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["status"], "PAID_NEEDS_REFUND");
    assert_eq!(w.pay(&qris, job.total).await.1["already_processed"], true);
    assert_eq!(w.wallet(&job).await, 92_000);

    let report = w.reconciliation().await;
    assert_eq!(report["healthy"], false);
    assert_eq!(report["open_refunds_total_rp"], job.total);

    let (_, refunds) = w.get("/v1/admin/refunds", &w.admin).await;
    let uri = format!(
        "/v1/admin/refunds/{}/complete",
        refunds[0]["id"].as_str().unwrap()
    );
    let body = json!({ "transfer_ref": "TRF-0001" });
    assert_eq!(w.post(&uri, &w.admin, body.clone()).await.0, StatusCode::OK);
    assert_eq!(w.post(&uri, &w.admin, body).await.0, StatusCode::CONFLICT);
    assert_eq!(w.reconciliation().await["healthy"], true);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn lost_webhook_is_recovered_by_polling_and_wrong_amount_is_refunded(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let job = w
        .job(
            customer,
            mitra,
            "cuci-ac-split",
            None,
            Until::AwaitingPayment,
        )
        .await;
    let invoice = w.invoice(&job, "QRIS").await;
    let reference = invoice["external_ref"].as_str().unwrap().to_owned();

    // Notifikasi gagal/palsu tidak mengubah apa pun selama DOKU belum menyatakan lunas.
    let (status, body) = send_webhook(&w.app, &reference, job.total, "FAILED").await;
    assert_eq!(
        (status, &body["status"]),
        (StatusCode::OK, &json!("IGNORED"))
    );
    let (status, _) = send_webhook(&w.app, &reference, job.total, "SUCCESS").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(w.order_row(job.id).await["status"], "AWAITING_PAYMENT");

    sqlx::query(
        "UPDATE ledger_payments.payment_invoices
         SET created_at = NOW() - INTERVAL '2 hours', expires_at = NOW() - INTERVAL '1 hour'",
    )
    .execute(&w.pool)
    .await
    .unwrap();
    assert_eq!(w.ledger.poll_open_invoices().await.unwrap(), 0);
    let status: String = sqlx::query_scalar("SELECT status FROM ledger_payments.payment_invoices")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(status, "EXPIRED");

    // Ternyata pelanggan membayar tepat sebelum jatuh tempo dan notifikasinya hilang.
    w.doku.payments.lock().unwrap().insert(reference, job.total);
    sqlx::query("UPDATE ledger_payments.payment_invoices SET last_inquired_at = NULL")
        .execute(&w.pool)
        .await
        .unwrap();
    assert_eq!(w.ledger.poll_open_invoices().await.unwrap(), 1);
    assert_eq!(w.ledger.poll_open_invoices().await.unwrap(), 0);
    assert_eq!(w.order_row(job.id).await["status"], "COMPLETED");
    assert_eq!(w.wallet(&job).await, 92_000);

    let other = w.customer().await;
    let short = w
        .job(other, mitra, "cuci-ac-split", None, Until::AwaitingPayment)
        .await;
    let invoice = w.invoice(&short, "QRIS").await;
    let (_, body) = w.pay(&invoice, short.total - 1_000).await;
    assert_eq!(body["status"], "PAID_NEEDS_REFUND");
    assert_eq!(w.order_row(short.id).await["status"], "AWAITING_PAYMENT");
    let report = w.reconciliation().await;
    assert_eq!(report["open_refunds_total_rp"], short.total - 1_000);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn payout_is_sent_once_even_when_batches_and_clicks_race(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let job = w.paid_job(mitra).await;

    let (a, b) = tokio::join!(w.create_batch(), w.create_batch());
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    let batch = if a.0 == StatusCode::CREATED { a.1 } else { b.1 };
    assert_eq!(w.wallet(&job).await, 0, "saldo ditahan selama pencairan");

    let (x, y, z) = tokio::join!(
        w.process_batch(&batch),
        w.process_batch(&batch),
        w.process_batch(&batch)
    );
    assert!([x.0, y.0, z.0].iter().all(|s| *s == StatusCode::OK));
    assert_eq!(w.doku.transfers.lock().unwrap().len(), 1);
    let (_, done) = w.process_batch(&batch).await;
    assert_eq!(done["status"], "COMPLETED");
    assert_eq!(w.wallet(&job).await, 0);
    assert_eq!(w.create_batch().await.0, StatusCode::CONFLICT);
    assert_eq!(w.reconciliation().await["healthy"], true);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn uncertain_transfer_is_never_resent_until_status_is_known(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let job = w.paid_job(mitra).await;

    *w.doku.transfer_result.lock().unwrap() = None; // timeout
    let (_, batch) = w.create_batch().await;
    for _ in 0..3 {
        let (status, body) = w.process_batch(&batch).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "PROCESSING");
        assert_eq!(body["items"][0]["status"], "SENT");
    }
    assert_eq!(w.doku.transfers.lock().unwrap().len(), 1);
    assert_eq!(w.create_batch().await.0, StatusCode::CONFLICT);

    // Transfer dipastikan gagal: saldo kembali utuh dan boleh dicairkan lewat batch baru.
    let rewind = "UPDATE ledger_payments.payout_items
                  SET sent_at = NOW() - INTERVAL '1 hour', last_inquired_at = NULL";
    sqlx::query(rewind).execute(&w.pool).await.unwrap();
    *w.doku.status_result.lock().unwrap() = Some(DisbursementOutcome::Rejected {
        reason: "status DOKU 06".to_owned(),
    });
    w.ledger.poll_sent_payouts().await.unwrap();
    assert_eq!(w.wallet(&job).await, 92_000);

    let (status, retry) = w.create_batch().await;
    assert_eq!(status, StatusCode::CREATED);
    w.process_batch(&retry).await;
    sqlx::query(rewind).execute(&w.pool).await.unwrap();
    *w.doku.status_result.lock().unwrap() = Some(settled());
    w.ledger.poll_sent_payouts().await.unwrap();
    assert_eq!(w.wallet(&job).await, 0);
    let fee: i64 = sqlx::query_scalar(
        "SELECT SUM(e.debit_rp)::bigint FROM ledger_payments.ledger_entries e
         JOIN ledger_payments.ledger_accounts a ON a.id = e.ledger_account_id
         WHERE a.code = 'EXPENSE:BIFAST_FEE'",
    )
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!(fee, 3_000, "biaya mengikuti jawaban DOKU");
    assert_eq!(w.reconciliation().await["healthy"], true);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn payout_stops_on_wrong_account_name_and_admin_can_resolve_stuck_item(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let job = w.paid_job(mitra).await;

    *w.doku.bank_holder.lock().unwrap() = Some("ORANG LAIN SEKALI".to_owned());
    let (_, batch) = w.create_batch().await;
    let (_, body) = w.process_batch(&batch).await;
    assert_eq!(body["status"], "FAILED");
    assert!(w.doku.transfers.lock().unwrap().is_empty());
    assert_eq!(w.wallet(&job).await, 92_000);
    assert_eq!(w.create_batch().await.0, StatusCode::CONFLICT);

    // Setelah rekening diperbaiki, transfer menggantung lalu diputuskan admin dari dashboard DOKU.
    *w.doku.bank_holder.lock().unwrap() = None;
    *w.doku.transfer_result.lock().unwrap() = None;
    sqlx::query("UPDATE partner.mitra_bank_accounts SET status = 'VERIFIED'")
        .execute(&w.pool)
        .await
        .unwrap();
    let (_, batch) = w.create_batch().await;
    let (_, body) = w.process_batch(&batch).await;
    let uri = format!(
        "/v1/admin/payout-items/{}/resolve",
        body["items"][0]["id"].as_str().unwrap()
    );
    let decision = json!({ "transferred": true, "evidence": "DASHBOARD-778" });
    let (status, item) = w.post(&uri, &w.admin, decision.clone()).await;
    assert_eq!(
        (status, &item["status"]),
        (StatusCode::OK, &json!("SETTLED"))
    );
    assert_eq!(
        w.post(&uri, &w.admin, decision).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(w.wallet(&job).await, 0);
    assert_eq!(w.reconciliation().await["healthy"], true);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn extras_must_be_answered_before_job_finishes(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let job = w
        .job(customer, mitra, "cuci-ac-split", None, Until::InProgress)
        .await;
    let extras = format!("/v1/mitra/jobs/{}/extras", job.id);
    let proposal = json!({ "description": "Freon", "amount_rp": 10_000_000, "photo_r2_key": "f" });
    let (status, first) = w.post(&extras, &job.mitra, proposal.clone()).await;
    assert!(status.is_success(), "{first}");
    w.photo(&job, "AFTER").await;
    let (status, _) = w
        .post(
            &format!("/v1/mitra/jobs/{}/advance", job.id),
            &job.mitra,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let first_id = first["id"].as_str().unwrap();
    let (status, _) = w
        .post(
            &format!("{extras}/{first_id}/withdraw"),
            &job.mitra,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    w.advance(&job, json!({})).await;

    let approve = format!("/v1/customer/orders/{}/extras/{first_id}/approve", job.id);
    assert_eq!(
        w.post(&approve, &job.customer, json!({})).await.0,
        StatusCode::CONFLICT
    );
    let invoice = w.invoice(&job, "QRIS").await;
    assert_eq!(invoice["amount_rp"], job.total);
    assert_eq!(w.pay(&invoice, job.total).await.1["status"], "PAID");
    assert_eq!(w.wallet(&job).await, 92_000);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn concurrent_extra_approvals_all_count(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let job = w
        .job(customer, mitra, "cuci-ac-split", None, Until::InProgress)
        .await;
    let mut uris = Vec::new();
    for amount in [20_000, 40_000] {
        let (status, extra) = w
            .post(
                &format!("/v1/mitra/jobs/{}/extras", job.id),
                &job.mitra,
                json!({ "description": "Suku cadang", "amount_rp": amount }),
            )
            .await;
        assert!(status.is_success(), "{extra}");
        uris.push(format!(
            "/v1/customer/orders/{}/extras/{}/approve",
            job.id,
            extra["id"].as_str().unwrap()
        ));
    }
    let (a, b, c) = tokio::join!(
        w.post(&uris[0], &job.customer, json!({})),
        w.post(&uris[1], &job.customer, json!({})),
        w.post(&uris[1], &job.customer, json!({}))
    );
    assert_eq!(a.0, StatusCode::OK, "{}", a.1);
    assert_ne!(b.0, c.0, "persetujuan kedua atas biaya yang sama ditolak");
    let row = w.order_row(job.id).await;
    assert_eq!(row["extras_total_rp"], 60_000);
    assert_eq!(row["locked_total_rp"], job.total + 60_000);
    assert_eq!(row["mitra_share_rp"], 92_000 + 57_000);
}

async fn insert_promo(pool: &PgPool, code: &str, value: i64, budget: i64) {
    sqlx::query(
        "INSERT INTO catalog_pricing.promos (
            code, kind, value, max_discount_rp, monthly_budget_rp, min_net_margin_rp,
            max_discount_per_phone_monthly_rp, quota_per_phone
         ) VALUES ($1, 'FIXED_RP', $2, $2, $3, 0, $2, 1)",
    )
    .bind(code)
    .bind(value)
    .bind(budget)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn promo_quota_and_budget_hold_under_concurrency(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    insert_promo(&w.pool, "HEMAT", 5_000, 10_000).await;
    let c = [
        w.customer().await,
        w.customer().await,
        w.customer().await,
        w.customer().await,
    ];
    let order = |id: Uuid| w.try_order(id, mitra.1, "cuci-ac-split", Some("HEMAT"));
    let _ = tokio::join!(
        order(c[0]),
        order(c[0]),
        order(c[1]),
        order(c[2]),
        order(c[3])
    );
    let (given, max_per_customer): (i64, i64) = sqlx::query_as(
        "SELECT SUM(total)::bigint, MAX(total)::bigint FROM (
            SELECT SUM(promo_discount_rp) AS total FROM orders_dispatch.orders GROUP BY customer_id
         ) t",
    )
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!(given, 10_000, "anggaran terpakai penuh dan tidak lebih");
    assert_eq!(max_per_customer, 5_000);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn inspection_extra_drops_the_check_fee_but_keeps_its_commission(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    insert_promo(&w.pool, "INSPEKSI", 3_000, 100_000).await;
    let customer = w.customer().await;
    let job = w
        .job(
            customer,
            mitra,
            "inspeksi-ac",
            Some("INSPEKSI"),
            Until::InProgress,
        )
        .await;
    let (_, extra) = w
        .post(
            &format!("/v1/mitra/jobs/{}/extras", job.id),
            &job.mitra,
            json!({ "description": "Kapasitor", "amount_rp": 10_000 }),
        )
        .await;
    let (status, body) = w
        .post(
            &format!(
                "/v1/customer/orders/{}/extras/{}/approve",
                job.id,
                extra["id"].as_str().unwrap()
            ),
            &job.customer,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = w.order_row(job.id).await;
    let value = |key: &str| row[key].as_i64().unwrap();
    // Biaya cek Rp50.000: promo Rp3.000 dikecilkan menjadi Rp1.000 agar margin minimal terjaga.
    assert_eq!(value("promo_discount_rp"), 1_000);
    assert_eq!(value("subtotal_rp"), 0);
    assert_eq!(value("locked_total_rp"), 10_000 + 5_000 - 1_000);
    // Potongan 8% dari biaya cek (Rp4.000) + 5% dari tambahan (Rp500), sama dengan krayo-api.
    assert_eq!(value("mitra_share_rp"), 10_000 - 4_000 - 500);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn paid_order_matches_the_documented_example(pool: PgPool) {
    let w = World::new(pool);
    sqlx::query(
        "UPDATE catalog_pricing.services
         SET variants_json = jsonb_set(variants_json, '{0,price_rp}', '75000')
         WHERE code = 'cuci-ac-split'",
    )
    .execute(&w.pool)
    .await
    .unwrap();
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let mut job = w
        .job(customer, mitra, "cuci-ac-split", None, Until::InProgress)
        .await;
    assert_eq!(job.total, 83_000);
    let extras = format!("/v1/mitra/jobs/{}/extras", job.id);
    let freon =
        |amount: i64| json!({ "description": "Freon", "amount_rp": amount, "photo_r2_key": "f" });
    let (status, _) = w.post(&extras, &job.mitra, freon(20_000_001)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, extra) = w.post(&extras, &job.mitra, freon(250_000)).await;
    let approve = format!(
        "/v1/customer/orders/{}/extras/{}/approve",
        job.id,
        extra["id"].as_str().unwrap()
    );
    let (status, body) = w.post(&approve, &job.customer, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    w.photo(&job, "AFTER").await;
    w.advance(&job, json!({})).await;
    job.total = 333_000;
    let invoice = w.invoice(&job, "QRIS").await;
    assert_eq!(w.pay(&invoice, job.total).await.1["status"], "PAID");
    assert_eq!(w.wallet(&job).await, 306_500);
    assert_eq!(w.reconciliation().await["healthy"], true);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn free_cancellations_do_not_use_up_the_waiver_and_no_show_does(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let cancel = |job: &Job| format!("/v1/customer/orders/{}/cancel", job.id);

    let free = w
        .job(customer, mitra, "cuci-ac-split", None, Until::Searching)
        .await;
    let (status, _) = w.post(&cancel(&free), &free.customer, json!({})).await;
    assert_eq!(status, StatusCode::OK);

    let absent = w
        .job(customer, mitra, "cuci-ac-split", None, Until::Arrived)
        .await;
    sqlx::query(
        "UPDATE orders_dispatch.orders SET arrived_at = NOW() - INTERVAL '11 minutes' WHERE id = $1",
    )
    .bind(absent.id)
    .execute(&w.pool)
    .await
    .unwrap();
    let uri = format!("/v1/mitra/jobs/{}/no-show", absent.id);
    let (status, body) = w.post(&uri, &absent.mitra, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = w.order_row(absent.id).await;
    assert_eq!(row["cancellation_fee_rp"], 0);
    assert_eq!(row["cancellation_fee_waived"], true);

    let charged = w
        .job(customer, mitra, "cuci-ac-split", None, Until::Arrived)
        .await;
    let (status, _) = w
        .post(&cancel(&charged), &charged.customer, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(w.order_row(charged.id).await["cancellation_fee_rp"], 25_000);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn unpaid_orders_and_cancellation_fees_block_new_orders_and_overpaid_fee_is_refunded(
    pool: PgPool,
) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let debtor = w.customer().await;
    w.job(debtor, mitra, "cuci-ac-split", None, Until::AwaitingPayment)
        .await;
    let (status, _, _) = w.try_order(debtor, mitra.1, "cuci-ac-split", None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Mitra pertama masih menunggu dibayar, jadi pesanan berikutnya untuk mitra lain.
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let spam = w.customer().await;
    for _ in 0..5 {
        let (status, _, _) = w.try_order(spam, mitra.1, "cuci-ac-split", None).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, _, _) = w.try_order(spam, mitra.1, "cuci-ac-split", None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Pembatalan pertama gratis, kedua kena denda.
    let customer = w.customer().await;
    let mut last = None;
    for _ in 0..2 {
        let job = w
            .job(customer, mitra, "cuci-ac-split", None, Until::Arrived)
            .await;
        let (status, body) = w
            .post(
                &format!("/v1/customer/orders/{}/cancel", job.id),
                &job.customer,
                json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        last = Some(job);
    }
    let job = last.unwrap();
    let (status, _, _) = w.try_order(customer, mitra.1, "cuci-ac-split", None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (qris, va) = (w.invoice(&job, "QRIS").await, w.invoice(&job, "VA").await);
    assert_eq!(w.pay(&qris, 25_000).await.1["status"], "PAID");
    assert_eq!(w.pay(&va, 25_000).await.1["status"], "PAID_NEEDS_REFUND");
    assert_eq!(
        w.order_row(job.id).await["cancellation_fee_paid_rp"],
        25_000
    );
    assert_eq!(
        w.wallet(&job).await,
        25_000,
        "biaya batal seluruhnya untuk mitra"
    );
    assert_eq!(w.reconciliation().await["open_refunds_total_rp"], 25_000);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn first_safety_compensation_is_automatic_and_the_next_needs_review(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let mut last = None;
    for until in [Until::Arrived, Until::OnTheWay] {
        let customer = w.customer().await;
        let job = w.job(customer, mitra, "cuci-ac-split", None, until).await;
        let (status, body) = w
            .post(
                &format!("/v1/mitra/jobs/{}/safety-cancel", job.id),
                &job.mitra,
                json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        last = Some(job);
    }
    let job = last.unwrap();
    assert_eq!(w.ledger.post_approved_compensations().await.unwrap(), 1);
    assert_eq!(w.ledger.post_approved_compensations().await.unwrap(), 0);
    assert_eq!(w.wallet(&job).await, 30_000);

    let (_, queue) = w.get("/v1/admin/safety-compensations", &w.admin).await;
    assert_eq!(queue.as_array().unwrap().len(), 1);
    let uri = format!("/v1/admin/safety-compensations/{}/review", job.id);
    let approve = json!({ "approve": true });
    assert_eq!(
        w.post(&uri, &w.admin, approve.clone()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        w.post(&uri, &w.admin, approve).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(w.wallet(&job).await, 60_000);
    assert_eq!(w.reconciliation().await["healthy"], true);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn admin_refund_settlement_and_roles_are_guarded(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let job = w.paid_job(mitra).await;

    let cs = w
        .jwt
        .sign_access_token(Uuid::new_v4(), "CS", "admin")
        .unwrap();
    let wrong_audience = w
        .jwt
        .sign_access_token(Uuid::new_v4(), "FINANCE", "customer")
        .unwrap();
    for token in [&cs, &wrong_audience, &job.mitra, &job.customer] {
        assert_eq!(
            w.get("/v1/admin/refunds", token).await.0,
            StatusCode::FORBIDDEN
        );
    }

    let uri = format!("/v1/admin/orders/{}/refunds", job.id);
    let refund = |amount: i64| json!({ "amount_rp": amount, "reason": "Hasil kurang bersih" });
    assert_eq!(
        w.post(&uri, &w.admin, refund(job.total + 1)).await.0,
        StatusCode::CONFLICT
    );
    let (status, created) = w.post(&uri, &w.admin, refund(60_000)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        w.post(&uri, &w.admin, refund(10_000)).await.0,
        StatusCode::CONFLICT
    );
    let complete = format!(
        "/v1/admin/refunds/{}/complete",
        created["id"].as_str().unwrap()
    );
    let (status, _) = w
        .post(&complete, &w.admin, json!({ "transfer_ref": "TRF-9" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        w.post(&uri, &w.admin, refund(job.total - 60_000 + 1))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(w.wallet(&job).await, 92_000, "hak mitra tidak dipotong");

    let settlement = |reference: &str, gross: i64| json!({ "reference": reference, "gross_rp": gross, "fee_rp": 1_000 });
    let uri = "/v1/admin/settlements";
    assert_eq!(
        w.post(uri, &w.admin, settlement("STL-1", job.total + 1))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (status, body) = w.post(uri, &w.admin, settlement("STL-1", job.total)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["net_rp"], job.total - 1_000);
    assert_eq!(
        w.post(uri, &w.admin, settlement("STL-1", job.total))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(w.reconciliation().await["healthy"], true);

    let audits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM trust_ops.admin_audit_logs")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(audits, 3);
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn start_code_locks_after_five_wrong_guesses(pool: PgPool) {
    let w = World::new(pool);
    let mitra = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let job = w
        .job(customer, mitra, "cuci-ac-split", None, Until::Arrived)
        .await;
    w.photo(&job, "BEFORE").await;
    let uri = format!("/v1/mitra/jobs/{}/advance", job.id);
    for _ in 0..5 {
        let (status, _) = w
            .post(&uri, &job.mitra, json!({ "start_code_4digit": "xxxx" }))
            .await;
        assert!(status.is_client_error());
        assert_ne!(status, StatusCode::TOO_MANY_REQUESTS);
    }
    let correct = json!({ "start_code_4digit": job.start_code });
    assert_eq!(
        w.post(&uri, &job.mitra, correct).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[sqlx::test(migrations = "../../../migrations")]
#[ignore = "Memerlukan PostgreSQL Docker lokal aktif"]
async fn released_order_is_offered_to_another_mitra(pool: PgPool) {
    let w = World::new(pool);
    let first = seed_mitra_with_bank(&w.pool, false).await;
    let second = seed_mitra_with_bank(&w.pool, false).await;
    let customer = w.customer().await;
    let job = w
        .job(customer, first, "cuci-ac-split", None, Until::Searching)
        .await;
    let offer: Uuid =
        sqlx::query_scalar("SELECT id FROM orders_dispatch.order_offers WHERE order_id = $1")
            .bind(job.id)
            .fetch_one(&w.pool)
            .await
            .unwrap();
    let accept = format!("/v1/mitra/offers/{offer}/accept");
    assert_eq!(
        w.post(&accept, &job.mitra, json!({})).await.0,
        StatusCode::OK
    );
    let (status, body) = w
        .post(
            &format!("/v1/mitra/jobs/{}/release", job.id),
            &job.mitra,
            json!({ "reason": "Motor mogok di jalan" }),
        )
        .await;
    assert!(status.is_success(), "{body}");
    let offered: Vec<Uuid> = sqlx::query_scalar(
        "SELECT mitra_id FROM orders_dispatch.order_offers
         WHERE order_id = $1 AND status = 'PENDING'",
    )
    .bind(job.id)
    .fetch_all(&w.pool)
    .await
    .unwrap();
    assert_eq!(offered, vec![second.1]);
}
