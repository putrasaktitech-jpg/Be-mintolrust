//! Halaman yang dibuka di peramban lewat tautan bertanda tangan: kwitansi dan bagikan kunjungan.

use axum::{
    Json,
    extract::{Path, State},
    http::header,
    response::{Html, IntoResponse},
};
use catalog_pricing::fee_breakdown;
use chrono::{Duration, Utc};
use orders_dispatch::{
    customer::find_customer_order,
    details::{OrderDetails, partner_rating},
    find_order_by_id,
    intake::order_items,
    pool::point,
    schedule::{long_date_text, moment_text, visit_text, zone_label},
};
use realtime_comms::order_events::service_voice;
use serde::Serialize;
use shared::{AppError, AppResult, Rupiah, UrlSigner, eta_minutes};
use uuid::Uuid;

use super::{
    AppApi, AppQuery, Customer,
    order_view::{OrderBook, fresh_position, service_fee},
    payment::method_name,
    uploads::Signature,
};

/// Cukup lama untuk dikirim ke bagian keuangan kantor, tetap kedaluwarsa.
const RECEIPT_DAYS: i64 = 30;
const SHARE_HOURS: i64 = 24;

#[derive(Serialize)]
pub struct LinkView {
    url: String,
}

pub async fn receipt_link(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<LinkView>> {
    let order = find_customer_order(state.pool(), account_id, id).await?;
    if order.status != "COMPLETED" {
        return Err(AppError::NotFound(
            "Kwitansi tersedia setelah pesanan lunas.".to_owned(),
        ));
    }
    let signed = sign(&state.links.receipts, id, Duration::days(RECEIPT_DAYS));
    Ok(Json(LinkView {
        url: format!("/receipts/{id}?{signed}"),
    }))
}

pub async fn share_link(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(id): Path<Uuid>,
) -> AppResult<Json<LinkView>> {
    let order = find_customer_order(state.pool(), account_id, id).await?;
    if !matches!(
        order.status.as_str(),
        "SEARCHING" | "ASSIGNED" | "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS"
    ) {
        return Err(AppError::Conflict(
            "Kunjungan hanya bisa dibagikan selama pesanan berjalan.".to_owned(),
        ));
    }
    let signed = sign(&state.links.visits, id, Duration::hours(SHARE_HOURS));
    Ok(Json(LinkView {
        url: format!("/kunjungan/{id}?{signed}"),
    }))
}

fn sign(signer: &UrlSigner, id: Uuid, valid_for: Duration) -> String {
    signer.query(&id.to_string(), valid_for, Utc::now())
}

fn check(signer: &UrlSigner, id: Uuid, given: &Signature) -> AppResult<()> {
    if signer.verify(&id.to_string(), given.exp, &given.sig, Utc::now()) {
        Ok(())
    } else {
        Err(expired())
    }
}

fn expired() -> AppError {
    AppError::NotFound("Tautan ini sudah tidak berlaku.".to_owned())
}

async fn load(state: &AppApi, id: Uuid) -> AppResult<OrderBook> {
    let order = find_order_by_id(state.pool(), id)
        .await?
        .ok_or_else(expired)?;
    OrderBook::load(state, vec![order]).await
}

fn page(html: String) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "private, no-store")], Html(html))
}

pub async fn receipt_page(
    State(state): State<AppApi>,
    Path(id): Path<Uuid>,
    AppQuery(signature): AppQuery<Signature>,
) -> AppResult<impl IntoResponse> {
    check(&state.links.receipts, id, &signature)?;
    let book = load(&state, id).await?;
    let details = book.orders.first().ok_or_else(expired)?;
    let paid_with = state
        .ledger
        .latest_invoice(id)
        .await?
        .filter(|i| i.status == "PAID")
        .map_or("–", |i| method_name(&i.method));
    Ok(page(receipt_html(&book, details, paid_with)?))
}

fn receipt_html(book: &OrderBook, details: &OrderDetails, paid_with: &str) -> AppResult<String> {
    let order = &details.order;
    let paid_at = order
        .paid_at
        .filter(|_| order.status == "COMPLETED")
        .ok_or_else(expired)?;
    let priced = |service: &str, variant: &str, units: i32, price: i64| {
        format!(
            "{} · {} per {}",
            book.summary(service, variant, units),
            Rupiah(price),
            book.price_unit(service)
        )
    };
    let fee = service_fee(order);
    let mut lines = line(
        &priced(
            &order.service_code,
            &order.variant_code,
            order.units,
            order.price_per_unit_rp,
        ),
        &if fee == 0 {
            "Gratis".to_owned()
        } else {
            Rupiah(fee).to_string()
        },
    );
    for item in order_items(order) {
        let l = item.line;
        lines += &line(
            &priced(&l.service, &l.variant, l.units, l.price_per_unit),
            &Rupiah(l.subtotal).to_string(),
        );
    }
    for extra in details.extras.iter().filter(|e| e.status == "APPROVED") {
        lines += &line(&extra.description, &Rupiah(extra.amount_rp).to_string());
    }
    for part in fee_breakdown(order.app_fee_rp, book.has_warranty(order)) {
        lines += &line(part.label, &Rupiah(part.amount).to_string());
    }
    if order.promo_discount_rp > 0 {
        lines += &line("Promo", &format!("−{}", Rupiah(order.promo_discount_rp)));
    }
    let total = Rupiah(order.locked_total_rp);
    lines +=
        &format!(r#"<tr class="total"><td>Total dibayar</td><td class="num">{total}</td></tr>"#);
    if order.tip_paid_at.is_some() {
        lines += &line(
            "Tip untuk partner (terpisah)",
            &Rupiah(order.tip_rp).to_string(),
        );
    }

    let partner = book.partner(order).map_or("–", |p| p.name.as_str());
    let meta: String = [
        ("No. pesanan", order.code.as_str()),
        (
            "Tanggal lunas",
            &moment_text(paid_at, &order.district_code)?,
        ),
        ("Pelanggan", &order.contact_name),
        (
            "Alamat",
            &format!("{}, {}", order.address_line, order.area_label),
        ),
        ("Partner", partner),
        ("Metode bayar", paid_with),
    ]
    .iter()
    .map(|(name, value)| {
        format!(
            "<div><dt>{}</dt><dd>{}</dd></div>",
            escape(name),
            escape(value)
        )
    })
    .collect();
    let warranty = match order.warranty_until {
        Some(until) => format!(
            "Garansi pekerjaan sampai {}, diajukan dari aplikasi Mintol. ",
            long_date_text(orders_dispatch::schedule::local_time(until, &order.district_code)?.0)
        ),
        None => String::new(),
    };
    let read = |key: &str, default: &str| {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    Ok(include_str!("receipt.html")
        .replace("{{code}}", &escape(&order.code))
        .replace(
            "{{entity}}",
            &escape(&read("LEGAL_ENTITY", "PT. Putra Sakti Ambunu")),
        )
        .replace(
            "{{contact}}",
            &escape(&read("LEGAL_CONTACT", "support@criova.id")),
        )
        .replace("{{warranty}}", &warranty)
        .replace("{{meta}}", &meta)
        .replace("{{lines}}", &lines))
}

fn line(label: &str, amount: &str) -> String {
    format!(
        r#"<tr><td>{}</td><td class="num">{}</td></tr>"#,
        escape(label),
        escape(amount)
    )
}

/// Untuk keluarga: siapa mitranya dan statusnya, tanpa alamat lengkap, telepon, atau harga.
pub async fn visit_page(
    State(state): State<AppApi>,
    Path(id): Path<Uuid>,
    AppQuery(signature): AppQuery<Signature>,
) -> AppResult<impl IntoResponse> {
    check(&state.links.visits, id, &signature)?;
    let book = load(&state, id).await?;
    let order = &book.orders.first().ok_or_else(expired)?.order;
    let voice = service_voice(&order.service_code)?;

    let mut rows = vec![
        (
            "Pesanan",
            format!(
                "{} · {}",
                order.code,
                book.service_name(&order.service_code)
            ),
        ),
        ("Wilayah", order.area_label.clone()),
    ];
    if let Some(visit) = visit_text(order.visit_date, &order.visit_slot)? {
        rows.push((
            "Jadwal",
            format!("{visit} {}", zone_label(&order.district_code)),
        ));
    }
    if let Some(partner) = book.partner(order) {
        rows.push((
            "Partner",
            format!("{} · identitas diverifikasi Mintol", partner.name),
        ));
        if let Some(rating) = partner_rating(state.pool(), partner.id).await? {
            let average = format!("{:.1}", rating.average).replace('.', ",");
            rows.push((
                "Rating",
                format!("★ {average} dari {} penilaian", rating.count),
            ));
        }
    }
    let eta = fresh_position(order, Utc::now())
        .zip(point(order.lat, order.lng))
        .map(|((at, _), home)| eta_minutes(at.distance_km(home)));
    if let Some(minutes) = eta {
        rows.push(("Perkiraan tiba", format!("± {minutes} menit")));
    }
    let rows: String = rows
        .iter()
        .map(|(name, value)| {
            format!(
                r#"<tr><td class="muted">{}</td><td>{}</td></tr>"#,
                escape(name),
                escape(value)
            )
        })
        .collect();
    let status = voice
        .visit_status(&order.status)
        .unwrap_or(match order.status.as_str() {
            "CANCELLED" => "Pesanan dibatalkan",
            "EXPIRED" => "Belum dapat partner",
            _ => "Pesanan selesai",
        });
    Ok(page(
        include_str!("visit.html")
            .replace("{{status}}", &escape(status))
            .replace("{{role}}", &escape(&voice.role))
            .replace("{{rows}}", &rows),
    ))
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
        // Kurung ganda dipakai sebagai penanda isi di halaman contoh.
        .replace("{{", "{ {")
}
