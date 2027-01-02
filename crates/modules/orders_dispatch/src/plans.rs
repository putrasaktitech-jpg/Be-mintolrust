//! Langganan rutin: pesanan berikutnya dibuat sendiri dari pesanan yang sudah selesai.

use catalog_pricing::{CartLine, find_services, promos::PromoChoice};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use shared::{AppError, AppResult, LatLng};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    discounts::DiscountChoice,
    intake::{IntakeAnswer, order_intake},
    notices::tell_customer_tx,
    placement::{PlaceOrder, PlacedLine, place_order},
    repo,
    schedule::{day_text, local_time},
    state_machine::VisitSlot,
};

/// Pesanan dibuat sekian hari sebelum jadwalnya.
const LEAD_DAYS: i64 = 3;
/// Jadwal yang gagal dipesan dicoba lagi pekan depan, tidak diam-diam berhenti.
const POSTPONE_DAYS: i64 = 7;
const RULE_MISSING: &str = "Pilihan interval tidak tersedia untuk layanan ini.";

/// Jasa yang bisa berulang: kode, jarak bawaan, dan pilihan jaraknya dalam hari.
#[rustfmt::skip]
const PLAN_RULES: [(&str, i32, &[i32]); 51] = [
    ("kebersihan_harian", 7, &[7, 14, 30]),
    ("kebersihan_instahelp", 7, &[7, 14, 30]),
    ("kebersihan_kantor", 7, &[7, 14, 30]),
    ("kebersihan_setrika", 7, &[7, 14, 30]),
    ("kebersihan_laundry", 7, &[7, 14]),
    ("kebersihan_kamar_mandi", 14, &[7, 14, 30]),
    ("kebersihan_sepatu_stroller", 30, &[30, 60, 90]),
    ("kebersihan_tungau", 30, &[30, 60, 90]),
    ("kebersihan_dapur", 90, &[30, 90, 180]),
    ("kebersihan_disinfeksi", 90, &[30, 90, 180]),
    ("kebersihan_sofa", 180, &[90, 180, 365]),
    ("kebersihan_kasur", 180, &[90, 180, 365]),
    ("kebersihan_karpet", 180, &[90, 180, 365]),
    ("kebersihan_cooker_hood", 180, &[90, 180]),
    ("kebersihan_organizing", 180, &[90, 180]),
    ("cuci", 90, &[30, 60, 90]),
    ("cuci_besar", 365, &[180, 365]),
    ("elektronik_cuci_mesin_cuci", 90, &[30, 90, 180]),
    ("elektronik_dispenser", 90, &[60, 90, 180]),
    ("pipa_filter_ro", 180, &[90, 180, 365]),
    ("elektronik_servis_water_heater", 180, &[180, 365]),
    ("elektronik_servis_kompor", 180, &[180, 365]),
    ("taman_potong_rumput", 14, &[7, 14, 30]),
    ("taman_pangkas", 30, &[30, 60, 90]),
    ("hama_kecoa_semut", 90, &[30, 90, 180]),
    ("hama_tikus", 90, &[30, 90, 180]),
    ("pipa_kuras_toren", 180, &[90, 180]),
    ("taman_talang", 180, &[90, 180]),
    ("hama_rayap", 365, &[180, 365]),
    ("pipa_sedot_wc", 730, &[365, 730, 1095]),
    ("kecantikan_creambath", 14, &[7, 14, 30]),
    ("kecantikan_manicure_pedicure", 14, &[14, 30]),
    ("pijat_badan", 14, &[7, 14, 30]),
    ("pijat_refleksi", 14, &[7, 14, 30]),
    ("pijat_hamil", 14, &[7, 14, 30]),
    ("pijat_bayi", 14, &[7, 14, 30]),
    ("kecantikan_nail_gel", 21, &[14, 21, 30]),
    ("kecantikan_potong_rambut", 30, &[21, 30, 60]),
    ("kecantikan_facial", 30, &[30, 45]),
    ("kecantikan_waxing", 30, &[21, 30, 45]),
    ("kesehatan_cek_dasar", 90, &[30, 90, 180]),
    ("cuci_kendaraan_mobil", 7, &[7, 14, 30]),
    ("cuci_kendaraan_interior", 90, &[90, 180]),
    ("cuci_kendaraan_poles", 180, &[180, 365]),
    ("otomotif_oli_mobil", 180, &[90, 180]),
    ("masak_harian", 7, &[7, 14]),
    ("masak_meal_prep", 7, &[7, 14]),
    ("hewan_jalan_anjing", 7, &[7]),
    ("hewan_potong_kuku", 21, &[14, 21, 30]),
    ("hewan_grooming_kucing", 30, &[30, 60, 90]),
    ("hewan_grooming_anjing", 30, &[21, 30, 60]),
];

const PLAN_COLUMNS: &str = "id, customer_id, source_order_id, last_order_id, service_code,
    variant_code, units, contact_name, address_line, address_note, access_note, district_code,
    lat, lng, visit_slot, interval_days, next_date";

#[derive(Debug, Clone, FromRow)]
pub struct ServicePlan {
    pub id: Uuid,
    pub customer_id: Uuid,
    pub source_order_id: Uuid,
    last_order_id: Uuid,
    pub service_code: String,
    variant_code: String,
    pub units: i32,
    contact_name: String,
    pub address_line: String,
    address_note: Option<String>,
    access_note: Option<String>,
    district_code: String,
    lat: Option<f64>,
    lng: Option<f64>,
    pub visit_slot: String,
    pub interval_days: i32,
    pub next_date: NaiveDate,
}

fn rule_of(service: &str) -> Option<(i32, &'static [i32])> {
    PLAN_RULES
        .iter()
        .find(|(code, ..)| *code == service)
        .map(|(_, default, options)| (*default, *options))
}

pub async fn create_plan(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
    interval_days: Option<i32>,
    now: DateTime<Utc>,
) -> AppResult<ServicePlan> {
    let order = repo::find_order_by_id(pool, order_id)
        .await?
        .filter(|o| o.customer_id == customer_id)
        .ok_or_else(|| AppError::NotFound("Pesanan tidak ditemukan.".to_owned()))?;
    let paid_at = order
        .paid_at
        .filter(|_| order.status == "COMPLETED")
        .ok_or_else(|| {
            AppError::Conflict("Jadwal berkala dibuat dari pesanan yang sudah selesai.".to_owned())
        })?;
    let (default, options) = rule_of(&order.service_code).ok_or_else(|| {
        AppError::Validation("Layanan ini belum mendukung jadwal berkala.".to_owned())
    })?;
    let interval = interval_days.unwrap_or(default);
    if !options.contains(&interval) {
        return Err(AppError::Validation(RULE_MISSING.to_owned()));
    }
    let slot = match VisitSlot::parse(&order.visit_slot)? {
        VisitSlot::Asap => VisitSlot::Pagi,
        slot => slot,
    };
    let (due, _) = local_time(
        paid_at + Duration::days(i64::from(interval)),
        &order.district_code,
    )?;
    let plan = sqlx::query_as(&format!(
        "INSERT INTO orders_dispatch.service_plans
             (customer_id, source_order_id, last_order_id, service_code, variant_code, units,
              contact_name, address_line, address_note, access_note, district_code, lat, lng,
              visit_slot, interval_days, next_date)
         VALUES ($1, $2, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (customer_id, service_code, district_code, address_line)
             WHERE cancelled_at IS NULL DO NOTHING
         RETURNING {PLAN_COLUMNS}"
    ))
    .bind(customer_id)
    .bind(order.id)
    .bind(&order.service_code)
    .bind(&order.variant_code)
    .bind(order.units)
    .bind(&order.contact_name)
    .bind(&order.address_line)
    .bind(&order.address_note)
    .bind(&order.access_note)
    .bind(&order.district_code)
    .bind(order.lat)
    .bind(order.lng)
    .bind(slot.as_str())
    .bind(interval)
    .bind(due.max(earliest_date(now, &order.district_code)?))
    .fetch_optional(pool)
    .await?;
    plan.ok_or_else(|| {
        AppError::Conflict("Layanan ini sudah punya jadwal berkala di alamat tersebut.".to_owned())
    })
}

fn earliest_date(now: DateTime<Utc>, district_code: &str) -> AppResult<NaiveDate> {
    let (today, _) = local_time(now, district_code)?;
    Ok(today + Duration::days(LEAD_DAYS + 1))
}

pub async fn list_plans(pool: &PgPool, customer_id: Uuid) -> AppResult<Vec<ServicePlan>> {
    let plans = sqlx::query_as(&format!(
        "SELECT {PLAN_COLUMNS} FROM orders_dispatch.service_plans
         WHERE customer_id = $1 AND cancelled_at IS NULL ORDER BY next_date"
    ))
    .bind(customer_id)
    .fetch_all(pool)
    .await?;
    Ok(plans)
}

async fn find_plan(pool: &PgPool, customer_id: Uuid, plan_id: Uuid) -> AppResult<ServicePlan> {
    sqlx::query_as(&format!(
        "SELECT {PLAN_COLUMNS} FROM orders_dispatch.service_plans
         WHERE id = $1 AND customer_id = $2 AND cancelled_at IS NULL"
    ))
    .bind(plan_id)
    .bind(customer_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(plan_missing)
}

fn plan_missing() -> AppError {
    AppError::NotFound("Jadwal berkala tidak ditemukan.".to_owned())
}

pub async fn cancel_plan(pool: &PgPool, customer_id: Uuid, plan_id: Uuid) -> AppResult<()> {
    let result = sqlx::query(
        "UPDATE orders_dispatch.service_plans SET cancelled_at = NOW()
         WHERE id = $1 AND customer_id = $2 AND cancelled_at IS NULL",
    )
    .bind(plan_id)
    .bind(customer_id)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(plan_missing());
    }
    Ok(())
}

/// Melewati satu kunjungan tanpa menghentikan langganannya.
pub async fn skip_plan(pool: &PgPool, customer_id: Uuid, plan_id: Uuid) -> AppResult<ServicePlan> {
    let plan = find_plan(pool, customer_id, plan_id).await?;
    let next = plan.next_date + Duration::days(i64::from(plan.interval_days));
    save_schedule(pool, &plan, plan.interval_days, next).await
}

pub async fn change_interval(
    pool: &PgPool,
    customer_id: Uuid,
    plan_id: Uuid,
    interval_days: i32,
    now: DateTime<Utc>,
) -> AppResult<ServicePlan> {
    let plan = find_plan(pool, customer_id, plan_id).await?;
    if !rule_of(&plan.service_code).is_some_and(|(_, options)| options.contains(&interval_days)) {
        return Err(AppError::Validation(RULE_MISSING.to_owned()));
    }
    let shifted = plan.next_date + Duration::days(i64::from(interval_days - plan.interval_days));
    let next = shifted.max(earliest_date(now, &plan.district_code)?);
    save_schedule(pool, &plan, interval_days, next).await
}

/// Hanya bila jadwalnya belum berubah sejak dibaca, supaya dua permintaan tidak saling menimpa.
async fn save_schedule(
    pool: &PgPool,
    plan: &ServicePlan,
    interval_days: i32,
    next_date: NaiveDate,
) -> AppResult<ServicePlan> {
    sqlx::query_as(&format!(
        "UPDATE orders_dispatch.service_plans SET interval_days = $3, next_date = $4
         WHERE id = $1 AND next_date = $2 AND cancelled_at IS NULL RETURNING {PLAN_COLUMNS}"
    ))
    .bind(plan.id)
    .bind(plan.next_date)
    .bind(interval_days)
    .bind(next_date)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Conflict("Jadwalnya baru saja berubah. Muat ulang, ya.".to_owned()))
}

/// Membuat pesanan untuk jadwal yang tinggal tiga hari. Satu jadwal yang gagal tidak menahan
/// yang lain.
pub async fn sweep_plans(pool: &PgPool, now: DateTime<Utc>) -> AppResult<u32> {
    let plans: Vec<ServicePlan> = sqlx::query_as(&format!(
        "SELECT {PLAN_COLUMNS} FROM orders_dispatch.service_plans
         WHERE cancelled_at IS NULL AND next_date <= $1 ORDER BY next_date LIMIT 200"
    ))
    .bind(now.date_naive() + Duration::days(LEAD_DAYS + 1))
    .fetch_all(pool)
    .await?;
    let mut created = 0;
    for plan in plans {
        match run_plan(pool, &plan, now).await {
            Ok(true) => created += 1,
            Ok(false) => {}
            Err(err) => tracing::error!(plan_id = %plan.id, error = %err, "langganan rutin gagal"),
        }
    }
    Ok(created)
}

pub async fn run_plan(pool: &PgPool, plan: &ServicePlan, now: DateTime<Utc>) -> AppResult<bool> {
    let (today, _) = local_time(now, &plan.district_code)?;
    if plan.next_date > today + Duration::days(LEAD_DAYS) {
        return Ok(false);
    }
    let visit_date = plan.next_date.max(today + Duration::days(1));
    let next = visit_date + Duration::days(i64::from(plan.interval_days));
    // Digeser sebelum memesan, supaya dua worker tidak membuat pesanan kembar.
    let plan = match save_schedule(pool, plan, plan.interval_days, next).await {
        Ok(claimed) => ServicePlan {
            last_order_id: plan.last_order_id,
            ..claimed
        },
        Err(AppError::Conflict(_)) => return Ok(false),
        Err(err) => return Err(err),
    };
    let codes = [plan.service_code.clone()];
    let name = find_services(pool, &codes)
        .await?
        .remove(&plan.service_code)
        .map_or_else(|| plan.service_code.clone(), |s| s.name);
    match place_plan_order(pool, &plan, &name, visit_date).await {
        Ok(order_id) => {
            let slot = VisitSlot::parse(&plan.visit_slot)?;
            let mut tx = pool.begin().await?;
            sqlx::query(
                "UPDATE orders_dispatch.service_plans SET last_order_id = $2 WHERE id = $1",
            )
            .bind(plan.id)
            .bind(order_id)
            .execute(&mut *tx)
            .await?;
            tell_customer_tx(
                &mut tx,
                plan.customer_id,
                &format!("Jadwal berkala {name}"),
                &format!(
                    "{}, {}. Bisa diubah sekali atau batal gratis.",
                    day_text(visit_date),
                    slot.window()
                ),
                serde_json::json!({ "type": "order", "orderId": order_id }),
            )
            .await?;
            tx.commit().await?;
            Ok(true)
        }
        Err(err) => {
            let later = visit_date + Duration::days(POSTPONE_DAYS);
            save_schedule(pool, &plan, plan.interval_days, later).await?;
            let (status, _) = err.status_and_code();
            if status.is_client_error() {
                tracing::warn!(plan_id = %plan.id, error = %err, "langganan rutin ditunda sepekan");
                Ok(false)
            } else {
                Err(err)
            }
        }
    }
}

async fn place_plan_order(
    pool: &PgPool,
    plan: &ServicePlan,
    service_name: &str,
    visit_date: NaiveDate,
) -> AppResult<Uuid> {
    let last = repo::find_order_by_id(pool, plan.last_order_id).await?;
    let last_gender = last.as_ref().and_then(|o| o.partner_gender.clone());
    let intake = last.as_ref().map(order_intake).unwrap_or_default();
    let order = place_order(
        pool,
        plan.customer_id,
        &PlaceOrder {
            main: PlacedLine {
                line: CartLine {
                    service: plan.service_code.clone(),
                    variant: plan.variant_code.clone(),
                    units: plan.units,
                },
                intake: intake
                    .into_iter()
                    .map(|answer| IntakeAnswer {
                        id: answer.id,
                        value: answer.value,
                        upload_id: None,
                    })
                    .collect(),
            },
            items: Vec::new(),
            contact_name: plan.contact_name.clone(),
            address_line: plan.address_line.clone(),
            address_note: plan.address_note.clone(),
            access_note: plan.access_note.clone(),
            district_code: plan.district_code.clone(),
            location: plan.lat.zip(plan.lng).map(|(lat, lng)| LatLng { lat, lng }),
            notes: Some(format!("Jadwal berkala {service_name}")),
            visit: Some((visit_date, VisitSlot::parse(&plan.visit_slot)?)),
            preferred_mitra_id: last.and_then(|o| o.mitra_id),
            partner_gender: last_gender,
            destination: None,
            payment_method: None,
            from_plan: true,
            discount: DiscountChoice {
                promo: PromoChoice {
                    promo_id: None,
                    is_auto: true,
                },
                use_points: false,
            },
            group_code: None,
            delegate_code_to_host: false,
        },
    )
    .await?;
    Ok(order.id)
}
