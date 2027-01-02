//! Pesanan dari aplikasi. Aturan dan urutan penolakannya sama dengan `krayo-api`.

use std::collections::HashMap;

use axum::http::StatusCode;
use catalog_pricing::{
    CartLine, CartQuote, ServiceInfo, find_services, quote_cart,
    rewards::is_gold,
    wilayah::{self, DistrictPlace},
};
use chrono::{NaiveDate, Utc};
use partner::{PartnerNeed, is_category_served};
use shared::{AppError, AppResult, LatLng, Rupiah};
use sqlx::{PgPool, Postgres, Transaction};
use trust_ops::{UploadPurpose, require_owned_upload};
use uuid::Uuid;

use crate::{
    discounts::{DiscountChoice, load_promo_account, promo_draft, take_discount_tx},
    dispatch::top_up_offers,
    groups::{JoinRequest, find_group_by_code, join_tx, share_discount_tx},
    intake::{IntakeAnswer, IntakeRecord, OrderItem, check_intake, keep_valid_answers},
    pool::list_visit_options,
    repo::{self, ActiveOrderRow, NewOrderInsert, OrderRow},
    schedule::{compute_search_expiry, ensure_visit_bookable, local_time},
    service::{ensure_customer_may_order, generate_order_code, generate_start_code},
    state_machine::VisitSlot,
};

const FEMALE: &str = "P";
/// Selalu dikerjakan mitra perempuan.
const WOMEN_ONLY_SERVICES: [&str; 11] = [
    "pijat_hamil",
    "pijat_pasca_melahirkan",
    "pijat_bayi",
    "kecantikan_creambath",
    "kecantikan_tata_rambut",
    "kecantikan_manicure_pedicure",
    "kecantikan_nail_gel",
    "kecantikan_facial",
    "kecantikan_waxing",
    "kecantikan_rias_acara",
    "pengasuhan_bayi",
];
/// Butuh e-KTP pelanggan yang sudah diverifikasi.
const IDENTITY_CATEGORIES: [&str; 3] = ["pijat", "pengasuhan", "masak"];
const IDENTITY_SERVICES: [&str; 6] = [
    "kecantikan_facial",
    "kecantikan_waxing",
    "kunci_buka_rumah",
    "kunci_buka_mobil",
    "kunci_brankas",
    "kunci_motor",
];

#[derive(Debug, Clone)]
pub struct PlacedLine {
    pub line: CartLine,
    pub intake: Vec<IntakeAnswer>,
}

#[derive(Debug, Clone)]
pub struct PlacedDestination {
    pub address_line: String,
    pub address_note: Option<String>,
    pub district_code: String,
    pub location: Option<LatLng>,
}

#[derive(Debug, Clone)]
pub struct PlaceOrder {
    pub main: PlacedLine,
    pub items: Vec<PlacedLine>,
    pub contact_name: String,
    pub address_line: String,
    pub address_note: Option<String>,
    pub access_note: Option<String>,
    pub district_code: String,
    pub location: Option<LatLng>,
    pub notes: Option<String>,
    /// `None` = secepatnya.
    pub visit: Option<(NaiveDate, VisitSlot)>,
    pub preferred_mitra_id: Option<Uuid>,
    /// `L` atau `P`.
    pub partner_gender: Option<String>,
    pub destination: Option<PlacedDestination>,
    pub payment_method: Option<String>,
    /// Dibuat dari langganan rutin, bukan oleh pelanggan yang sedang membuka aplikasi.
    pub from_plan: bool,
    pub discount: DiscountChoice,
    /// Kode pesan bareng; jadwalnya mengikuti grup.
    pub group_code: Option<String>,
    pub delegate_code_to_host: bool,
}

/// Harga satu kunjungan beserta keterangan jasa yang dipakai.
pub async fn quote_visit(
    pool: &PgPool,
    main: &CartLine,
    items: &[CartLine],
) -> AppResult<(CartQuote, HashMap<String, ServiceInfo>)> {
    let codes: Vec<String> = std::iter::once(main)
        .chain(items)
        .map(|line| line.service.clone())
        .collect();
    let services = find_services(pool, &codes).await?;
    let quote = quote_cart(&services, main, items)?;
    Ok((quote, services))
}

pub async fn place_order(
    pool: &PgPool,
    customer_id: Uuid,
    input: &PlaceOrder,
) -> AppResult<OrderRow> {
    let extra_lines: Vec<CartLine> = input.items.iter().map(|i| i.line.clone()).collect();
    let (quote, services) = quote_visit(pool, &input.main.line, &extra_lines).await?;
    let service = services
        .get(&quote.main.service)
        .ok_or_else(|| AppError::Internal("Layanan hilang setelah dihitung.".to_owned()))?;
    let place = find_place(&input.district_code, "Kecamatan tidak ditemukan.")?;

    let mut items = Vec::with_capacity(quote.items.len());
    for (line, answers) in quote.items.iter().zip(&input.items) {
        let fields = services.get(&line.service);
        let intake = check_intake(fields.map_or(&[], |s| &s.intake), &answers.intake).map_err(
            |err| match (err, fields) {
                (AppError::Validation(message), Some(s)) => {
                    AppError::Validation(format!("{}: {message}", s.name))
                }
                (err, _) => err,
            },
        )?;
        require_photos(pool, customer_id, &intake).await?;
        items.push(OrderItem {
            line: line.clone(),
            intake,
        });
    }
    let destination = if services.values().any(|s| s.needs_destination) {
        Some(check_destination(input.destination.as_ref())?)
    } else {
        None
    };
    let intake = if input.from_plan {
        keep_valid_answers(&service.intake, &input.main.intake)
    } else {
        check_intake(&service.intake, &input.main.intake)?
    };
    require_photos(pool, customer_id, &intake).await?;

    if !is_category_served(pool, &service.category, &place.district.code).await? {
        return Err(AppError::Conflict(
            "Belum ada partner untuk jasa ini di kotamu. Coba lagi nanti, ya.".to_owned(),
        ));
    }
    if input.location.is_some_and(|p| !p.is_in_indonesia()) {
        return Err(AppError::Validation(
            "Titik lokasi di luar Indonesia.".to_owned(),
        ));
    }
    let now = Utc::now();
    let (today, _) = local_time(now, &place.district.code)?;
    let group = match &input.group_code {
        Some(code) => Some(find_group_by_code(pool, code).await?),
        None => None,
    };
    let (visit_date, visit_slot) = match &group {
        Some(group) => (group.visit_date, VisitSlot::parse(&group.visit_slot)?),
        None => input.visit.unwrap_or((today, VisitSlot::Asap)),
    };
    ensure_visit_bookable(visit_date, visit_slot, &place.district.code, now)?;

    let codes: Vec<&str> = services.keys().map(String::as_str).collect();
    if IDENTITY_CATEGORIES.contains(&service.category.as_str())
        || codes.iter().any(|c| IDENTITY_SERVICES.contains(c))
    {
        // Verifikasi e-KTP pelanggan belum ada di server ini, jadi jasanya belum bisa dipesan.
        return Err(AppError::Coded {
            status: StatusCode::FORBIDDEN,
            code: "KYC_REQUIRED",
            message: "Verifikasi e-KTP (KYC) diperlukan satu kali sebelum memesan layanan ini demi keamanan bersama."
                .to_owned(),
        });
    }
    let partner_gender = if codes.iter().any(|c| WOMEN_ONLY_SERVICES.contains(c)) {
        Some(FEMALE.to_owned())
    } else {
        input
            .partner_gender
            .clone()
            .filter(|_| service.has_gender_choice)
    };

    let visit = WantedVisit {
        service: &quote.main.service,
        address_line: &input.address_line,
        district_code: &place.district.code,
        date: visit_date,
        slot: visit_slot,
    };
    // Diperiksa lebih dulu di luar transaksi pembuatan, karena mencari jam kosong cukup lama.
    let mut tx = pool.begin().await?;
    ensure_new_visit_tx(&mut tx, customer_id, &visit).await?;
    tx.commit().await?;
    let need = PartnerNeed {
        category: &service.category,
        service: &quote.main.service,
        variant: &quote.main.variant,
        district_code: &place.district.code,
        location: input.location,
        gender: partner_gender.as_deref(),
        customer_id,
    };
    if !input.from_plan && group.is_none() {
        ensure_visit_available(pool, &need, None, visit_date, visit_slot).await?;
    }

    let account = load_promo_account(pool, customer_id).await?;
    let draft = promo_draft(
        pool,
        &quote,
        service,
        visit_slot,
        Some(&place.district.code),
        input.from_plan,
    )
    .await?;
    let top_rated_first = is_gold(pool, customer_id).await?;
    let order_id = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    ensure_new_visit_tx(&mut tx, customer_id, &visit).await?;
    let units = quote.main.units + quote.items.iter().map(|i| i.units).sum::<i32>();
    let joined = match &group {
        Some(group) => {
            let request = JoinRequest {
                customer_id,
                category: &service.category,
                district_code: &place.district.code,
                units,
                location: input.location,
            };
            Some(join_tx(&mut tx, group.id, &request, now).await?)
        }
        None => None,
    };
    let discount = take_discount_tx(
        &mut tx,
        &account,
        &input.discount,
        &draft,
        &quote,
        order_id,
        now,
    )
    .await?;
    let money = &quote.breakdown;
    let mut order = repo::insert_order_with_outbox_tx(
        &mut tx,
        &NewOrderInsert {
            id: order_id,
            code: generate_order_code(),
            customer_id,
            preferred_mitra_id: input
                .preferred_mitra_id
                .or(joined.as_ref().and_then(|j| j.mitra_id)),
            group_id: group.as_ref().map(|g| g.id),
            stop_sequence: joined.as_ref().map(|j| j.stop_sequence),
            delegate_code_to_host: group.is_some() && input.delegate_code_to_host,
            service_code: quote.main.service.clone(),
            variant_code: quote.main.variant.clone(),
            units: quote.main.units,
            price_per_unit_rp: quote.main.price_per_unit,
            items_json: to_json(&items)?,
            subtotal_rp: money.subtotal.as_i64(),
            app_fee_rp: money.app_fee.as_i64(),
            partner_commission_rp: money.partner_commission.as_i64(),
            promo_discount_rp: discount.amount_rp,
            discount_kind: discount.kind.map(str::to_owned),
            discount_label: discount.label,
            top_rated_first,
            locked_total_rp: money
                .locked_total
                .checked_sub(Rupiah(discount.amount_rp))?
                .as_i64(),
            mitra_share_rp: money.mitra_share.as_i64(),
            start_code_4digit: generate_start_code(),
            area_label: area_label(&place),
            district_code: place.district.code.clone(),
            location: input.location,
            contact_name: input.contact_name.clone(),
            address_line: input.address_line.clone(),
            address_note: input.address_note.clone(),
            access_note: input.access_note.clone(),
            notes: input.notes.clone(),
            payment_method: input.payment_method.clone(),
            dest_address_line: destination.as_ref().map(|(d, _)| d.address_line.clone()),
            dest_address_note: destination
                .as_ref()
                .and_then(|(d, _)| d.address_note.clone()),
            dest_district_code: destination.as_ref().map(|(_, p)| p.district.code.clone()),
            dest_area_label: destination.as_ref().map(|(_, p)| area_label(p)),
            dest_location: destination.as_ref().and_then(|(d, _)| d.location),
            visit_date,
            visit_slot: visit_slot.as_str().to_owned(),
            search_expires_at: compute_search_expiry(
                visit_date,
                visit_slot,
                &place.district.code,
                now,
            )?,
            partner_gender,
            recipient_relation: None,
            intake_json: to_json(&intake)?,
        },
    )
    .await?;
    if let Some(group) = &group {
        share_discount_tx(&mut tx, group.id).await?;
        order = repo::lock_order_tx(&mut tx, order.id).await?;
    }
    tx.commit().await?;

    // Bila gagal di sini, `mintol-worker` mencari ulang mitra untuk pesanan ini.
    if let Err(err) = top_up_offers(pool, order.id).await {
        tracing::error!(order_id = %order.id, error = %err, "penawaran pertama gagal");
    }
    Ok(order)
}

/// Jam yang dipilih masih ada mitranya; aplikasi membuka pilihan jam lagi untuk kode `VISIT_FULL`.
pub async fn ensure_visit_available(
    pool: &PgPool,
    need: &PartnerNeed<'_>,
    except_order: Option<Uuid>,
    date: NaiveDate,
    slot: VisitSlot,
) -> AppResult<()> {
    let options = list_visit_options(pool, need, except_order, Utc::now()).await?;
    if options.is_available(date, slot) {
        return Ok(());
    }
    Err(AppError::Coded {
        status: StatusCode::CONFLICT,
        code: "VISIT_FULL",
        message: if slot == VisitSlot::Asap {
            "Belum ada partner yang siap sekarang. Pilih jam kunjungan, ya."
        } else {
            "Jam itu baru saja penuh. Pilih jam lain, ya."
        }
        .to_owned(),
    })
}

async fn require_photos(
    pool: &PgPool,
    customer_id: Uuid,
    intake: &[IntakeRecord],
) -> AppResult<()> {
    for media_id in intake.iter().filter_map(|r| r.upload_id) {
        require_owned_upload(
            pool,
            customer_id,
            media_id,
            UploadPurpose::OrderIntake,
            None,
        )
        .await?;
    }
    Ok(())
}

fn check_destination(
    destination: Option<&PlacedDestination>,
) -> AppResult<(PlacedDestination, DistrictPlace)> {
    let destination =
        destination.ok_or_else(|| AppError::Validation("Isi alamat tujuan dulu.".to_owned()))?;
    let place = find_place(
        &destination.district_code,
        "Kecamatan tujuan tidak ditemukan.",
    )?;
    if destination.location.is_some_and(|p| !p.is_in_indonesia()) {
        return Err(AppError::Validation(
            "Titik tujuan di luar Indonesia.".to_owned(),
        ));
    }
    Ok((destination.clone(), place))
}

fn find_place(district_code: &str, missing: &str) -> AppResult<DistrictPlace> {
    wilayah::find_district(district_code)?.ok_or_else(|| AppError::Validation(missing.to_owned()))
}

fn area_label(place: &DistrictPlace) -> String {
    format!("{}, {}", place.district.name, place.regency.name)
}

fn to_json<T: serde::Serialize>(value: &T) -> AppResult<serde_json::Value> {
    serde_json::to_value(value)
        .map_err(|err| AppError::Internal(format!("Data pesanan gagal disusun: {err}")))
}

struct WantedVisit<'a> {
    service: &'a str,
    address_line: &'a str,
    district_code: &'a str,
    date: NaiveDate,
    slot: VisitSlot,
}

/// Pelanggan boleh memesan, dan ini bukan pesanan kembar karena tombolnya ditekan dua kali.
async fn ensure_new_visit_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
    visit: &WantedVisit<'_>,
) -> AppResult<()> {
    repo::lock_customer_tx(tx, customer_id).await?;
    let active = ensure_customer_may_order(tx, customer_id).await?;
    match active.iter().find(|o| is_same_visit(o, visit)) {
        Some(twin) => Err(AppError::Conflict(format!(
            "Kamu sudah punya pesanan ini ({}). Pilih jadwal lain kalau ini kunjungan berbeda.",
            twin.code
        ))),
        None => Ok(()),
    }
}

fn is_same_visit(order: &ActiveOrderRow, visit: &WantedVisit<'_>) -> bool {
    order.service_code == visit.service
        && order.district_code == visit.district_code
        && order.visit_slot == visit.slot.as_str()
        && (visit.slot == VisitSlot::Asap || order.visit_date == visit.date)
        && plain_words(&order.address_line) == plain_words(visit.address_line)
}

fn plain_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_visit_is_recognised_despite_punctuation() {
        let date = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        let order = ActiveOrderRow {
            code: "MTL-1".to_owned(),
            status: "SEARCHING".to_owned(),
            service_code: "cuci".to_owned(),
            address_line: "Jl. Tebet Barat No. 8".to_owned(),
            district_code: "31.74.01".to_owned(),
            visit_date: date,
            visit_slot: "PAGI".to_owned(),
        };
        let same = |service: &str, address: &str, slot| {
            is_same_visit(
                &order,
                &WantedVisit {
                    service,
                    address_line: address,
                    district_code: "31.74.01",
                    date,
                    slot,
                },
            )
        };
        assert!(same("cuci", "jl tebet barat no 8", VisitSlot::Pagi));
        assert!(!same("cuci", "jl tebet barat no 8", VisitSlot::Sore));
        assert!(!same("cuci", "Jl. Kantor 1", VisitSlot::Pagi));
        assert!(!same("cek", "Jl. Tebet Barat No. 8", VisitSlot::Pagi));
    }
}
