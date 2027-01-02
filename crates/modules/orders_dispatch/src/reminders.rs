//! Catatan rumah pelanggan, pengingat servis berkala, dan sapaan untuk yang lama tidak memesan.

use std::collections::BTreeMap;

use catalog_pricing::{
    ServiceInfo, list_open_services,
    promos::{ExpiringVoucher, list_expiring_vouchers},
};
use chrono::{DateTime, Duration, FixedOffset, Timelike, Utc};
use serde::Serialize;
use serde_json::json;
use shared::{AppError, AppResult, Rupiah};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::notices::tell_customer_tx;

const MONTH_DAYS: i64 = 30;
/// Pengingat jasa yang sama paling sering sebulan sekali.
const SAME_SERVICE_GAP_DAYS: i64 = 30;
/// Semua pengingat servis untuk satu pelanggan paling sering sepekan sekali.
const ANY_SERVICE_GAP_DAYS: i64 = 7;
const WINBACK_DAYS: i64 = 45;
const WINBACK: &str = "winback_45d";
const WIB_SECONDS: i32 = 7 * 3600;
/// Kunci bersama semua worker, supaya satu pelanggan tidak diingatkan dua kali.
const SWEEP_LOCK: i64 = 720_241;

const BUSY: &str = "EXISTS (SELECT 1 FROM orders_dispatch.orders o
    WHERE o.customer_id = last.customer_id
      AND o.status NOT IN ('COMPLETED', 'CANCELLED', 'EXPIRED'))";

#[derive(Debug, Clone, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct HomeItem {
    #[sqlx(rename = "service_code")]
    pub service: String,
    pub units: i32,
    pub last_done_at: Option<DateTime<Utc>>,
}

/// Jasa yang diingatkan, beserta semua jasa yang menyetel ulang hitungannya.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RemindGroup {
    service: String,
    name: String,
    days: i64,
    why: String,
    members: Vec<String>,
}

fn remind_groups(services: &[ServiceInfo]) -> Vec<RemindGroup> {
    let mut groups: BTreeMap<String, RemindGroup> = BTreeMap::new();
    for service in services {
        let Some(own) = &service.details.remind else {
            continue;
        };
        let code = own.service.as_ref().unwrap_or(&service.code);
        let offered = services.iter().find(|s| s.code == *code);
        let rule = offered
            .and_then(|s| s.details.remind.as_ref())
            .unwrap_or(own);
        groups
            .entry(code.clone())
            .or_insert_with(|| RemindGroup {
                service: code.clone(),
                name: offered.map_or(&service.name, |s| &s.name).clone(),
                days: rule.days,
                why: rule.why.clone(),
                members: Vec::new(),
            })
            .members
            .push(service.code.clone());
    }
    groups.into_values().collect()
}

fn reminder_kind(service: &str) -> String {
    format!("berkala:{service}")
}

fn since_text(days: i64) -> String {
    match days {
        30 => "Sudah sebulan".to_owned(),
        365 => "Sudah setahun".to_owned(),
        d if d % MONTH_DAYS == 0 => format!("Sudah {} bulan", d / MONTH_DAYS),
        d => format!("Sudah {d} hari"),
    }
}

fn lower_first(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(letters).collect()
    })
}

pub async fn list_home_items(pool: &PgPool, customer_id: Uuid) -> AppResult<Vec<HomeItem>> {
    let items = sqlx::query_as(
        "SELECT service_code, units, last_done_at FROM orders_dispatch.home_items
         WHERE customer_id = $1 ORDER BY service_code",
    )
    .bind(customer_id)
    .fetch_all(pool)
    .await?;
    Ok(items)
}

/// `months_ago` kosong berarti pelanggan tidak ingat kapan terakhir dikerjakan.
pub async fn save_home_item(
    pool: &PgPool,
    customer_id: Uuid,
    service: &str,
    units: i32,
    months_ago: Option<i64>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    if !(0..=30).contains(&units) || months_ago.is_some_and(|m| !(0..=24).contains(&m)) {
        return Err(AppError::Validation(
            "Jumlah 0–30 dan terakhir dikerjakan paling lama 24 bulan lalu.".to_owned(),
        ));
    }
    let services = list_open_services(pool).await?;
    let group = remind_groups(&services)
        .into_iter()
        .find(|g| g.service == service)
        .ok_or_else(|| AppError::NotFound("Jasa ini tidak punya pengingat.".to_owned()))?;
    let last_done_at = months_ago
        .filter(|_| units > 0)
        .map(|months| now - Duration::days(months * MONTH_DAYS));
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO orders_dispatch.home_items (customer_id, service_code, units, last_done_at)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (customer_id, service_code)
         DO UPDATE SET units = $3, last_done_at = $4, updated_at = NOW()",
    )
    .bind(customer_id)
    .bind(service)
    .bind(units)
    .bind(last_done_at)
    .execute(&mut *tx)
    .await?;
    // Beranda langsung menampilkan "waktunya"; tanpa ini kabarnya menyusul sejam kemudian.
    if last_done_at.is_some_and(|at| now - at >= Duration::days(group.days)) {
        mark_reminded_tx(&mut tx, customer_id, &reminder_kind(service), now).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn mark_reminded_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
    kind: &str,
    now: DateTime<Utc>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO orders_dispatch.customer_reminders (customer_id, kind, sent_at)
         VALUES ($1, $2, $3)",
    )
    .bind(customer_id)
    .bind(kind)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Hanya jam 09.00–19.00 WIB. Mengembalikan jumlah pelanggan yang dikabari.
pub async fn sweep_reminders(pool: &PgPool, now: DateTime<Utc>) -> AppResult<u32> {
    let wib = FixedOffset::east_opt(WIB_SECONDS)
        .ok_or_else(|| AppError::Internal("Zona WIB tidak dikenal.".to_owned()))?;
    if !(9..19).contains(&now.with_timezone(&wib).hour()) {
        return Ok(0);
    }
    let services = list_open_services(pool).await?;
    let vouchers = list_expiring_vouchers(pool, now).await?;
    let mut tx = pool.begin().await?;
    let is_mine: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(SWEEP_LOCK)
        .fetch_one(&mut *tx)
        .await?;
    if !is_mine {
        return Ok(0);
    }
    let mut sent = 0;
    for group in remind_groups(&services) {
        sent += remind_group_tx(&mut tx, &group, now).await?;
    }
    sent += win_back_tx(&mut tx, now).await?;
    for voucher in &vouchers {
        sent += remind_voucher_tx(&mut tx, voucher, now).await?;
    }
    tx.commit().await?;
    Ok(sent)
}

async fn remind_group_tx(
    tx: &mut Transaction<'_, Postgres>,
    group: &RemindGroup,
    now: DateTime<Utc>,
) -> AppResult<u32> {
    let kind = reminder_kind(&group.service);
    let due: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT last.customer_id FROM (
             SELECT customer_id, MAX(done_at) AS done_at FROM (
                 SELECT customer_id, paid_at AS done_at FROM orders_dispatch.orders
                 WHERE status = 'COMPLETED' AND service_code = ANY($1)
                 UNION ALL
                 SELECT customer_id, last_done_at FROM orders_dispatch.home_items
                 WHERE service_code = $2 AND units > 0) done
             GROUP BY customer_id) last
         WHERE last.done_at <= $3 AND NOT {BUSY}
           AND NOT EXISTS (SELECT 1 FROM orders_dispatch.service_plans p
                           WHERE p.customer_id = last.customer_id AND p.cancelled_at IS NULL
                             AND p.service_code = ANY($1))
           AND NOT EXISTS (SELECT 1 FROM orders_dispatch.customer_reminders r
                           WHERE r.customer_id = last.customer_id
                             AND ((r.kind = $4 AND r.sent_at > $5)
                                  OR (r.kind LIKE 'berkala:%' AND r.sent_at > $6)))
         LIMIT 500"
    ))
    .bind(&group.members)
    .bind(&group.service)
    .bind(now - Duration::days(group.days))
    .bind(&kind)
    .bind(now - Duration::days(SAME_SERVICE_GAP_DAYS))
    .bind(now - Duration::days(ANY_SERVICE_GAP_DAYS))
    .fetch_all(&mut **tx)
    .await?;
    let title = format!("Waktunya {}", lower_first(&group.name));
    let body = format!(
        "{} sejak servis terakhir. {}",
        since_text(group.days),
        group.why
    );
    for customer_id in &due {
        mark_reminded_tx(tx, *customer_id, &kind, now).await?;
        let data = json!({ "type": "reminder", "service": group.service });
        tell_customer_tx(tx, *customer_id, &title, &body, data).await?;
    }
    Ok(due.len() as u32)
}

async fn win_back_tx(tx: &mut Transaction<'_, Postgres>, now: DateTime<Utc>) -> AppResult<u32> {
    let due: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT last.customer_id FROM (
             SELECT customer_id, MAX(paid_at) AS done_at FROM orders_dispatch.orders
             WHERE status = 'COMPLETED' GROUP BY customer_id) last
         WHERE last.done_at <= $1 AND NOT {BUSY}
           AND NOT EXISTS (SELECT 1 FROM orders_dispatch.customer_reminders r
                           WHERE r.customer_id = last.customer_id AND r.sent_at > $1
                             AND r.kind = $2)
         LIMIT 500"
    ))
    .bind(now - Duration::days(WINBACK_DAYS))
    .bind(WINBACK)
    .fetch_all(&mut **tx)
    .await?;
    for customer_id in &due {
        mark_reminded_tx(tx, *customer_id, WINBACK, now).await?;
        tell_customer_tx(
            tx,
            *customer_id,
            "Kangen bantu bereskan rumahmu",
            "Ada yang perlu dibereskan di rumah? Partner Mintol siap bantu kapan pun dibutuhkan.",
            json!({ "type": "promo" }),
        )
        .await?;
    }
    Ok(due.len() as u32)
}

async fn remind_voucher_tx(
    tx: &mut Transaction<'_, Postgres>,
    voucher: &ExpiringVoucher,
    now: DateTime<Utc>,
) -> AppResult<u32> {
    let kind = format!("voucher_exp:{}", voucher.id);
    let is_sent: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM orders_dispatch.customer_reminders
                        WHERE customer_id = $1 AND kind = $2)",
    )
    .bind(voucher.account_id)
    .bind(&kind)
    .fetch_one(&mut **tx)
    .await?;
    if is_sent {
        return Ok(0);
    }
    mark_reminded_tx(tx, voucher.account_id, &kind, now).await?;
    let title = format!(
        "Voucher {} berakhir 3 hari lagi",
        Rupiah(voucher.max_discount_rp)
    );
    let body = format!("{}. Pakai untuk pesanan berikutnya.", voucher.title);
    let data = json!({ "type": "promo" });
    tell_customer_tx(tx, voucher.account_id, &title, &body, data).await?;
    Ok(1)
}

/// Dipanggil saat pelanggan menghapus akunnya.
pub(crate) async fn forget_customer_tx(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
) -> AppResult<()> {
    for table in ["service_plans", "home_items", "customer_reminders"] {
        sqlx::query(&format!(
            "DELETE FROM orders_dispatch.{table} WHERE customer_id = $1"
        ))
        .bind(customer_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_words_read_naturally() {
        assert_eq!(since_text(30), "Sudah sebulan");
        assert_eq!(since_text(90), "Sudah 3 bulan");
        assert_eq!(since_text(365), "Sudah setahun");
        assert_eq!(since_text(14), "Sudah 14 hari");
        assert_eq!(lower_first("Cuci AC"), "cuci AC");
    }
}
