//! Poin, level, check-in, dan ajak teman. 1 poin = Rp1.

use std::collections::HashSet;

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, Utc};
use identity::get_account_phone_hash;
use rand::Rng;
use serde::Serialize;
use shared::{AppError, AppResult, Rupiah};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    calculator::{PROMO_MIN_NET_MARGIN_RP, QuoteBreakdown, promo_fee_floor},
    promos::{PromoView, Voucher, find_voucher_tx, issue_voucher_tx},
    repo::MONTH_START_WIB,
};

const WELCOME_POINTS: i64 = 100;
const CHECKIN_POINTS: i64 = 10;
const RATING_POINTS: i64 = 50;
/// Lewat dari ini check-in tetap dihitung, tetapi poinnya 0.
const PAID_CHECKINS_PER_MONTH: i64 = 20;
const RUPIAH_PER_ORDER_POINT: i64 = 1_000;
pub const POINTS_MAX_PER_ORDER: i64 = 15_000;
pub const EXCHANGE_POINTS: i64 = 10_000;
const REFERRAL_MIN_SUBTOTAL_RP: i64 = 100_000;
const HISTORY_LIMIT: i64 = 50;
const GOLD_MIN_POINTS: i64 = 3_000;
const WIB_SECONDS: i32 = 7 * 3600;
/// Tanpa huruf dan angka yang mirip, supaya mudah dibacakan.
const CODE_ALPHABET: &[u8; 31] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

const EXCHANGE_VOUCHER: Voucher<'static> = Voucher {
    title: "Voucher tukar poin",
    kind: "FIXED_RP",
    value: 10_000,
    max_discount_rp: 10_000,
    min_subtotal_rp: 75_000,
    valid_days: 30,
};
const NEXT_ORDER_VOUCHER: Voucher<'static> = Voucher {
    title: "Voucher pesanan berikutnya",
    kind: "PERCENT_BPS",
    value: 1_000,
    max_discount_rp: 10_000,
    min_subtotal_rp: 100_000,
    valid_days: 30,
};
const REFERRAL_VOUCHER: Voucher<'static> = Voucher {
    title: "Voucher ajak teman",
    kind: "FIXED_RP",
    value: 15_000,
    max_discount_rp: 15_000,
    min_subtotal_rp: 100_000,
    valid_days: 60,
};

struct LevelDef {
    name: &'static str,
    min: i64,
    perk: &'static str,
}

const LEVELS: [LevelDef; 2] = [
    LevelDef {
        name: "Blue",
        min: 0,
        perk: "Poin dari setiap pesanan",
    },
    LevelDef {
        name: "Gold",
        min: GOLD_MIN_POINTS,
        perk: "Pesanan ditawarkan dulu ke partner dengan rating tertinggi",
    },
];

#[derive(Debug, Serialize)]
pub struct WeekDay {
    day: NaiveDate,
    checked: bool,
    today: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelRow {
    name: &'static str,
    min: i64,
    perk: &'static str,
    reached: bool,
    current: bool,
    perk_active: bool,
}

#[derive(Debug, Serialize)]
pub struct NextLevel {
    name: &'static str,
    min: i64,
    perk: &'static str,
}

#[derive(Debug, Serialize)]
pub struct CurrentLevel {
    name: &'static str,
    min: i64,
    next: Option<NextLevel>,
}

#[derive(Debug, Serialize)]
pub struct Mission {
    id: &'static str,
    title: &'static str,
    progress: u8,
    target: u8,
    points: i64,
    done: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewardsSummary {
    points: i64,
    earned_points: i64,
    streak: i64,
    checked_in_today: bool,
    checkin_points: i64,
    week: Vec<WeekDay>,
    level: CurrentLevel,
    levels: Vec<LevelRow>,
    missions: Vec<Mission>,
}

fn wib_day(now: DateTime<Utc>) -> AppResult<NaiveDate> {
    FixedOffset::east_opt(WIB_SECONDS)
        .map(|wib| now.with_timezone(&wib).date_naive())
        .ok_or_else(|| AppError::Internal("Zona WIB tidak dikenal.".to_owned()))
}

/// Hari check-in berturut-turut sampai hari ini, atau sampai kemarin bila hari ini belum.
fn streak(days: &HashSet<NaiveDate>, today: NaiveDate) -> i64 {
    let skipped = i64::from(!days.contains(&today));
    (skipped..)
        .take_while(|n| days.contains(&(today - Duration::days(*n))))
        .count() as i64
}

/// Nilai balikan `false` berarti hadiah ini sudah pernah diberikan.
async fn award_tx(
    tx: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
    kind: &str,
    ref_id: &str,
    points: i64,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let result = sqlx::query(
        "INSERT INTO catalog_pricing.reward_events (account_id, kind, ref_id, points, day, created_at)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(account_id)
    .bind(kind)
    .bind(ref_id)
    .bind(points)
    .bind(wib_day(now)?)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Sekali seumur nomor, bukan seumur akun.
async fn claim_phone_tx(
    tx: &mut Transaction<'_, Postgres>,
    phone_hash: &str,
    kind: &str,
) -> AppResult<bool> {
    let result = sqlx::query(
        "INSERT INTO catalog_pricing.reward_phone_claims (phone_hash, kind)
         VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(phone_hash)
    .bind(kind)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Mengunci poin akun supaya dua permintaan bersamaan tidak memakai poin yang sama.
async fn lock_points_tx(tx: &mut Transaction<'_, Postgres>, account_id: Uuid) -> AppResult<i64> {
    sqlx::query(
        "INSERT INTO catalog_pricing.reward_accounts (account_id) VALUES ($1)
         ON CONFLICT (account_id) DO UPDATE SET account_id = EXCLUDED.account_id",
    )
    .bind(account_id)
    .execute(&mut **tx)
    .await?;
    let points = sqlx::query_scalar(
        "SELECT COALESCE(SUM(points), 0)::bigint FROM catalog_pricing.reward_events
         WHERE account_id = $1",
    )
    .bind(account_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(points)
}

pub async fn summary(
    pool: &PgPool,
    account_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<RewardsSummary> {
    let today = wib_day(now)?;
    if let Some(phone_hash) = get_account_phone_hash(pool, account_id).await? {
        let mut tx = pool.begin().await?;
        if claim_phone_tx(&mut tx, &phone_hash, "WELCOME").await? {
            award_tx(
                &mut tx,
                account_id,
                "WELCOME",
                "welcome",
                WELCOME_POINTS,
                now,
            )
            .await?;
        }
        tx.commit().await?;
    }
    let (points, earned, has_rated_today, paid_checkins): (i64, i64, bool, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(points), 0)::bigint,
                COALESCE(SUM(points) FILTER (WHERE points > 0), 0)::bigint,
                COALESCE(BOOL_OR(kind = 'RATING' AND day = $2), FALSE),
                COUNT(*) FILTER (WHERE kind = 'CHECKIN' AND points > 0 AND day <> $2
                                   AND date_trunc('month', day) = date_trunc('month', $2::date))
         FROM catalog_pricing.reward_events WHERE account_id = $1",
    )
    .bind(account_id)
    .bind(today)
    .fetch_one(pool)
    .await?;
    let days: Vec<NaiveDate> = sqlx::query_scalar(
        "SELECT day FROM catalog_pricing.reward_events WHERE account_id = $1 AND kind = 'CHECKIN'",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await?;
    let days: HashSet<NaiveDate> = days.into_iter().collect();
    let monday = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
    // Level dari poin yang pernah didapat; menukar poin tidak menurunkan level.
    let current = usize::from(earned >= GOLD_MIN_POINTS);
    Ok(RewardsSummary {
        points,
        earned_points: earned,
        streak: streak(&days, today),
        checked_in_today: days.contains(&today),
        checkin_points: checkin_points(paid_checkins),
        week: (0..7)
            .map(|n| monday + Duration::days(n))
            .map(|day| WeekDay {
                day,
                checked: days.contains(&day),
                today: day == today,
            })
            .collect(),
        level: CurrentLevel {
            name: LEVELS[current].name,
            min: LEVELS[current].min,
            next: LEVELS.get(current + 1).map(|l| NextLevel {
                name: l.name,
                min: l.min,
                perk: l.perk,
            }),
        },
        levels: LEVELS
            .iter()
            .enumerate()
            .map(|(i, l)| LevelRow {
                name: l.name,
                min: l.min,
                perk: l.perk,
                reached: i <= current,
                current: i == current,
                perk_active: true,
            })
            .collect(),
        missions: vec![Mission {
            id: "rate",
            title: "Beri nilai partner",
            progress: u8::from(has_rated_today),
            target: 1,
            points: RATING_POINTS,
            done: has_rated_today,
        }],
    })
}

fn checkin_points(paid_this_month: i64) -> i64 {
    if paid_this_month >= PAID_CHECKINS_PER_MONTH {
        0
    } else {
        CHECKIN_POINTS
    }
}

pub async fn check_in(
    pool: &PgPool,
    account_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<RewardsSummary> {
    let today = wib_day(now)?;
    let points = summary(pool, account_id, now).await?.checkin_points;
    let mut tx = pool.begin().await?;
    award_tx(
        &mut tx,
        account_id,
        "CHECKIN",
        &today.to_string(),
        points,
        now,
    )
    .await?;
    tx.commit().await?;
    summary(pool, account_id, now).await
}

#[derive(Debug, FromRow)]
struct EventRow {
    id: Uuid,
    kind: String,
    points: i64,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PointsEvent {
    id: Uuid,
    label: &'static str,
    kind: String,
    points: i64,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct WayToEarn {
    label: &'static str,
    points: String,
}

#[derive(Debug, Serialize)]
pub struct PointsHistory {
    items: Vec<PointsEvent>,
    ways: Vec<WayToEarn>,
}

pub async fn history(pool: &PgPool, account_id: Uuid) -> AppResult<PointsHistory> {
    let rows: Vec<EventRow> = sqlx::query_as(
        "SELECT id, kind, points, created_at FROM catalog_pricing.reward_events
         WHERE account_id = $1 AND points > 0 ORDER BY created_at DESC LIMIT $2",
    )
    .bind(account_id)
    .bind(HISTORY_LIMIT)
    .fetch_all(pool)
    .await?;
    let way = |label, points: String| WayToEarn { label, points };
    Ok(PointsHistory {
        items: rows
            .into_iter()
            .map(|row| PointsEvent {
                id: row.id,
                label: match row.kind.as_str() {
                    "WELCOME" => "Bonus bergabung",
                    "CHECKIN" => "Check-in harian",
                    "ORDER_COMPLETED" => "Pesanan selesai",
                    "RATING" => "Memberi nilai partner",
                    "REFERRAL" => "Ajak teman",
                    _ => "Tukar poin jadi voucher",
                },
                kind: row.kind,
                points: row.points,
                created_at: row.created_at,
            })
            .collect(),
        ways: vec![
            way(
                "Pesanan selesai",
                format!("{} = 1 poin", Rupiah(RUPIAH_PER_ORDER_POINT)),
            ),
            way("Memberi nilai partner", RATING_POINTS.to_string()),
            way("Check-in harian", CHECKIN_POINTS.to_string()),
        ],
    })
}

#[derive(Debug, Serialize)]
pub struct Exchanged {
    promo: PromoView,
    points: i64,
}

/// Menukar poin menjadi voucher pribadi, sekali sebulan.
pub async fn exchange(pool: &PgPool, account_id: Uuid, now: DateTime<Utc>) -> AppResult<Exchanged> {
    let phone_hash = get_account_phone_hash(pool, account_id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let mut tx = pool.begin().await?;
    let points = lock_points_tx(&mut tx, account_id).await?;
    if points < EXCHANGE_POINTS {
        return Err(AppError::Validation(
            "Poin belum cukup. Perlu 10.000 poin.".to_owned(),
        ));
    }
    let has_exchanged: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM catalog_pricing.reward_events
                        WHERE account_id = $1 AND kind = 'EXCHANGE' AND ref_id LIKE 'voucher:%'
                          AND created_at >= {MONTH_START_WIB})"
    ))
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if has_exchanged {
        return Err(AppError::Conflict(
            "Tukar poin bisa sekali sebulan.".to_owned(),
        ));
    }
    let id = issue_voucher_tx(&mut tx, &EXCHANGE_VOUCHER, account_id, &phone_hash, now).await?;
    award_tx(
        &mut tx,
        account_id,
        "EXCHANGE",
        &format!("voucher:{id}"),
        -EXCHANGE_POINTS,
        now,
    )
    .await?;
    let promo = find_voucher_tx(&mut tx, id, now).await?;
    tx.commit().await?;
    Ok(Exchanged {
        promo,
        points: points - EXCHANGE_POINTS,
    })
}

/// Memakai poin untuk satu pesanan; tidak pernah memotong upah mitra. Mengembalikan rupiahnya.
pub async fn take_points_tx(
    tx: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
    order_id: Uuid,
    money: &QuoteBreakdown,
    now: DateTime<Utc>,
) -> AppResult<i64> {
    let floor = promo_fee_floor(money.partner_commission, PROMO_MIN_NET_MARGIN_RP)?;
    let room = money.app_fee.checked_sub(floor)?.as_i64();
    let points = lock_points_tx(tx, account_id)
        .await?
        .min(room)
        .min(POINTS_MAX_PER_ORDER);
    if points <= 0 {
        return Ok(0);
    }
    award_tx(
        tx,
        account_id,
        "EXCHANGE",
        &format!("order:{order_id}"),
        -points,
        now,
    )
    .await?;
    Ok(points)
}

/// Poin kembali bila pesanannya batal atau kedaluwarsa.
pub(crate) async fn return_points_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_ids: &[Uuid],
) -> AppResult<()> {
    let refs: Vec<String> = order_ids.iter().map(|id| format!("order:{id}")).collect();
    sqlx::query(
        "DELETE FROM catalog_pricing.reward_events WHERE kind = 'EXCHANGE' AND ref_id = ANY($1)",
    )
    .bind(&refs)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub struct PaidOrder {
    pub id: Uuid,
    pub customer_id: Uuid,
    pub total_rp: i64,
    pub subtotal_rp: i64,
}

/// Poin pesanan, lalu hadiah pesanan pertama nomor itu: voucher untuk pelanggan dan pengajaknya.
pub async fn reward_paid_order_tx(
    tx: &mut Transaction<'_, Postgres>,
    order: &PaidOrder,
    now: DateTime<Utc>,
) -> AppResult<()> {
    award_tx(
        tx,
        order.customer_id,
        "ORDER_COMPLETED",
        &order.id.to_string(),
        order.total_rp / RUPIAH_PER_ORDER_POINT,
        now,
    )
    .await?;
    let Some(phone_hash) = get_account_phone_hash(&mut **tx, order.customer_id).await? else {
        return Ok(());
    };
    if !claim_phone_tx(tx, &phone_hash, "FIRST_ORDER").await? {
        return Ok(());
    }
    issue_voucher_tx(tx, &NEXT_ORDER_VOUCHER, order.customer_id, &phone_hash, now).await?;
    if order.subtotal_rp < REFERRAL_MIN_SUBTOTAL_RP {
        return Ok(());
    }
    let inviter: Option<Uuid> = sqlx::query_scalar(
        "SELECT referred_by FROM catalog_pricing.reward_accounts
         WHERE account_id = $1 AND referred_by IS NOT NULL",
    )
    .bind(order.customer_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(inviter) = inviter else {
        return Ok(());
    };
    let Some(inviter_hash) = get_account_phone_hash(&mut **tx, inviter).await? else {
        return Ok(());
    };
    issue_voucher_tx(tx, &REFERRAL_VOUCHER, inviter, &inviter_hash, now).await?;
    // Catatan 0 poin supaya jumlah teman yang berhasil tetap terhitung.
    award_tx(
        tx,
        inviter,
        "REFERRAL",
        &order.customer_id.to_string(),
        0,
        now,
    )
    .await?;
    Ok(())
}

pub async fn reward_rating(
    pool: &PgPool,
    account_id: Uuid,
    order_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    award_tx(
        &mut tx,
        account_id,
        "RATING",
        &order_id.to_string(),
        RATING_POINTS,
        now,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Level Gold: pesanannya ditawarkan dulu ke mitra dengan nilai tertinggi.
pub async fn is_gold(pool: &PgPool, account_id: Uuid) -> AppResult<bool> {
    let earned: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(points), 0)::bigint FROM catalog_pricing.reward_events
         WHERE account_id = $1 AND points > 0",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    Ok(earned >= GOLD_MIN_POINTS)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Referral {
    code: String,
    points: i64,
    voucher: i64,
    invited: i64,
    rewarded: i64,
    can_claim: bool,
    claimed: bool,
}

pub(crate) fn readable_code() -> String {
    let mut rng = rand::rngs::OsRng;
    (0..6)
        .map(|_| char::from(CODE_ALPHABET[rng.gen_range(0..CODE_ALPHABET.len())]))
        .collect()
}

async fn has_paid_order(pool: &PgPool, account_id: Uuid) -> AppResult<bool> {
    let has_paid = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM catalog_pricing.reward_events
                        WHERE account_id = $1 AND kind = 'ORDER_COMPLETED')",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    Ok(has_paid)
}

/// Kode ajak teman milik akun; dibuat saat pertama diminta.
pub async fn referral(pool: &PgPool, account_id: Uuid) -> AppResult<Referral> {
    let (code, referred_by): (String, Option<Uuid>) = sqlx::query_as(
        "INSERT INTO catalog_pricing.reward_accounts AS a (account_id, referral_code)
         VALUES ($1, $2)
         ON CONFLICT (account_id)
         DO UPDATE SET referral_code = COALESCE(a.referral_code, EXCLUDED.referral_code)
         RETURNING referral_code, referred_by",
    )
    .bind(account_id)
    .bind(readable_code())
    .fetch_one(pool)
    .await?;
    let (invited, rewarded): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM catalog_pricing.reward_accounts WHERE referred_by = $1),
                (SELECT COUNT(*) FROM catalog_pricing.reward_events
                 WHERE account_id = $1 AND kind = 'REFERRAL')",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    Ok(Referral {
        code,
        points: 0,
        voucher: REFERRAL_VOUCHER.value,
        invited,
        rewarded,
        can_claim: referred_by.is_none() && !has_paid_order(pool, account_id).await?,
        claimed: referred_by.is_some(),
    })
}

pub async fn claim_referral(pool: &PgPool, account_id: Uuid, code: &str) -> AppResult<Referral> {
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT account_id FROM catalog_pricing.reward_accounts WHERE referral_code = UPPER($1)",
    )
    .bind(code.trim())
    .fetch_optional(pool)
    .await?;
    let owner =
        owner.ok_or_else(|| AppError::Validation("Kode teman tidak ditemukan.".to_owned()))?;
    if owner == account_id {
        return Err(AppError::Validation(
            "Tidak bisa memakai kode sendiri.".to_owned(),
        ));
    }
    if has_paid_order(pool, account_id).await? {
        return Err(AppError::Conflict(
            "Kode teman hanya untuk pelanggan yang belum pernah memesan.".to_owned(),
        ));
    }
    let result = sqlx::query(
        "INSERT INTO catalog_pricing.reward_accounts AS a (account_id, referred_by)
         VALUES ($1, $2)
         ON CONFLICT (account_id) DO UPDATE SET referred_by = EXCLUDED.referred_by
         WHERE a.referred_by IS NULL",
    )
    .bind(account_id)
    .bind(owner)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Kode teman sudah dipakai sebelumnya.".to_owned(),
        ));
    }
    referral(pool, account_id).await
}

/// Poin, kode, dan voucher hilang bersama akunnya; catatan sekali seumur nomor tetap ada.
pub(crate) async fn forget_account_tx(
    tx: &mut Transaction<'_, Postgres>,
    account_id: Uuid,
) -> AppResult<()> {
    for statement in [
        "DELETE FROM catalog_pricing.reward_events WHERE account_id = $1",
        "DELETE FROM catalog_pricing.reward_accounts WHERE account_id = $1",
        "DELETE FROM catalog_pricing.promo_claims WHERE account_id = $1",
        "UPDATE catalog_pricing.promos SET is_active = FALSE, owner_account_id = NULL
         WHERE owner_account_id = $1",
    ] {
        sqlx::query(statement)
            .bind(account_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_streak_survives_until_the_day_ends() {
        let day = |d| NaiveDate::from_ymd_opt(2027, 1, d).unwrap();
        let days = HashSet::from([day(1), day(3), day(4), day(5)]);
        assert_eq!(streak(&days, day(5)), 3);
        assert_eq!(streak(&days, day(6)), 3);
        assert_eq!(streak(&days, day(7)), 0);
    }
}
