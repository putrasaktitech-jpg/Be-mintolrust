//! Tagihan pesanan dan DOKU Wallet seperti dibaca aplikasi pelanggan.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Utc};
use ledger_payments::{
    service::PaymentInvoiceDto,
    wallet::{
        ConfirmWalletLinkRequest, CustomerWalletDto, StartWalletLinkRequest, WalletOtpRequest,
    },
};
use orders_dispatch::customer::find_customer_order;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

use super::{
    AppApi, AppJson, Customer,
    order_view::CustomerOrderView,
    orders::{invalid, show},
};

#[derive(Serialize)]
pub struct MethodView {
    code: &'static str,
    name: &'static str,
    group: &'static str,
    kind: &'static str,
}

const METHODS: [MethodView; 2] = [
    MethodView {
        code: "QRIS",
        name: "QRIS",
        group: "QRIS",
        kind: "REDIRECT",
    },
    MethodView {
        code: "VA",
        name: "Transfer bank",
        group: "VA",
        kind: "REDIRECT",
    },
];

#[derive(Serialize)]
struct GroupNames {
    #[serde(rename = "QRIS")]
    qris: &'static str,
    #[serde(rename = "VA")]
    va: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BillView {
    method: String,
    method_name: &'static str,
    kind: &'static str,
    va_number: Option<String>,
    qr_string: Option<String>,
    payment_code: Option<String>,
    /// Halaman bayar DOKU.
    action_url: Option<String>,
    amount: i64,
    status: &'static str,
    expires_at: DateTime<Utc>,
    paid_at: Option<DateTime<Utc>>,
}

impl BillView {
    pub fn new(invoice: PaymentInvoiceDto) -> Self {
        let status = match invoice.status.as_str() {
            "PAID" => "PAID",
            "PENDING" if invoice.expires_at > Utc::now() => "PENDING",
            _ => "EXPIRED",
        };
        Self {
            kind: if invoice.qr_string.is_some() {
                "QR"
            } else if invoice.va_number.is_some() {
                "VA"
            } else {
                "REDIRECT"
            },
            method_name: method_name(&invoice.method),
            method: invoice.method,
            va_number: invoice.va_number,
            qr_string: invoice.qr_string,
            payment_code: None,
            action_url: invoice.checkout_url,
            amount: invoice.amount_rp,
            status,
            expires_at: invoice.expires_at,
            paid_at: invoice.paid_at,
        }
    }
}

pub fn method_name(code: &str) -> &'static str {
    match code {
        "QRIS" => "QRIS",
        "VA" => "Transfer bank",
        "WALLET" => "DOKU Wallet",
        _ => "Pembayaran online",
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentView {
    amount: i64,
    order_status: String,
    simulated: bool,
    methods: &'static [MethodView],
    groups: GroupNames,
    bill: Option<BillView>,
}

pub async fn get(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<PaymentView>> {
    let order = find_customer_order(state.pool(), account_id, id).await?;
    let latest = state.ledger.latest_invoice(id).await?;
    let amount = if order.status == "CANCELLED" {
        order.cancellation_fee_rp - order.cancellation_fee_paid_rp
    } else {
        order.locked_total_rp
    };
    Ok(Json(PaymentView {
        amount,
        order_status: order.status,
        simulated: false,
        methods: &METHODS,
        groups: GroupNames {
            qris: "QRIS",
            va: "Transfer bank",
        },
        // Tagihan DOKU Wallet yang masih diproses tidak punya halaman bayar.
        bill: latest
            .filter(|i| i.method != "WALLET" || i.status == "PAID")
            .map(BillView::new),
    }))
}

#[derive(Deserialize)]
pub struct MethodBody {
    method: String,
}

pub async fn create_bill(
    State(state): State<AppApi>,
    customer: Customer,
    Path(id): Path<Uuid>,
    AppJson(body): AppJson<MethodBody>,
) -> AppResult<Json<PaymentView>> {
    if !METHODS.iter().any(|m| m.code == body.method) {
        return Err(invalid("Metode bayar ini sedang tidak tersedia."));
    }
    let Customer(account_id) = customer;
    find_customer_order(state.pool(), account_id, id).await?;
    state
        .ledger
        .create_order_checkout(account_id, id, Some(body.method))
        .await?;
    get(State(state), Customer(account_id), Path(id)).await
}

/// Tombol simulasi di aplikasi uji. Di sini lunas hanya karena kabar dari DOKU.
pub async fn simulated_pay(_: Customer) -> AppError {
    AppError::Coded {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "PAYMENT_AUTOMATIC",
        message: "Pembayaran dicek otomatis. Tunggu sebentar, statusnya berubah sendiri."
            .to_owned(),
    }
}

/// Bayar tagihan dari DOKU Wallet; uangnya diambil `mintol-worker` pada putaran berikutnya.
pub async fn pay_with_wallet(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<CustomerOrderView>> {
    let order = find_customer_order(state.pool(), account_id, id).await?;
    if order.status != "AWAITING_PAYMENT" {
        return Err(AppError::Conflict(
            "Pesanan ini sudah lunas atau belum bisa dibayar.".to_owned(),
        ));
    }
    state
        .wallet()?
        .choose_for_order(account_id, id, true)
        .await?;
    show(&state, account_id, id).await
}

#[derive(Serialize)]
struct WalletEntry {
    id: Uuid,
    kind: &'static str,
    amount: i64,
    label: String,
    #[serde(rename = "createdAt")]
    created_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletView {
    mode: &'static str,
    linked: bool,
    link_status: Option<String>,
    phone_no: String,
    account_name: String,
    available_balance: Option<i64>,
    held_balance: i64,
    total_balance: Option<i64>,
    pending_refund: i64,
    /// Isi saldo, transfer, dan kartu diurus di aplikasi DOKU.
    topup_enabled: bool,
    transfers_enabled: bool,
    cards_enabled: bool,
    history: Vec<WalletEntry>,
}

impl From<CustomerWalletDto> for WalletView {
    fn from(w: CustomerWalletDto) -> Self {
        Self {
            mode: "doku",
            linked: w.linked,
            link_status: w.link_status,
            phone_no: w.phone.trim_start_matches('+').to_owned(),
            account_name: w.account_name,
            available_balance: w.available_balance_rp,
            held_balance: w.held_balance_rp,
            total_balance: w.available_balance_rp.map(|b| b + w.held_balance_rp),
            pending_refund: 0,
            topup_enabled: false,
            transfers_enabled: false,
            cards_enabled: false,
            history: w
                .payments
                .into_iter()
                .map(|p| WalletEntry {
                    id: p.id,
                    kind: "PAYMENT",
                    amount: -p.amount_rp,
                    label: format!("Bayar pesanan {}", p.order_code),
                    created_at: p.paid_at,
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
pub struct StepView {
    next: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

pub async fn wallet(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<WalletView>> {
    Ok(Json(state.wallet()?.summary(account_id).await?.into()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartLinkBody {
    name: Option<String>,
    email: Option<String>,
    doku_id: Option<String>,
}

pub async fn start_link(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<StartLinkBody>,
) -> AppResult<Json<StepView>> {
    let request = StartWalletLinkRequest {
        name: body.name,
        email: body.email,
        doku_id: body.doku_id,
    };
    let step = state.wallet()?.start_link(account_id, &request).await?;
    Ok(Json(StepView {
        next: step.next,
        url: step.url,
    }))
}

pub async fn verify_link_otp(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<WalletOtpRequest>,
) -> AppResult<Json<StepView>> {
    let step = state.wallet()?.verify_otp(account_id, &body.otp).await?;
    Ok(Json(StepView {
        next: step.next,
        url: step.url,
    }))
}

pub async fn confirm_link(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<ConfirmWalletLinkRequest>,
) -> AppResult<Json<WalletView>> {
    let wallet = state.wallet()?.confirm_link(account_id, &body.code).await?;
    Ok(Json(wallet.into()))
}

pub async fn unlink(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    headers: HeaderMap,
) -> AppResult<Json<StepView>> {
    let step = state
        .wallet()?
        .start_unlink(account_id, pin_of(&headers))
        .await?;
    Ok(Json(StepView {
        next: step.next,
        url: step.url,
    }))
}

/// Aplikasi mengirim PIN untuk urusan uang lewat header.
pub fn pin_of(headers: &HeaderMap) -> &str {
    headers
        .get("x-pin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}
