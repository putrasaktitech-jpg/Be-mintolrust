//! Yang dilakukan pelanggan atas pesanannya sendiri di aplikasi, di luar memesan dan membayar.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use sqlx::PgPool;
use trust_ops::{insert_outbox_event_tx, open_support_ticket_tx};
use uuid::Uuid;

use crate::{
    partner_quality::review_service,
    repo::{self, ORDER_COLUMNS, OrderRow},
    schedule::VISIT_SLOTS,
    state_machine::VisitSlot,
};

const HISTORY_PAGE: i64 = 20;
const RECENT_LIMIT: i64 = 50;
const DEMAND_HISTORY_DAYS: i32 = 60;
const POPULAR_MIN_ORDERS: i64 = 5;
const POPULAR_LIMIT: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderGroup {
    Active,
    Completed,
    Cancelled,
}

impl OrderGroup {
    const fn statuses(self) -> &'static [&'static str] {
        match self {
            Self::Active => &[
                "SEARCHING",
                "ASSIGNED",
                "ON_THE_WAY",
                "ARRIVED",
                "IN_PROGRESS",
                "AWAITING_PAYMENT",
            ],
            Self::Completed => &["COMPLETED"],
            Self::Cancelled => &["CANCELLED", "EXPIRED"],
        }
    }
}

/// Pesanan orang lain dijawab sama dengan pesanan yang tidak ada.
pub async fn find_customer_order(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
) -> AppResult<OrderRow> {
    repo::find_order_by_id(pool, order_id)
        .await?
        .filter(|order| order.customer_id == customer_id)
        .ok_or_else(|| AppError::NotFound("Pesanan tidak ditemukan.".to_owned()))
}

pub async fn list_orders(
    pool: &PgPool,
    customer_id: Uuid,
    group: Option<OrderGroup>,
    before: Option<DateTime<Utc>>,
) -> AppResult<Vec<OrderRow>> {
    let is_paged = group.is_some() || before.is_some();
    let rows = sqlx::query_as(&format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders
         WHERE customer_id = $1
           AND ($2::text[] IS NULL OR status = ANY($2))
           AND ($3::timestamptz IS NULL OR created_at < $3)
         ORDER BY created_at DESC LIMIT $4"
    ))
    .bind(customer_id)
    .bind(group.map(OrderGroup::statuses))
    .bind(before)
    .bind(if is_paged { HISTORY_PAGE } else { RECENT_LIMIT })
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn is_cancel_waiver_available(pool: &PgPool, customer_id: Uuid) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    repo::cancel_waiver_available_tx(&mut tx, customer_id).await
}

/// Pelanggan menyatakan pekerjaan beres saat mitra belum menutupnya.
pub async fn confirm_done(pool: &PgPool, customer_id: Uuid, order_id: Uuid) -> AppResult<()> {
    find_customer_order(pool, customer_id, order_id).await?;
    let mut tx = pool.begin().await?;
    let mitra_id: Option<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE orders_dispatch.orders
         SET customer_confirmed_done_at = NOW(), updated_at = NOW()
         WHERE id = $1 AND customer_id = $2 AND status = 'IN_PROGRESS'
         RETURNING mitra_id",
    )
    .bind(order_id)
    .bind(customer_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(mitra_id) = mitra_id else {
        return Err(AppError::Conflict(
            "Konfirmasi selesai hanya berlaku saat pekerjaan sedang berlangsung.".to_owned(),
        ));
    };
    insert_outbox_event_tx(
        &mut tx,
        "CUSTOMER_CONFIRMED_DONE",
        "HIGH",
        &serde_json::json!({ "order_id": order_id, "mitra_id": mitra_id }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub struct ResultQuestion {
    pub id: &'static str,
    pub text: &'static str,
    expected: bool,
}

const fn question(id: &'static str, text: &'static str, expected: bool) -> ResultQuestion {
    ResultQuestion { id, text, expected }
}

/// Jasa yang menyangkut orang tidak meninggalkan hasil yang bisa dicoba, jadi pertanyaannya beda.
#[must_use]
pub fn result_questions(is_about_people: bool) -> [ResultQuestion; 3] {
    let (result, manners) = if is_about_people {
        (
            "Layanan berjalan sesuai yang kamu pesan?",
            "Partner bersikap sopan dan menjaga batas?",
        )
    } else {
        (
            "Hasil pekerjaan sudah dicoba atau ditunjukkan di depan kamu?",
            "Area kerja sudah dirapikan kembali?",
        )
    };
    [
        question("hasil", result, true),
        question("rapi", manners, true),
        question(
            "tunai",
            "Partner meminta bayaran atau tip di luar aplikasi?",
            false,
        ),
    ]
}

#[derive(Debug, Serialize, Deserialize)]
struct ResultCheck {
    answers: BTreeMap<String, bool>,
    problems: Vec<String>,
    at: DateTime<Utc>,
}

#[must_use]
pub fn has_result_check(order: &OrderRow) -> bool {
    order
        .customer_check_json
        .as_ref()
        .is_some_and(|check| check.get("answers").is_some())
}

/// Sekali per pesanan. Jawaban yang tidak sesuai standar membuka laporan ke tim Bantuan.
pub async fn submit_result_check(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
    is_about_people: bool,
    answers: &HashMap<String, bool>,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let order = repo::lock_order_tx(&mut tx, order_id).await?;
    if order.customer_id != customer_id {
        return Err(AppError::NotFound("Pesanan tidak ditemukan.".to_owned()));
    }
    if !matches!(order.status.as_str(), "AWAITING_PAYMENT" | "COMPLETED") {
        return Err(AppError::Conflict(
            "Konfirmasi hasil diisi setelah selesai dikerjakan.".to_owned(),
        ));
    }
    if has_result_check(&order) {
        return Err(AppError::Conflict(
            "Konfirmasi hasil sudah dikirim.".to_owned(),
        ));
    }
    let mut check = ResultCheck {
        answers: BTreeMap::new(),
        problems: Vec::new(),
        at: Utc::now(),
    };
    for q in result_questions(is_about_people) {
        let answer = *answers
            .get(q.id)
            .ok_or_else(|| AppError::Validation("Jawab semua pertanyaan dulu.".to_owned()))?;
        if answer != q.expected {
            let said = if answer { "Ya" } else { "Tidak" };
            check.problems.push(format!("{} {said}", q.text));
        }
        check.answers.insert(q.id.to_owned(), answer);
    }
    let saved = serde_json::to_value(&check)
        .map_err(|err| AppError::Internal(format!("Konfirmasi hasil gagal disusun: {err}")))?;
    sqlx::query(
        "UPDATE orders_dispatch.orders SET customer_check_json = $2, updated_at = NOW()
         WHERE id = $1",
    )
    .bind(order_id)
    .bind(saved)
    .execute(&mut *tx)
    .await?;
    if !check.problems.is_empty() {
        let subject = format!(
            "Konfirmasi hasil {} tidak sesuai standar:\n- {}",
            order.code,
            check.problems.join("\n- ")
        );
        open_support_ticket_tx(
            &mut tx,
            customer_id,
            "customer",
            Some(order_id),
            "TEKNISI",
            &subject,
        )
        .await?;
    }
    tx.commit().await?;
    if let Some(mitra_id) = order.mitra_id
        && let Err(err) = review_service(pool, mitra_id, &order.service_code).await
    {
        tracing::error!(%mitra_id, error = %err, "penilaian mutu mitra gagal");
    }
    Ok(())
}

/// Jumlah pesanan yang mendapat mitra per slot dalam 60 hari terakhir di kecamatan ini.
pub async fn count_assigned_by_slot(
    pool: &PgPool,
    district_code: &str,
) -> AppResult<HashMap<String, i64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT visit_slot, COUNT(*) FROM orders_dispatch.orders
         WHERE district_code = $1 AND assigned_at IS NOT NULL AND visit_slot <> 'ASAP'
           AND created_at > NOW() - make_interval(days => $2)
         GROUP BY visit_slot",
    )
    .bind(district_code)
    .bind(DEMAND_HISTORY_DAYS)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Jasa yang paling sering dipesan di kecamatan ini; kosong bila datanya belum cukup untuk
/// disebut populer.
pub async fn list_popular_services(pool: &PgPool, district_code: &str) -> AppResult<Vec<String>> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT service_code, COUNT(*) FROM orders_dispatch.orders
         WHERE district_code = $1 AND status NOT IN ('CANCELLED', 'EXPIRED')
           AND created_at > NOW() - make_interval(days => $2)
         GROUP BY service_code ORDER BY COUNT(*) DESC, service_code",
    )
    .bind(district_code)
    .bind(DEMAND_HISTORY_DAYS)
    .fetch_all(pool)
    .await?;
    if rows.iter().map(|(_, count)| count).sum::<i64>() < POPULAR_MIN_ORDERS {
        return Ok(Vec::new());
    }
    Ok(rows
        .into_iter()
        .take(POPULAR_LIMIT)
        .map(|(service, _)| service)
        .collect())
}

/// Seberapa mudah mendapat mitra di jam itu, dan apakah jam itu sedang sepi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotHint {
    pub slot: VisitSlot,
    pub level: &'static str,
    pub is_quiet: bool,
}

const QUIET_MIN_HISTORY: i64 = 6;

/// Label bantuan memilih jam, sengaja kasar dan bukan janji. Tanpa mitra aktif tidak ada jam
/// sepi, supaya pelanggan tidak diarahkan ke jam yang tidak terlayani.
#[must_use]
pub fn slot_hints(active_partners: i64, assigned: &HashMap<String, i64>) -> Vec<SlotHint> {
    let count = |slot: VisitSlot| assigned.get(slot.as_str()).copied().unwrap_or(0);
    let total: i64 = VISIT_SLOTS.iter().map(|s| count(*s)).sum();
    let busiest = VISIT_SLOTS.iter().map(|s| count(*s)).max().unwrap_or(0);
    VISIT_SLOTS
        .iter()
        .map(|&slot| SlotHint {
            slot,
            level: match (active_partners, count(slot)) {
                (0, _) => "jarang",
                (partners, done) if partners >= 3 || done >= 3 => "cepat",
                (partners, done) if partners >= 2 || done >= 1 => "biasa",
                _ => "jarang",
            },
            is_quiet: active_partners > 0
                && if total < QUIET_MIN_HISTORY {
                    slot == VisitSlot::Siang
                } else {
                    count(slot) * 2 <= busiest
                },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_need_partners_and_enough_history() {
        let quiet = |partners, counts: &[(&str, i64)]| -> Vec<VisitSlot> {
            let assigned = counts.iter().map(|(s, n)| ((*s).to_owned(), *n)).collect();
            slot_hints(partners, &assigned)
                .into_iter()
                .filter(|h| h.is_quiet)
                .map(|h| h.slot)
                .collect()
        };
        assert!(quiet(0, &[("PAGI", 10)]).is_empty());
        assert_eq!(quiet(1, &[("PAGI", 2)]), vec![VisitSlot::Siang]);
        assert_eq!(
            quiet(1, &[("PAGI", 10), ("SIANG", 6), ("SORE", 5), ("MALAM", 9)]),
            vec![VisitSlot::Sore]
        );
    }
}
