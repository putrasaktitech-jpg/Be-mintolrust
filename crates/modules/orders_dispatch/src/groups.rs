//! Pesan bareng: beberapa rumah berdekatan di satu jadwal dengan satu mitra.

use std::collections::HashMap;

use catalog_pricing::{
    calculator::discount_room, list_service_categories, release_discounts_tx,
    rewards::readable_code, wilayah,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use identity::{find_account_names, get_account_phone_hash, hash_phone, phone};
use partner::list_capable_partners;
use shared::{AppError, AppResult, LatLng, Rupiah};
use sqlx::{FromRow, PgExecutor, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    dispatch::{category_of, need_of},
    intake::order_items,
    repo::{self, ORDER_COLUMNS, OrderRow},
    schedule::{ensure_visit_bookable, local_clock, visit_window_start},
    state_machine::VisitSlot,
};

pub const MAX_HOUSES: usize = 4;
pub const MAX_UNITS: i32 = 6;
/// Jumlah rumah dan persen potongan biaya layanannya.
pub const DISCOUNT_TIERS: [(usize, i64); 3] = [(2, 25), (3, 35), (4, 45)];
/// Batas gabung sekian jam sebelum jam kunjungan dimulai.
const JOIN_CUTOFF_HOURS: i64 = 2;
const INVITE_MINUTES: i64 = 60;
const CODE_ATTEMPTS: usize = 5;
const GROUP_COLUMNS: &str = "id, code, host_id, place_label, area_label, district_code, category,
    location_mode, anchor_lat, anchor_lng, visit_date, visit_slot";
/// Pesanan yang dihitung sebagai rumah di grup.
const LIVE: [&str; 7] = [
    "SEARCHING",
    "ASSIGNED",
    "ON_THE_WAY",
    "ARRIVED",
    "IN_PROGRESS",
    "AWAITING_PAYMENT",
    "COMPLETED",
];
/// Belum ditagih, jadi biaya layanannya masih bisa turun.
const DISCOUNTABLE: [&str; 5] = [
    "SEARCHING",
    "ASSIGNED",
    "ON_THE_WAY",
    "ARRIVED",
    "IN_PROGRESS",
];

#[derive(Debug, Clone, FromRow)]
pub struct GroupRow {
    pub id: Uuid,
    pub code: String,
    pub host_id: Uuid,
    pub place_label: String,
    pub area_label: String,
    pub district_code: String,
    pub category: String,
    pub location_mode: String,
    pub anchor_lat: Option<f64>,
    pub anchor_lng: Option<f64>,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
}

impl GroupRow {
    #[must_use]
    pub fn max_radius_m(&self) -> i64 {
        if self.location_mode == "CLUSTER" {
            300
        } else {
            100
        }
    }

    #[must_use]
    pub fn anchor(&self) -> Option<LatLng> {
        crate::pool::point(self.anchor_lat, self.anchor_lng)
    }
}

/// Grup beserta rumah yang masih ikut, sesuai urutan kunjungan.
#[derive(Debug, Clone)]
pub struct Group {
    pub row: GroupRow,
    pub orders: Vec<OrderRow>,
    pub host_name: Option<String>,
}

#[must_use]
pub fn order_units(order: &OrderRow) -> i32 {
    order.units + order_items(order).iter().map(|i| i.line.units).sum::<i32>()
}

impl Group {
    #[must_use]
    pub fn total_units(&self) -> i32 {
        self.orders.iter().map(order_units).sum()
    }

    #[must_use]
    pub fn is_full(&self) -> bool {
        self.orders.len() >= MAX_HOUSES || self.total_units() >= MAX_UNITS
    }

    pub fn join_until(&self) -> AppResult<DateTime<Utc>> {
        join_until(
            self.row.visit_date,
            VisitSlot::parse(&self.row.visit_slot)?,
            &self.row.district_code,
        )
    }

    pub fn is_open(&self, now: DateTime<Utc>) -> AppResult<bool> {
        Ok(!self.is_full() && now < self.join_until()?)
    }
}

fn join_until(date: NaiveDate, slot: VisitSlot, district_code: &str) -> AppResult<DateTime<Utc>> {
    visit_window_start(date, slot, district_code)?
        .map(|start| start - Duration::hours(JOIN_CUTOFF_HOURS))
        .ok_or_else(|| AppError::Validation("Pilih jam kunjungan untuk pesan bareng.".to_owned()))
}

fn closed(group: &Group) -> AppError {
    AppError::Conflict(
        if group.is_full() {
            "Grup pesan bareng sudah penuh. Buka kloter baru di lokasi ini."
        } else {
            "Waktu bergabung grup ini sudah lewat."
        }
        .to_owned(),
    )
}

fn plain_code(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

#[derive(Debug, Clone)]
pub struct NewGroup {
    pub place_label: String,
    pub district_code: String,
    pub date: NaiveDate,
    pub slot: VisitSlot,
    pub category: String,
    pub is_cluster: bool,
    pub location: Option<LatLng>,
}

pub async fn create_group(
    pool: &PgPool,
    host_id: Uuid,
    input: &NewGroup,
    now: DateTime<Utc>,
) -> AppResult<Uuid> {
    let place = wilayah::find_district(&input.district_code)?
        .ok_or_else(|| AppError::Validation("Kecamatan tidak ditemukan.".to_owned()))?;
    ensure_visit_bookable(input.date, input.slot, &place.district.code, now)?;
    if join_until(input.date, input.slot, &place.district.code)? <= now {
        return Err(AppError::Validation(
            "Jadwal terlalu dekat untuk mengajak tetangga. Pilih jam lain.".to_owned(),
        ));
    }
    if input.location.is_some_and(|p| !p.is_in_indonesia()) {
        return Err(AppError::Validation(
            "Titik lokasi di luar Indonesia.".to_owned(),
        ));
    }
    let categories = list_service_categories(pool).await?;
    if !categories.iter().any(|c| c.id == input.category) {
        return Err(AppError::Validation(
            "Kategori layanan grup tidak dikenali.".to_owned(),
        ));
    }
    for _ in 0..CODE_ATTEMPTS {
        let id: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO orders_dispatch.service_groups
                 (code, host_id, place_label, area_label, district_code, category, location_mode,
                  anchor_lat, anchor_lng, visit_date, visit_slot)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (code) DO NOTHING RETURNING id",
        )
        .bind(readable_code())
        .bind(host_id)
        .bind(&input.place_label)
        .bind(format!("{}, {}", place.district.name, place.regency.name))
        .bind(&place.district.code)
        .bind(&input.category)
        .bind(if input.is_cluster {
            "CLUSTER"
        } else {
            "GEDUNG"
        })
        .bind(input.location.map(|p| p.lat))
        .bind(input.location.map(|p| p.lng))
        .bind(input.date)
        .bind(input.slot.as_str())
        .fetch_optional(pool)
        .await?;
        if let Some(id) = id {
            return Ok(id);
        }
    }
    Err(AppError::Internal(
        "Kode pesan bareng gagal dibuat.".to_owned(),
    ))
}

pub async fn find_group_by_code(pool: &PgPool, code: &str) -> AppResult<GroupRow> {
    let sql = format!("SELECT {GROUP_COLUMNS} FROM orders_dispatch.service_groups WHERE code = $1");
    sqlx::query_as(&sql)
        .bind(plain_code(code))
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::NotFound("Kode pesan bareng tidak ditemukan.".to_owned()))
}

async fn list_live_orders(db: impl PgExecutor<'_>, group_ids: &[Uuid]) -> AppResult<Vec<OrderRow>> {
    let sql = format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders
         WHERE group_id = ANY($1) AND status = ANY($2)
         ORDER BY stop_sequence, created_at"
    );
    let orders = sqlx::query_as(&sql)
        .bind(group_ids)
        .bind(&LIVE[..])
        .fetch_all(db)
        .await?;
    Ok(orders)
}

pub async fn load_groups(pool: &PgPool, ids: &[Uuid]) -> AppResult<HashMap<Uuid, Group>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let sql =
        format!("SELECT {GROUP_COLUMNS} FROM orders_dispatch.service_groups WHERE id = ANY($1)");
    let rows: Vec<GroupRow> = sqlx::query_as(&sql).bind(ids).fetch_all(pool).await?;
    let hosts: Vec<Uuid> = rows.iter().map(|g| g.host_id).collect();
    let mut names = find_account_names(pool, &hosts).await?;
    let mut by_group: HashMap<Uuid, Vec<OrderRow>> = HashMap::new();
    for order in list_live_orders(pool, ids).await? {
        if let Some(group_id) = order.group_id {
            by_group.entry(group_id).or_default().push(order);
        }
    }
    Ok(rows
        .into_iter()
        .map(|row| {
            let group = Group {
                orders: by_group.remove(&row.id).unwrap_or_default(),
                host_name: names.remove(&row.host_id).filter(|n| !n.trim().is_empty()),
                row,
            };
            (group.row.id, group)
        })
        .collect())
}

pub async fn load_group(pool: &PgPool, id: Uuid) -> AppResult<Group> {
    load_groups(pool, &[id])
        .await?
        .remove(&id)
        .ok_or_else(|| AppError::NotFound("Kode pesan bareng tidak ditemukan.".to_owned()))
}

pub(crate) struct JoinRequest<'a> {
    pub customer_id: Uuid,
    pub category: &'a str,
    pub district_code: &'a str,
    pub units: i32,
    pub location: Option<LatLng>,
}

pub(crate) struct Joined {
    pub stop_sequence: i32,
    /// Mitra yang sudah memegang rumah lain di grup ini ditawari lebih dulu.
    pub mitra_id: Option<Uuid>,
}

/// Mengunci grup sampai transaksi selesai, supaya dua tetangga tidak berebut tempat terakhir.
pub(crate) async fn lock_group_tx(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
) -> AppResult<GroupRow> {
    let sql = format!(
        "SELECT {GROUP_COLUMNS} FROM orders_dispatch.service_groups WHERE id = $1 FOR UPDATE"
    );
    let row = sqlx::query_as(&sql)
        .bind(group_id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row)
}

pub(crate) async fn join_tx(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
    request: &JoinRequest<'_>,
    now: DateTime<Utc>,
) -> AppResult<Joined> {
    let row = lock_group_tx(tx, group_id).await?;
    let orders = list_live_orders(&mut **tx, &[group_id]).await?;
    let group = Group {
        row,
        orders,
        host_name: None,
    };
    check_join(&group, request, now)?;
    if let Some(at) = request.location
        && group.row.anchor().is_none()
        && group.row.host_id == request.customer_id
    {
        sqlx::query(
            "UPDATE orders_dispatch.service_groups SET anchor_lat = $2, anchor_lng = $3
             WHERE id = $1",
        )
        .bind(group_id)
        .bind(at.lat)
        .bind(at.lng)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Joined {
        stop_sequence: group.orders.len() as i32 + 1,
        mitra_id: group.orders.iter().find_map(|o| o.mitra_id),
    })
}

fn check_join(group: &Group, request: &JoinRequest<'_>, now: DateTime<Utc>) -> AppResult<()> {
    if !group.is_open(now)? {
        return Err(closed(group));
    }
    if group.row.district_code != request.district_code {
        return Err(AppError::Validation(format!(
            "Servis bareng ini untuk alamat di {}.",
            group.row.area_label
        )));
    }
    if group.row.category != request.category {
        return Err(AppError::Validation(
            "Grup ini untuk jenis layanan lain. Buat grup baru untuk layanan ini.".to_owned(),
        ));
    }
    if group
        .orders
        .iter()
        .any(|o| o.customer_id == request.customer_id)
    {
        return Err(AppError::Conflict(
            "Kamu sudah bergabung di grup ini. Cek pesananmu di lobi grup.".to_owned(),
        ));
    }
    let units_left = MAX_UNITS - group.total_units();
    if request.units > units_left {
        return Err(AppError::Conflict(format!(
            "Sisa kuota grup ini tinggal {units_left} unit. Kurangi jumlah unit atau buka kloter baru."
        )));
    }
    let meters = group
        .row
        .anchor()
        .zip(request.location)
        .map(|(anchor, at)| anchor.distance_meters(at));
    let limit = group.row.max_radius_m();
    if let Some(far) = meters.filter(|m| *m > limit as f64) {
        return Err(AppError::Validation(format!(
            "Titik lokasimu berjarak {far:.0} m dari titik grup (maks. {limit} m). Pilih titik di area yang sama atau pesan sendiri."
        )));
    }
    Ok(())
}

/// Dibulatkan ke Rp1.000, paling sedikit Rp1.000.
fn fee_discount(houses: usize, app_fee_rp: i64) -> i64 {
    let percent = DISCOUNT_TIERS
        .iter()
        .rev()
        .find(|(needed, _)| houses >= *needed)
        .map_or(0, |(_, percent)| *percent);
    if percent == 0 {
        return 0;
    }
    ((app_fee_rp * percent + 50_000) / 100_000 * 1_000)
        .max(1_000)
        .min(app_fee_rp)
}

/// Dihitung ulang untuk semua rumah setiap ada yang bergabung. Hanya menggantikan potongan lain
/// bila lebih besar; promo atau poin yang digantikan dikembalikan ke pemiliknya.
pub(crate) async fn share_discount_tx(
    tx: &mut Transaction<'_, Postgres>,
    group_id: Uuid,
) -> AppResult<()> {
    let houses = list_live_orders(&mut **tx, &[group_id]).await?.len();
    let sql = format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders
         WHERE group_id = $1 AND status = ANY($2) ORDER BY id FOR UPDATE"
    );
    let orders: Vec<OrderRow> = sqlx::query_as(&sql)
        .bind(group_id)
        .bind(&DISCOUNTABLE[..])
        .fetch_all(&mut **tx)
        .await?;
    for order in orders {
        let room = discount_room(
            Rupiah(order.app_fee_rp),
            Rupiah(order.partner_commission_rp),
        )?;
        let discount = fee_discount(houses, order.app_fee_rp).min(room);
        if discount <= order.promo_discount_rp {
            continue;
        }
        if order.discount_kind.as_deref() != Some("GROUP") {
            release_discounts_tx(tx, &[order.id]).await?;
        }
        sqlx::query(
            "UPDATE orders_dispatch.orders
             SET locked_total_rp = locked_total_rp + promo_discount_rp - $2,
                 promo_discount_rp = $2, discount_kind = 'GROUP',
                 discount_label = 'Potongan pesan bareng', updated_at = NOW()
             WHERE id = $1",
        )
        .bind(order.id)
        .bind(discount)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Rumah lain di grup tawaran ini yang ikut diterima mitra: masih mencari, mitranya mampu
/// mengerjakannya, dan tidak sedang menghindari pelanggannya.
pub async fn list_joint_stops(
    pool: &PgPool,
    order: &OrderRow,
    mitra_id: Uuid,
) -> AppResult<Vec<Uuid>> {
    let Some(group_id) = order.group_id else {
        return Ok(Vec::new());
    };
    let mut joint = Vec::new();
    for other in list_live_orders(pool, &[group_id]).await? {
        if other.id == order.id || other.status != "SEARCHING" || other.needs_slot_at.is_some() {
            continue;
        }
        let category = category_of(pool, &other.service_code).await?;
        let capable = list_capable_partners(pool, &need_of(&other, &category)).await?;
        let avoiding = repo::list_mitras_avoiding_customer(pool, other.customer_id).await?;
        if capable.iter().any(|p| p.id == mitra_id) && !avoiding.contains(&mitra_id) {
            joint.push(other.id);
        }
    }
    Ok(joint)
}

pub async fn set_delegate_code(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
    is_delegated: bool,
) -> AppResult<Uuid> {
    let missing = || AppError::NotFound("Pesanan grup tidak ditemukan.".to_owned());
    let order = repo::find_order_by_id(pool, order_id)
        .await?
        .filter(|o| o.customer_id == customer_id)
        .ok_or_else(missing)?;
    let group_id = order.group_id.ok_or_else(missing)?;
    let updated = sqlx::query(
        "UPDATE orders_dispatch.orders SET delegate_code_to_host = $2, updated_at = NOW()
         WHERE id = $1 AND status NOT IN ('COMPLETED', 'CANCELLED', 'EXPIRED')",
    )
    .bind(order_id)
    .bind(is_delegated)
    .execute(pool)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Pengaturan kode mulai hanya berlaku selama pesanan belum selesai.".to_owned(),
        ));
    }
    Ok(group_id)
}

#[derive(Debug)]
pub struct SavedInvite {
    /// "+62812-xxxx-1234".
    pub masked_phone: String,
    pub until: String,
}

/// Dari halaman undangan: begitu nomor ini masuk ke aplikasi, lobi grupnya langsung terbuka.
pub async fn save_invite(
    pool: &PgPool,
    group: &Group,
    raw_phone: &str,
    now: DateTime<Utc>,
) -> AppResult<SavedInvite> {
    let phone = phone::normalize_indonesian_phone(raw_phone)?;
    if !group.is_open(now)? {
        return Err(closed(group));
    }
    let expires_at = now + Duration::minutes(INVITE_MINUTES);
    sqlx::query("DELETE FROM orders_dispatch.group_pending_invites WHERE expires_at <= $1")
        .bind(now)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO orders_dispatch.group_pending_invites (phone_hash, group_id, expires_at)
         VALUES ($1, $2, $3)
         ON CONFLICT (phone_hash)
         DO UPDATE SET group_id = EXCLUDED.group_id, expires_at = EXCLUDED.expires_at",
    )
    .bind(hash_phone(&phone))
    .bind(group.row.id)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(SavedInvite {
        masked_phone: format!("{}-xxxx-{}", &phone[..6], &phone[phone.len() - 4..]),
        until: local_clock(expires_at, &group.row.district_code)?,
    })
}

/// Undangan yang menunggu nomor akun ini; hanya dibuka sekali.
pub async fn take_invite(
    pool: &PgPool,
    account_id: Uuid,
    now: DateTime<Utc>,
) -> AppResult<Option<Uuid>> {
    let Some(phone_hash) = get_account_phone_hash(pool, account_id).await? else {
        return Ok(None);
    };
    let invite: Option<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "DELETE FROM orders_dispatch.group_pending_invites WHERE phone_hash = $1
         RETURNING group_id, expires_at",
    )
    .bind(phone_hash)
    .fetch_optional(pool)
    .await?;
    Ok(invite
        .filter(|(_, expires_at)| *expires_at > now)
        .map(|(group_id, _)| group_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_houses_cut_more_of_the_app_fee() {
        assert_eq!(fee_discount(1, 20_000), 0);
        assert_eq!(fee_discount(2, 20_000), 5_000);
        assert_eq!(fee_discount(3, 20_000), 7_000);
        assert_eq!(fee_discount(4, 20_000), 9_000);
        // 25% dari 15.000 = 3.750, dibulatkan ke 4.000.
        assert_eq!(fee_discount(2, 15_000), 4_000);
        assert_eq!(fee_discount(2, 800), 800);
    }

    #[test]
    fn codes_survive_chat_formatting() {
        assert_eq!(plain_code(" ab-c 23x\n"), "ABC23X");
    }
}
