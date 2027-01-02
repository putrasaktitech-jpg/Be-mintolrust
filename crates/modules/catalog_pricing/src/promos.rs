//! Syarat promo dan voucher, serta pemakaian jatahnya. Angkanya sama dengan `krayo-api`.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult, Rupiah};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    calculator::{PromoKind, promo_fee_floor, promo_raw_discount},
    menu::list_service_categories,
    repo::MONTH_START_WIB,
};

/// Semua promo gratis dalam satu bulan kalender WIB.
pub const MONTHLY_BUDGET_RP: i64 = 2_000_000;
/// Potongan promo untuk satu nomor HP dalam satu bulan kalender WIB.
pub const MONTHLY_PER_PHONE_RP: i64 = 30_000;
const WINBACK_DAYS: i64 = 90;
/// Voucher yang hampir habis masa berlakunya diingatkan sekian jam sebelumnya.
const EXPIRING_HOURS: i32 = 72;

#[derive(Debug, Clone, FromRow)]
struct PromoTerms {
    id: Uuid,
    code: Option<String>,
    title: Option<String>,
    kind: String,
    value: i64,
    max_discount_rp: i64,
    min_subtotal_rp: i64,
    monthly_budget_rp: i64,
    min_net_margin_rp: i64,
    audience: String,
    services: Vec<String>,
    categories: Vec<String>,
    slots: Vec<String>,
    quiet_only: bool,
    asap_allowed: bool,
    quota_total: Option<i32>,
    quota_per_phone: i32,
    starts_at: DateTime<Utc>,
    ends_at: Option<DateTime<Utc>>,
    is_personal: bool,
    used_count: i64,
    month_used_rp: i64,
    phone_uses: i64,
}

impl PromoTerms {
    fn label(&self) -> String {
        match (&self.code, &self.title) {
            (Some(code), _) => format!("Promo {code}"),
            (None, title) => title.clone().unwrap_or_else(|| "Promo".to_owned()),
        }
    }
}

/// Pesanan yang akan dibuat, cukup untuk menghitung potongannya.
#[derive(Debug, Clone)]
pub struct PromoDraft {
    pub service: String,
    pub category: String,
    pub subtotal: Rupiah,
    pub app_fee: Rupiah,
    pub partner_commission: Rupiah,
    /// `None` = secepatnya.
    pub slot: Option<String>,
    pub is_from_plan: bool,
    /// Jam sepi di kecamatan alamat; `None` = alamat belum diketahui.
    pub quiet_slots: Option<Vec<String>>,
}

/// Siapa yang memakai promo. Riwayat dihitung per nomor HP supaya daftar ulang tidak jadi "baru".
#[derive(Debug, Clone)]
pub struct PromoAccount {
    pub account_id: Uuid,
    pub phone_hash: String,
    pub last_paid_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
pub struct PromoChoice {
    pub promo_id: Option<Uuid>,
    /// Pakai potongan terbesar yang berlaku.
    pub is_auto: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenDiscount {
    pub amount_rp: i64,
    pub label: String,
}

struct Limits {
    now: DateTime<Utc>,
    is_new: bool,
    is_winback: bool,
    month_left: i64,
    phone_month_left: i64,
}

fn slot_list(slots: &[String]) -> String {
    slots.join("/").to_lowercase()
}

/// Syarat yang tidak bergantung pada pesanan.
fn check_account(promo: &PromoTerms, limits: &Limits) -> Result<(), String> {
    let refuse = |reason: &str| Err(reason.to_owned());
    if promo.starts_at > limits.now {
        return refuse("Promo belum dimulai.");
    }
    if promo.audience == "NEW" && !limits.is_new {
        return refuse("Khusus pesanan pertama.");
    }
    if promo.audience == "WINBACK" && !limits.is_winback {
        return Err(format!(
            "Khusus pelanggan yang belum pesan {WINBACK_DAYS} hari terakhir."
        ));
    }
    if promo.phone_uses >= i64::from(promo.quota_per_phone) {
        return refuse("Sudah kamu pakai.");
    }
    if promo
        .quota_total
        .is_some_and(|quota| promo.used_count >= i64::from(quota))
        || promo.month_used_rp >= promo.monthly_budget_rp
    {
        return refuse("Promo sudah habis.");
    }
    if limits.month_left <= 0 {
        return refuse("Promo bulan ini sudah habis. Coba lagi bulan depan.");
    }
    if limits.phone_month_left <= 0 {
        return refuse("Batas promo bulan ini sudah tercapai. Coba lagi bulan depan.");
    }
    Ok(())
}

fn check_slot(promo: &PromoTerms, draft: &PromoDraft) -> Result<(), String> {
    let Some(slot) = &draft.slot else {
        return if promo.quiet_only {
            Err("Hanya untuk jadwal di jam sepi.".to_owned())
        } else if promo.asap_allowed {
            Ok(())
        } else {
            Err("Hanya untuk pesanan terjadwal.".to_owned())
        };
    };
    if !promo.slots.is_empty() && !promo.slots.contains(slot) {
        return Err(format!("Hanya untuk jadwal {}.", slot_list(&promo.slots)));
    }
    if !promo.quiet_only {
        return Ok(());
    }
    match &draft.quiet_slots {
        None => Err("Isi alamat dulu untuk melihat jam sepi di sekitar kamu.".to_owned()),
        Some(quiet) if quiet.contains(slot) => Ok(()),
        Some(quiet) if quiet.is_empty() => Err("Belum ada jam sepi di sekitar kamu.".to_owned()),
        Some(quiet) => Err(format!("Hanya untuk jam sepi: {}.", slot_list(quiet))),
    }
}

/// Potongan yang benar-benar berlaku. Hanya memakan biaya layanan, tidak pernah upah mitra, dan
/// dikecilkan sesuai sisa anggaran serta sisa jatah nomor itu.
fn evaluate(
    promo: &PromoTerms,
    draft: &PromoDraft,
    limits: &Limits,
    categories: &HashMap<String, String>,
) -> AppResult<Result<i64, String>> {
    if !promo.services.is_empty() && !promo.services.contains(&draft.service) {
        return Ok(Err("Tidak berlaku untuk layanan ini.".to_owned()));
    }
    if !promo.categories.is_empty() && !promo.categories.contains(&draft.category) {
        let names: Vec<&str> = promo
            .categories
            .iter()
            .map(|id| categories.get(id).map_or(id.as_str(), String::as_str))
            .collect();
        return Ok(Err(format!("Hanya untuk {}.", names.join(", "))));
    }
    if draft.subtotal < Rupiah(promo.min_subtotal_rp) {
        return Ok(Err(format!(
            "Minimal harga jasa {}.",
            Rupiah(promo.min_subtotal_rp)
        )));
    }
    if promo.audience == "PLAN" && !draft.is_from_plan {
        return Ok(Err("Khusus pesanan dari langganan rutin.".to_owned()));
    }
    if let Err(reason) = check_account(promo, limits).and_then(|()| check_slot(promo, draft)) {
        return Ok(Err(reason));
    }
    let floor = promo_fee_floor(draft.partner_commission, promo.min_net_margin_rp)?;
    let room = draft.app_fee.checked_sub(floor)?.as_i64();
    if room <= 0 {
        return Ok(Err("Promo ini tidak berlaku untuk pesanan ini.".to_owned()));
    }
    let raw = promo_raw_discount(
        draft.subtotal,
        PromoKind::parse(&promo.kind)?,
        promo.value,
        promo.max_discount_rp,
    )?;
    let discount = raw
        .min(room)
        .min(promo.monthly_budget_rp - promo.month_used_rp)
        .min(limits.month_left)
        .min(limits.phone_month_left);
    Ok(if discount > 0 {
        Ok(discount)
    } else {
        Err("Promo ini tidak berlaku untuk pesanan ini.".to_owned())
    })
}

#[derive(Debug, Serialize)]
pub struct CategoryName {
    id: String,
    name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoView {
    pub id: Uuid,
    code: Option<String>,
    title: String,
    kind: &'static str,
    value: i64,
    max_discount: i64,
    min_subtotal: i64,
    ends_at: Option<DateTime<Utc>>,
    services: Vec<String>,
    categories: Vec<CategoryName>,
    slots: Vec<String>,
    quiet_only: bool,
    asap_allowed: bool,
    personal: bool,
    quota_total: Option<i32>,
    used_count: i64,
    eligible: bool,
    discount: i64,
    reason: Option<String>,
}

fn to_view(
    promo: PromoTerms,
    outcome: Result<i64, String>,
    categories: &HashMap<String, String>,
) -> PromoView {
    let is_percent = promo.kind == "PERCENT_BPS";
    PromoView {
        title: promo.title.clone().unwrap_or_else(|| promo.label()),
        id: promo.id,
        code: promo.code,
        kind: if is_percent { "PERCENT" } else { "FLAT" },
        value: if is_percent {
            promo.value / 100
        } else {
            promo.value
        },
        max_discount: promo.max_discount_rp,
        min_subtotal: promo.min_subtotal_rp,
        ends_at: promo.ends_at,
        services: promo.services,
        categories: promo
            .categories
            .into_iter()
            .map(|id| CategoryName {
                name: categories.get(&id).unwrap_or(&id).clone(),
                id,
            })
            .collect(),
        slots: promo.slots,
        quiet_only: promo.quiet_only,
        asap_allowed: promo.asap_allowed,
        personal: promo.is_personal,
        quota_total: promo.quota_total,
        used_count: promo.used_count,
        eligible: outcome.is_ok(),
        discount: *outcome.as_ref().unwrap_or(&0),
        reason: outcome.err(),
    }
}

async fn category_names(pool: &PgPool) -> AppResult<HashMap<String, String>> {
    Ok(list_service_categories(pool)
        .await?
        .into_iter()
        .map(|c| (c.id, c.name))
        .collect())
}

fn terms_sql(filter: &str) -> String {
    format!(
        "SELECT p.id, p.code, p.title, p.kind, p.value, p.max_discount_rp, p.min_subtotal_rp,
                p.monthly_budget_rp, p.min_net_margin_rp, p.audience, p.services, p.categories,
                p.slots, p.quiet_only, p.asap_allowed, p.quota_total, p.quota_per_phone,
                p.starts_at, p.ends_at, p.owner_phone_hash IS NOT NULL AS is_personal,
                u.used_count, u.month_used_rp, u.phone_uses
         FROM catalog_pricing.promos p
         CROSS JOIN LATERAL (
             SELECT COUNT(*) AS used_count,
                    COUNT(*) FILTER (WHERE r.phone_hash = $1) AS phone_uses,
                    COALESCE(SUM(r.discount_rp) FILTER (WHERE r.created_at >= {MONTH_START_WIB}),
                             0)::bigint AS month_used_rp
             FROM catalog_pricing.promo_redemptions r
             WHERE r.promo_id = p.id AND r.status IN ('RESERVED', 'USED')) u
         WHERE p.is_active AND (p.ends_at IS NULL OR p.ends_at > $2) AND {filter}
         ORDER BY p.created_at, p.id"
    )
}

/// Promo umum, voucher pribadi, dan kode yang sudah diklaim.
async fn list_visible_tx(
    tx: &mut Transaction<'_, Postgres>,
    account: &PromoAccount,
    now: DateTime<Utc>,
) -> AppResult<Vec<PromoTerms>> {
    let sql = terms_sql(
        "((p.code IS NULL AND p.owner_phone_hash IS NULL) OR p.owner_phone_hash = $1
          OR EXISTS (SELECT 1 FROM catalog_pricing.promo_claims c
                     WHERE c.promo_id = p.id AND c.account_id = $3))",
    );
    let rows = sqlx::query_as(&sql)
        .bind(&account.phone_hash)
        .bind(now)
        .bind(account.account_id)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows)
}

async fn load_limits_tx(
    tx: &mut Transaction<'_, Postgres>,
    account: &PromoAccount,
    now: DateTime<Utc>,
) -> AppResult<Limits> {
    let (month_used, phone_month_used, has_used_new, has_ordered): (i64, i64, bool, bool) =
        sqlx::query_as(&format!(
            "SELECT COALESCE(SUM(r.discount_rp), 0)::bigint,
                    COALESCE(SUM(r.discount_rp) FILTER (WHERE r.phone_hash = $1), 0)::bigint,
                    EXISTS (SELECT 1 FROM catalog_pricing.promo_redemptions n
                            JOIN catalog_pricing.promos p ON p.id = n.promo_id
                            WHERE n.phone_hash = $1 AND n.status IN ('RESERVED', 'USED')
                              AND p.audience = 'NEW'),
                    EXISTS (SELECT 1 FROM catalog_pricing.reward_phone_claims c
                            WHERE c.phone_hash = $1 AND c.kind = 'FIRST_ORDER')
             FROM catalog_pricing.promo_redemptions r
             WHERE r.status IN ('RESERVED', 'USED') AND r.created_at >= {MONTH_START_WIB}"
        ))
        .bind(&account.phone_hash)
        .fetch_one(&mut **tx)
        .await?;
    Ok(Limits {
        now,
        is_new: account.last_paid_at.is_none() && !has_used_new && !has_ordered,
        is_winback: account
            .last_paid_at
            .is_some_and(|at| now - at > Duration::days(WINBACK_DAYS)),
        month_left: MONTHLY_BUDGET_RP - month_used,
        phone_month_left: MONTHLY_PER_PHONE_RP - phone_month_used,
    })
}

/// Tanpa draf (layar Voucher saya) hanya syarat akun yang diperiksa.
pub async fn list_promos(
    pool: &PgPool,
    account: &PromoAccount,
    draft: Option<&PromoDraft>,
    now: DateTime<Utc>,
) -> AppResult<Vec<PromoView>> {
    let categories = category_names(pool).await?;
    let mut tx = pool.begin().await?;
    let limits = load_limits_tx(&mut tx, account, now).await?;
    let promos = list_visible_tx(&mut tx, account, now).await?;
    tx.commit().await?;
    promos
        .into_iter()
        .map(|promo| {
            let outcome = match draft {
                Some(draft) => evaluate(&promo, draft, &limits, &categories)?,
                None => check_account(&promo, &limits).map(|()| 0),
            };
            Ok(to_view(promo, outcome, &categories))
        })
        .collect()
}

/// Potongan terbesar yang berlaku.
#[must_use]
pub fn best_of(items: &[PromoView]) -> Option<Uuid> {
    items
        .iter()
        .rev()
        .filter(|item| item.eligible && item.discount > 0)
        .max_by_key(|item| item.discount)
        .map(|item| item.id)
}

/// Menyimpan kode ke akun. Aman diulang.
pub async fn claim_promo(pool: &PgPool, account_id: Uuid, code: &str) -> AppResult<PromoView> {
    let missing =
        || AppError::NotFound("Kode promo tidak ditemukan atau sudah berakhir.".to_owned());
    let sql = terms_sql("UPPER(p.code) = UPPER($3) AND p.owner_phone_hash IS NULL");
    let promo: PromoTerms = sqlx::query_as(&sql)
        .bind("")
        .bind(Utc::now())
        .bind(code.trim())
        .fetch_optional(pool)
        .await?
        .ok_or_else(missing)?;
    crate::repo::insert_promo_claim(pool, promo.id, account_id).await?;
    let view = to_view(promo, Ok(0), &category_names(pool).await?);
    Ok(PromoView {
        eligible: false,
        ..view
    })
}

/// Mengunci anggaran bulanan semua promo; dipegang sampai transaksi selesai.
pub(crate) async fn lock_budget_tx(tx: &mut Transaction<'_, Postgres>) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('promo-monthly-budget', 0))")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Menghitung dan memesan potongan di transaksi pembuatan pesanan.
pub async fn take_promo_tx(
    tx: &mut Transaction<'_, Postgres>,
    account: &PromoAccount,
    choice: &PromoChoice,
    draft: &PromoDraft,
    order_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<Option<TakenDiscount>> {
    if choice.promo_id.is_none() && !choice.is_auto {
        return Ok(None);
    }
    lock_budget_tx(tx).await?;
    let limits = load_limits_tx(tx, account, now).await?;
    let mut best: Option<(PromoTerms, i64)> = None;
    let mut refusal = "Promo tidak tersedia untuk akun ini.".to_owned();
    for promo in list_visible_tx(tx, account, now).await? {
        if choice.promo_id.is_some_and(|id| id != promo.id) {
            continue;
        }
        match evaluate(&promo, draft, &limits, &HashMap::new())? {
            Ok(discount) if best.as_ref().is_none_or(|(_, top)| discount > *top) => {
                best = Some((promo, discount));
            }
            Ok(_) => {}
            Err(reason) => refusal = reason,
        }
    }
    let Some((promo, amount_rp)) = best else {
        return if choice.promo_id.is_some() {
            Err(AppError::Conflict(refusal))
        } else {
            Ok(None)
        };
    };
    sqlx::query(
        "INSERT INTO catalog_pricing.promo_redemptions
             (promo_id, phone_hash, account_id, order_id, discount_rp, status)
         VALUES ($1, $2, $3, $4, $5, 'RESERVED')",
    )
    .bind(promo.id)
    .bind(&account.phone_hash)
    .bind(account.account_id)
    .bind(order_id)
    .bind(amount_rp)
    .execute(&mut **tx)
    .await?;
    Ok(Some(TakenDiscount {
        amount_rp,
        label: promo.label(),
    }))
}

pub(crate) struct Voucher<'a> {
    pub title: &'a str,
    pub kind: &'a str,
    pub value: i64,
    pub max_discount_rp: i64,
    pub min_subtotal_rp: i64,
    pub valid_days: i64,
}

/// Voucher sekali pakai untuk satu nomor.
pub(crate) async fn issue_voucher_tx(
    tx: &mut Transaction<'_, Postgres>,
    voucher: &Voucher<'_>,
    account_id: Uuid,
    phone_hash: &str,
    now: DateTime<Utc>,
) -> AppResult<Uuid> {
    let id = sqlx::query_scalar(
        "INSERT INTO catalog_pricing.promos
             (title, kind, value, max_discount_rp, min_subtotal_rp, monthly_budget_rp,
              max_discount_per_phone_monthly_rp, quota_total, quota_per_phone,
              owner_account_id, owner_phone_hash, starts_at, ends_at)
         VALUES ($1, $2, $3, $4, $5, $4, 0, 1, 1, $6, $7, $8, $9) RETURNING id",
    )
    .bind(voucher.title)
    .bind(voucher.kind)
    .bind(voucher.value)
    .bind(voucher.max_discount_rp)
    .bind(voucher.min_subtotal_rp)
    .bind(account_id)
    .bind(phone_hash)
    .bind(now)
    .bind(now + Duration::days(voucher.valid_days))
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

pub(crate) async fn find_voucher_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<PromoView> {
    let promo: PromoTerms = sqlx::query_as(&terms_sql("p.id = $3"))
        .bind("")
        .bind(now)
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    let view = to_view(promo, Ok(0), &HashMap::new());
    Ok(PromoView {
        eligible: false,
        ..view
    })
}

#[derive(Debug, FromRow)]
pub struct ExpiringVoucher {
    pub id: Uuid,
    pub account_id: Uuid,
    pub title: String,
    pub max_discount_rp: i64,
}

/// Voucher pribadi yang belum dipakai dan berakhir dalam 3 hari.
pub async fn list_expiring_vouchers(
    pool: &PgPool,
    now: DateTime<Utc>,
) -> AppResult<Vec<ExpiringVoucher>> {
    let rows = sqlx::query_as(
        "SELECT p.id, p.owner_account_id AS account_id, p.title, p.max_discount_rp
         FROM catalog_pricing.promos p
         WHERE p.is_active AND p.owner_account_id IS NOT NULL
           AND p.ends_at > $1 AND p.ends_at <= $1 + make_interval(hours => $2)
           AND NOT EXISTS (SELECT 1 FROM catalog_pricing.promo_redemptions r
                           WHERE r.promo_id = p.id AND r.status IN ('RESERVED', 'USED'))",
    )
    .bind(now)
    .bind(EXPIRING_HOURS)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Serialize, FromRow, ToSchema)]
pub struct PromoReport {
    pub id: Uuid,
    pub code: Option<String>,
    pub title: Option<String>,
    pub kind: String,
    pub value: i64,
    pub max_discount_rp: i64,
    pub min_subtotal_rp: i64,
    pub monthly_budget_rp: i64,
    pub audience: String,
    pub quota_total: Option<i32>,
    pub is_active: bool,
    pub ends_at: Option<DateTime<Utc>>,
    /// Sudah dibayar pelanggan.
    pub used: i64,
    pub reserved: i64,
    pub discount_total_rp: i64,
    pub discount_month_rp: i64,
}

/// Promo umum beserta pemakaiannya; voucher pribadi tidak ditampilkan.
pub async fn list_promo_reports(pool: &PgPool) -> AppResult<Vec<PromoReport>> {
    let rows = sqlx::query_as(&format!(
        "SELECT p.id, p.code, p.title, p.kind, p.value, p.max_discount_rp, p.min_subtotal_rp,
                p.monthly_budget_rp, p.audience, p.quota_total, p.is_active, p.ends_at,
                COUNT(r.id) FILTER (WHERE r.status = 'USED') AS used,
                COUNT(r.id) FILTER (WHERE r.status = 'RESERVED') AS reserved,
                COALESCE(SUM(r.discount_rp), 0)::bigint AS discount_total_rp,
                COALESCE(SUM(r.discount_rp) FILTER (WHERE r.created_at >= {MONTH_START_WIB}), 0)
                    ::bigint AS discount_month_rp
         FROM catalog_pricing.promos p
         LEFT JOIN catalog_pricing.promo_redemptions r
           ON r.promo_id = p.id AND r.status IN ('RESERVED', 'USED')
         WHERE p.owner_phone_hash IS NULL
         GROUP BY p.id ORDER BY p.created_at DESC LIMIT 200"
    ))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PromoSwitch {
    pub is_active: bool,
}

pub async fn switch_promo(pool: &PgPool, id: Uuid, is_active: bool) -> AppResult<()> {
    let result = sqlx::query(
        "UPDATE catalog_pricing.promos SET is_active = $2
         WHERE id = $1 AND owner_phone_hash IS NULL",
    )
    .bind(id)
    .bind(is_active)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("Promo tidak ditemukan.".to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn promo() -> PromoTerms {
        PromoTerms {
            id: Uuid::nil(),
            code: None,
            title: Some("Pesanan pertama".to_owned()),
            kind: "PERCENT_BPS".to_owned(),
            value: 4_000,
            max_discount_rp: 15_000,
            min_subtotal_rp: 100_000,
            monthly_budget_rp: MONTHLY_BUDGET_RP,
            min_net_margin_rp: 0,
            audience: "NEW".to_owned(),
            services: Vec::new(),
            categories: Vec::new(),
            slots: Vec::new(),
            quiet_only: false,
            asap_allowed: true,
            quota_total: None,
            quota_per_phone: 1,
            starts_at: DateTime::UNIX_EPOCH,
            ends_at: None,
            is_personal: false,
            used_count: 0,
            month_used_rp: 0,
            phone_uses: 0,
        }
    }

    fn draft(subtotal: i64, app_fee: i64) -> PromoDraft {
        PromoDraft {
            service: "cuci".to_owned(),
            category: "ac".to_owned(),
            subtotal: Rupiah(subtotal),
            app_fee: Rupiah(app_fee),
            partner_commission: Rupiah(subtotal * 8 / 100),
            slot: Some("PAGI".to_owned()),
            is_from_plan: false,
            quiet_slots: None,
        }
    }

    fn limits() -> Limits {
        Limits {
            now: Utc::now(),
            is_new: true,
            is_winback: false,
            month_left: MONTHLY_BUDGET_RP,
            phone_month_left: MONTHLY_PER_PHONE_RP,
        }
    }

    fn outcome(promo: &PromoTerms, draft: &PromoDraft, limits: &Limits) -> Result<i64, String> {
        evaluate(promo, draft, limits, &HashMap::new()).unwrap()
    }

    #[test]
    fn a_discount_is_trimmed_to_the_fee_and_what_is_left_this_month() {
        // 40% dari 200.000 = 80.000, dibatasi 15.000.
        assert_eq!(
            outcome(&promo(), &draft(200_000, 20_000), &limits()),
            Ok(15_000)
        );
        // Biaya layanan hanya 10.000, jadi upah mitra tidak ikut terpotong.
        assert_eq!(
            outcome(&promo(), &draft(100_000, 10_000), &limits()),
            Ok(10_000)
        );
        let phone = Limits {
            phone_month_left: 4_000,
            ..limits()
        };
        assert_eq!(
            outcome(&promo(), &draft(200_000, 20_000), &phone),
            Ok(4_000)
        );
    }

    #[test]
    fn unmet_terms_are_explained() {
        let refused = |promo: &PromoTerms, draft: &PromoDraft, limits: &Limits, words: &str| {
            let reason = outcome(promo, draft, limits).unwrap_err();
            assert!(reason.contains(words), "{reason}");
        };
        refused(
            &promo(),
            &draft(99_000, 10_000),
            &limits(),
            "Minimal harga jasa",
        );
        let known = Limits {
            is_new: false,
            ..limits()
        };
        refused(&promo(), &draft(200_000, 20_000), &known, "pesanan pertama");
        let quiet = PromoTerms {
            quiet_only: true,
            ..promo()
        };
        refused(&quiet, &draft(200_000, 20_000), &limits(), "Isi alamat");
        let busy = PromoDraft {
            quiet_slots: Some(vec!["SIANG".to_owned()]),
            ..draft(200_000, 20_000)
        };
        refused(&quiet, &busy, &limits(), "jam sepi: siang");
        let used = PromoTerms {
            phone_uses: 1,
            ..promo()
        };
        refused(
            &used,
            &draft(200_000, 20_000),
            &limits(),
            "Sudah kamu pakai",
        );
    }
}
