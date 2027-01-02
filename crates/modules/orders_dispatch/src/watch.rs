//! Penjaga pesanan berjalan: mengingatkan, mencarikan pengganti mitra yang tidak berangkat, dan
//! menaikkan pekerjaan yang macet ke tim Mintol.

use catalog_pricing::{ServiceInfo, find_services};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Serialize;
use serde_json::json;
use shared::{AppError, AppResult, Rupiah};
use sqlx::{FromRow, PgPool};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    dispatch::find_replacement,
    notices::{tell_customer_tx, tell_partner_tx},
    partner_quality::{refresh_quality, review_offers},
    repo::{self, CancelOrderUpdate},
    schedule::{
        compute_search_expiry, depart_opens_at, is_slot_open, local_clock, local_time,
        visit_window_end, visit_window_start,
    },
    state_machine::VisitSlot,
};

const PAYMENT_REMINDER_HOURS: [i64; 3] = [1, 6, 24];
const PAYMENT_OVERDUE_HOURS: i64 = 72;
/// Sesudah diganti sistem sebanyak ini, pelanggan yang memilih jam baru.
const MAX_AUTO_REASSIGN: i32 = 2;
const DEPART_GRACE_MINUTES: i64 = 30;
const TRAVEL_LIMIT_HOURS: i64 = 3;
const ARRIVED_LIMIT_HOURS: i64 = 6;
const WORK_ESCALATE_HOURS: i64 = 24;
const WORK_MIN_LIMIT_HOURS: i64 = 6;

#[derive(Debug, Clone, FromRow)]
struct WatchedOrder {
    id: Uuid,
    code: String,
    status: String,
    customer_id: Uuid,
    mitra_id: Uuid,
    service_code: String,
    units: i32,
    district_code: String,
    area_label: String,
    visit_date: NaiveDate,
    visit_slot: String,
    locked_total_rp: i64,
    wallet_status: String,
    wallet_held_at: Option<DateTime<Utc>>,
    assigned_at: Option<DateTime<Utc>>,
    departed_at: Option<DateTime<Utc>>,
    arrived_at: Option<DateTime<Utc>>,
    started_at: Option<DateTime<Utc>>,
    work_done_at: Option<DateTime<Utc>>,
    payment_reminders: i32,
    payment_overdue_at: Option<DateTime<Utc>>,
    visit_eve_reminded_at: Option<DateTime<Utc>>,
    depart_reminded_at: Option<DateTime<Utc>>,
    stuck_status: Option<String>,
    stuck_escalated_at: Option<DateTime<Utc>>,
    auto_reassign_count: i32,
}

const WATCH_COLUMNS: &str = "id, code, status, customer_id, mitra_id, service_code, units,
    district_code, area_label, visit_date, visit_slot, locked_total_rp, wallet_status,
    wallet_held_at, assigned_at, departed_at, arrived_at, started_at, work_done_at,
    payment_reminders, payment_overdue_at, visit_eve_reminded_at, depart_reminded_at,
    stuck_status, stuck_escalated_at, auto_reassign_count";

/// Kabar untuk salah satu atau kedua pihak, dikirim bersama penandanya supaya tidak berulang.
#[derive(Default)]
struct News {
    customer: Option<(String, String)>,
    partner: Option<(String, String)>,
}

fn words(title: &str, body: &str) -> Option<(String, String)> {
    Some((title.to_owned(), body.to_owned()))
}

fn is_older(at: Option<DateTime<Utc>>, limit: Duration, now: DateTime<Utc>) -> bool {
    at.is_some_and(|at| now - at > limit)
}

impl WatchedOrder {
    fn slot(&self) -> AppResult<VisitSlot> {
        VisitSlot::parse(&self.visit_slot)
    }

    fn area(&self) -> &str {
        self.area_label.split(", ").next().unwrap_or_default()
    }

    /// Dua kali perkiraan lama kerja, supaya jasa seharian tidak dianggap macet.
    fn work_limit_hours(&self, service: Option<&ServiceInfo>) -> i64 {
        let minutes = service.map_or(0, |s| s.estimated_minutes(self.units));
        WORK_MIN_LIMIT_HOURS.max((2 * minutes + 59) / 60)
    }

    /// Mitra menunggu uang pelanggan tertahan di DOKU, jadi bukan ia yang terlambat.
    fn waits_for_money(&self) -> bool {
        matches!(self.wallet_status.as_str(), "WAITING" | "SHORT")
    }

    fn is_depart_overdue(&self, now: DateTime<Utc>) -> AppResult<bool> {
        let window = visit_window_start(self.visit_date, self.slot()?, &self.district_code)?;
        let from = self.assigned_at.max(self.wallet_held_at).max(window);
        Ok(self.assigned_at.is_some()
            && is_older(from, Duration::minutes(DEPART_GRACE_MINUTES), now))
    }

    fn is_stuck(&self, limit_hours: i64, now: DateTime<Utc>) -> AppResult<bool> {
        let hours = Duration::hours;
        Ok(match self.status.as_str() {
            "ASSIGNED" => {
                match visit_window_end(self.visit_date, self.slot()?, &self.district_code)? {
                    Some(end) => now > end,
                    None => is_older(self.assigned_at, hours(TRAVEL_LIMIT_HOURS), now),
                }
            }
            "ON_THE_WAY" => is_older(self.departed_at, hours(TRAVEL_LIMIT_HOURS), now),
            "ARRIVED" => is_older(self.arrived_at, hours(ARRIVED_LIMIT_HOURS), now),
            "IN_PROGRESS" => is_older(self.started_at, hours(limit_hours), now),
            _ => false,
        })
    }

    fn stuck_news(&self, limit_hours: i64) -> News {
        let (partner_title, partner_body, title, body) = match self.status.as_str() {
            "ASSIGNED" => (
                "Pelanggan udah nungguin",
                "Yuk berangkat. Lagi ada halangan? Ketuk Berhalangan, kami carikan pengganti."
                    .to_owned(),
                "Maaf, partnermu belum berangkat",
                "Kami lagi hubungi dia. Butuh cepat? Chat partner atau buka Bantuan.".to_owned(),
            ),
            "ON_THE_WAY" => (
                "Udah sampai belum?",
                "Udah 3 jam di jalan. Kalau udah di lokasi, geser \"Saya sudah tiba\", ya."
                    .to_owned(),
                "Maaf, partner belum tiba",
                "Udah lebih dari 3 jam. Chat partner atau buka Bantuan, kami bantu.".to_owned(),
            ),
            "ARRIVED" => (
                "Pekerjaan belum dimulai",
                "Sudah 6 jam sejak tiba. Masukkan kode mulai atau hubungi tim Mintol.".to_owned(),
                "Pekerjaan belum dimulai",
                "Kasih kode mulai kerja ke partner. Ada kendala? Buka Bantuan.".to_owned(),
            ),
            _ => (
                "Udah beres belum?",
                format!(
                    "Sudah {limit_hours} jam dikerjakan. Geser \"Selesai dikerjakan\" kalau sudah beres."
                ),
                "Pekerjaan masih berjalan",
                format!("Sudah {limit_hours} jam. Ada kendala? Chat partner atau buka Bantuan."),
            ),
        };
        News {
            customer: words(title, &body),
            partner: words(partner_title, &format!("{}: {partner_body}", self.code)),
        }
    }
}

/// Satu putaran untuk semua pesanan berjalan; aman dijalankan berulang.
pub async fn sweep_running_orders(pool: &PgPool) -> AppResult<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM orders_dispatch.orders
         WHERE mitra_id IS NOT NULL
           AND (status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS')
                OR (status = 'AWAITING_PAYMENT' AND payment_overdue_at IS NULL))",
    )
    .fetch_all(pool)
    .await?;
    for id in ids {
        // Satu pesanan bermasalah tidak boleh menahan yang lain.
        if let Err(err) = watch_order(pool, id, Utc::now()).await {
            tracing::warn!(order_id = %id, error = %err, "pemeriksaan pesanan berjalan gagal");
        }
    }
    Ok(())
}

pub async fn watch_order(pool: &PgPool, order_id: Uuid, now: DateTime<Utc>) -> AppResult<()> {
    let order = sqlx::query_as::<_, WatchedOrder>(&format!(
        "SELECT {WATCH_COLUMNS} FROM orders_dispatch.orders
         WHERE id = $1 AND mitra_id IS NOT NULL"
    ))
    .bind(order_id)
    .fetch_optional(pool)
    .await?;
    let Some(order) = order else {
        return Ok(());
    };
    if order.status == "AWAITING_PAYMENT" {
        return remind_payment(pool, &order, now).await;
    }
    if enforce_limits(pool, &order, now).await? {
        return Ok(());
    }
    let service = find_services(pool, std::slice::from_ref(&order.service_code))
        .await?
        .remove(&order.service_code);
    flag_stuck(pool, &order, service.as_ref(), now).await?;
    if order.status == "ASSIGNED" {
        remind_visit(pool, &order, service.as_ref(), now).await?;
    }
    Ok(())
}

/// Mengembalikan `true` bila pesanannya sudah dialihkan atau dibatalkan.
async fn enforce_limits(
    pool: &PgPool,
    order: &WatchedOrder,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    match order.status.as_str() {
        "ASSIGNED" if order.is_depart_overdue(now)? => {
            if order.wallet_status == "SHORT" {
                let reason = "Saldo DOKU Wallet belum cukup sampai waktu kunjungan";
                cancel(pool, order, "SYSTEM_PAYMENT", reason).await?;
                return Ok(true);
            }
            if order.waits_for_money() {
                return Ok(false);
            }
            replace_partner(pool, order, "belum berangkat melewati batas waktu", now).await?;
            Ok(true)
        }
        "ON_THE_WAY" if is_older(order.departed_at, Duration::hours(TRAVEL_LIMIT_HOURS), now) => {
            replace_partner(pool, order, "belum tiba setelah 3 jam di jalan", now).await?;
            Ok(true)
        }
        "ARRIVED" if is_older(order.arrived_at, Duration::hours(ARRIVED_LIMIT_HOURS), now) => {
            let reason = "Pekerjaan tidak dimulai melewati batas waktu 6 jam sejak partner tiba";
            cancel(pool, order, "SYSTEM_ARRIVED_TIMEOUT", reason).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

async fn cancel(pool: &PgPool, order: &WatchedOrder, by: &str, reason: &str) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    repo::cancel_order_tx(
        &mut tx,
        &CancelOrderUpdate {
            order_id: order.id,
            from_status: order.status.clone(),
            cancelled_by: by.to_owned(),
            reason: Some(reason.to_owned()),
            fee_rp: 0,
            waived: true,
            safety_compensation_rp: 0,
            safety_compensation_status: "NONE".to_owned(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Mitra dilepas dan dimatikan dari online; pesanannya dicarikan pengganti di jam yang sama.
async fn replace_partner(
    pool: &PgPool,
    order: &WatchedOrder,
    reason: &str,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let slot = order.slot()?;
    let expiry = compute_search_expiry(order.visit_date, slot, &order.district_code, now)?;
    repo::release_order(
        pool,
        order.id,
        order.mitra_id,
        &order.status,
        &format!("Sistem: {reason}"),
        expiry,
    )
    .await?;
    sqlx::query(
        "UPDATE orders_dispatch.orders SET auto_reassign_count = auto_reassign_count + 1
         WHERE id = $1",
    )
    .bind(order.id)
    .execute(pool)
    .await?;
    partner::repo::set_offline(pool, order.mitra_id).await?;
    let is_same_time_possible = order.auto_reassign_count < MAX_AUTO_REASSIGN
        && is_slot_open(order.visit_date, slot, &order.district_code, now)?;
    if is_same_time_possible {
        find_replacement(pool, order.id).await?;
    } else {
        repo::ask_new_slot(pool, order.id).await?;
    }
    let mut tx = pool.begin().await?;
    let title = format!("Pesanan {} dialihkan", order.code);
    let body =
        format!("Sebabnya: {reason}. Statusmu kami matikan dulu. Nyalakan lagi kalau sudah siap.");
    let data = json!({ "type": "job", "orderId": order.id });
    tell_partner_tx(pool, &mut tx, order.mitra_id, &title, &body, data).await?;
    tx.commit().await?;
    refresh_quality(pool, order.mitra_id).await?;
    review_offers(pool, order.mitra_id).await
}

async fn flag_stuck(
    pool: &PgPool,
    order: &WatchedOrder,
    service: Option<&ServiceInfo>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let limit = order.work_limit_hours(service);
    let is_new = order.stuck_status.as_deref() != Some(order.status.as_str());
    if is_new && order.is_stuck(limit, now)? {
        let mark = "stuck_status = status WHERE id = $1 AND status = $2
                    AND stuck_status IS DISTINCT FROM status";
        mark_and_tell(pool, order, mark, order.stuck_news(limit)).await?;
    }
    let escalate_after = WORK_ESCALATE_HOURS.max(limit + 12);
    if order.status == "IN_PROGRESS"
        && order.stuck_escalated_at.is_none()
        && is_older(order.started_at, Duration::hours(escalate_after), now)
    {
        let news = News {
            customer: words(
                "Tim Mintol sedang memeriksa pesananmu",
                &format!(
                    "{} masih berstatus dikerjakan melewati {escalate_after} jam. Jika sudah selesai, konfirmasi di halaman pesanan.",
                    order.code
                ),
            ),
            partner: words(
                &format!("Pekerjaan {} masuk pemeriksaan tim", order.code),
                &format!(
                    "Sudah lewat {escalate_after} jam belum ditandai selesai. Segera selesaikan atau hubungi tim Mintol; tarik saldo ditahan sementara."
                ),
            ),
        };
        let mark = "stuck_escalated_at = NOW()
                    WHERE id = $1 AND status = $2 AND stuck_escalated_at IS NULL";
        mark_and_tell(pool, order, mark, news).await?;
    }
    Ok(())
}

async fn remind_visit(
    pool: &PgPool,
    order: &WatchedOrder,
    service: Option<&ServiceInfo>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let slot = order.slot()?;
    let Some(opens_at) = depart_opens_at(order.visit_date, slot, &order.district_code)? else {
        return Ok(());
    };
    let name = service.map_or("Kunjungan", |s| s.name.as_str());
    let (today, hour) = local_time(now, &order.district_code)?;
    if order.visit_eve_reminded_at.is_none()
        && order.visit_date == today + Duration::days(1)
        && (19..22).contains(&hour)
    {
        let window = slot.window();
        let start = window.split('–').next().unwrap_or_default();
        let news = News {
            partner: words(
                &format!("Besok {start} · {name}"),
                &format!(
                    "{} · {}. Bisa berangkat mulai {}.",
                    order.code,
                    order.area(),
                    local_clock(opens_at, &order.district_code)?
                ),
            ),
            ..News::default()
        };
        let mark = "visit_eve_reminded_at = NOW()
                    WHERE id = $1 AND status = $2 AND visit_eve_reminded_at IS NULL";
        mark_and_tell(pool, order, mark, news).await?;
    }
    let closes_at = visit_window_end(order.visit_date, slot, &order.district_code)?;
    let is_open = now >= opens_at && closes_at.is_some_and(|end| now <= end);
    if order.depart_reminded_at.is_none() && is_open {
        let news = News {
            partner: words(
                "Sudah bisa berangkat",
                &format!(
                    "{} · {name} {} · {}.",
                    order.code,
                    slot.window(),
                    order.area()
                ),
            ),
            ..News::default()
        };
        let mark = "depart_reminded_at = NOW()
                    WHERE id = $1 AND status = $2 AND depart_reminded_at IS NULL";
        mark_and_tell(pool, order, mark, news).await?;
    }
    Ok(())
}

/// Tidak mengganggu malam hari (21.00–07.00 di alamat pesanan).
async fn remind_payment(pool: &PgPool, order: &WatchedOrder, now: DateTime<Utc>) -> AppResult<()> {
    let Some(done_at) = order.work_done_at else {
        return Ok(());
    };
    let total = Rupiah(order.locked_total_rp);
    let waited = now - done_at;
    let (_, hour) = local_time(now, &order.district_code)?;
    let next = usize::try_from(order.payment_reminders)
        .ok()
        .and_then(|sent| PAYMENT_REMINDER_HOURS.get(sent));
    if next.is_some_and(|hours| waited >= Duration::hours(*hours)) && (7..21).contains(&hour) {
        let card = partner::list_partner_cards(pool, &[order.mitra_id])
            .await?
            .pop();
        let partner_name = card
            .as_ref()
            .and_then(|c| c.name.split(' ').next())
            .unwrap_or("partner");
        let news = News {
            customer: words(
                &format!("Tagihan {total} belum dibayar"),
                &format!("Bayar sekarang supaya {partner_name} menerima upahnya."),
            ),
            ..News::default()
        };
        let mark = format!(
            "payment_reminders = payment_reminders + 1
             WHERE id = $1 AND status = $2 AND payment_reminders = {}",
            order.payment_reminders
        );
        mark_and_tell(pool, order, &mark, news).await?;
    }
    if order.payment_overdue_at.is_none() && waited >= Duration::hours(PAYMENT_OVERDUE_HOURS) {
        let news = News {
            customer: words(
                &format!("Tagihan {} jatuh tempo", order.code),
                &format!(
                    "Pembayaran {total} sudah melewati 72 jam. Lunasi segera agar akun dapat memesan lagi."
                ),
            ),
            ..News::default()
        };
        let mark = "payment_overdue_at = NOW()
                    WHERE id = $1 AND status = $2 AND payment_overdue_at IS NULL";
        mark_and_tell(pool, order, mark, news).await?;
    }
    Ok(())
}

/// `mark` memakai `$1` = pesanan dan `$2` = statusnya; kabar hanya dikirim oleh putaran yang
/// berhasil menandai.
async fn mark_and_tell(
    pool: &PgPool,
    order: &WatchedOrder,
    mark: &str,
    news: News,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let marked = sqlx::query(&format!("UPDATE orders_dispatch.orders SET {mark}"))
        .bind(order.id)
        .bind(&order.status)
        .execute(&mut *tx)
        .await?;
    if marked.rows_affected() == 0 {
        return Ok(());
    }
    if let Some((title, body)) = &news.customer {
        let data = json!({ "type": "order", "orderId": order.id });
        tell_customer_tx(&mut tx, order.customer_id, title, body, data).await?;
    }
    if let Some((title, body)) = &news.partner {
        let data = json!({ "type": "job", "orderId": order.id });
        tell_partner_tx(pool, &mut tx, order.mitra_id, title, body, data).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Pekerjaan yang lewat batas menahan tarik saldo sampai diselesaikan.
pub async fn ensure_no_escalated_job(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    let is_held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM orders_dispatch.orders
                        WHERE mitra_id = $1 AND status = 'IN_PROGRESS'
                          AND stuck_escalated_at IS NOT NULL)",
    )
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    if is_held {
        return Err(AppError::Conflict(
            "Tarik saldo sementara ditahan karena ada pekerjaan yang melewati batas waktu 24 jam dan sedang diperiksa tim Mintol."
                .to_owned(),
        ));
    }
    Ok(())
}

/// Mitra tidak menerima pesanan baru selama masih memegang pekerjaan yang macet.
pub(crate) async fn ensure_no_stuck_job(pool: &PgPool, mitra_id: Uuid) -> AppResult<()> {
    let code: Option<String> = sqlx::query_scalar(
        "SELECT code FROM orders_dispatch.orders
         WHERE mitra_id = $1 AND stuck_status = status
           AND status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS')
         LIMIT 1",
    )
    .bind(mitra_id)
    .fetch_optional(pool)
    .await?;
    match code {
        Some(code) => Err(AppError::Conflict(format!(
            "Selesaikan dulu pekerjaan {code} yang melewati batas waktu sebelum menerima order baru."
        ))),
        None => Ok(()),
    }
}

#[derive(Debug, Serialize, FromRow, ToSchema)]
pub struct StuckOrder {
    pub id: Uuid,
    pub code: String,
    pub status: String,
    pub customer_id: Uuid,
    pub mitra_id: Option<Uuid>,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub locked_total_rp: i64,
    pub stuck_escalated_at: Option<DateTime<Utc>>,
    pub payment_overdue_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Pesanan macet dan tagihan menunggak yang perlu dihubungi tim Mintol.
pub async fn list_stuck_orders(pool: &PgPool) -> AppResult<Vec<StuckOrder>> {
    let rows = sqlx::query_as(
        "SELECT id, code, status, customer_id, mitra_id, visit_date, visit_slot, locked_total_rp,
                stuck_escalated_at, payment_overdue_at, updated_at
         FROM orders_dispatch.orders
         WHERE (status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS')
                AND stuck_status = status)
            OR (status = 'AWAITING_PAYMENT' AND payment_overdue_at IS NOT NULL)
         ORDER BY stuck_escalated_at NULLS LAST, updated_at
         LIMIT 200",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
