//! Aturan pekerjaan dari sisi mitra. `/v1` dan aplikasi memakai fungsi yang sama, jadi pemeriksaan
//! lokasi, kode, dan foto tidak bisa dilewati lewat salah satunya.

use chrono::{DateTime, Duration, Utc};
use partner::shift::ensure_in_indonesia;
use shared::{AppError, AppResult, LatLng};
use sqlx::PgPool;
use trust_ops::{insert_outbox_event_tx, open_support_ticket_tx};
use uuid::Uuid;

use crate::{
    dispatch::{find_replacement, top_up_offers},
    partner_quality::{refresh_quality, review_offers},
    pool::point,
    repo::{
        self, ArrivalProof, CancelOrderUpdate, ORDER_COLUMNS, OrderExtraRow, OrderPhotoRow,
        OrderRow,
    },
    schedule::{compute_search_expiry, day_text, depart_opens_at, local_clock},
    state_machine::{
        AUTO_SAFETY_COMPENSATIONS_PER_30_DAYS, EXTRAS_MAX_RP, EXTRAS_MIN_RP,
        EXTRAS_PHOTO_REQUIRED_RP, NO_SHOW_WAIT_MINUTES, SAFETY_COMPENSATION_RP, VisitSlot,
        compute_customer_cancel_fee,
    },
};

/// Mitra dianggap sudah di alamat bila sedekat ini.
const ARRIVED_MAX_METERS: f64 = 500.0;
const JOB_PAGE: i64 = 20;
const RECENT_JOBS: i64 = 100;
const NUDGE_GAP_MINUTES: i32 = 10;
const MAX_PHOTOS_PER_STAGE: usize = 2;
/// Lebih cepat dari ini antara dua posisi berarti lokasinya melompat.
const MAX_SPEED_KMH: f64 = 150.0;

pub const FLAG_REASONS: [(&str, &str); 6] = [
    ("KASAR", "Kasar atau mengancam"),
    ("TIDAK_DI_LOKASI", "Tidak ada di lokasi"),
    ("MINTA_TUNAI", "Meminta bayar tunai atau di luar aplikasi"),
    ("TIDAK_AMAN", "Lokasi atau situasi tidak aman"),
    ("DI_LUAR_PESANAN", "Memaksa pekerjaan di luar pesanan"),
    ("LAINNYA", "Lainnya"),
];

fn conflict(message: &str) -> AppError {
    AppError::Conflict(message.to_owned())
}

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.to_owned())
}

/// Pekerjaan mitra lain dijawab sama dengan yang tidak ada.
pub async fn find_job(pool: &PgPool, mitra_id: Uuid, order_id: Uuid) -> AppResult<OrderRow> {
    repo::find_order_by_id(pool, order_id)
        .await?
        .filter(|order| order.mitra_id == Some(mitra_id))
        .ok_or_else(|| AppError::NotFound("Pekerjaan tidak ditemukan.".to_owned()))
}

/// Tanpa `before`: yang masih berjalan, terjadwal, dan diterima 7 hari terakhir.
pub async fn list_jobs(
    pool: &PgPool,
    mitra_id: Uuid,
    before: Option<DateTime<Utc>>,
) -> AppResult<Vec<OrderRow>> {
    let rows = sqlx::query_as(&format!(
        "SELECT {ORDER_COLUMNS} FROM orders_dispatch.orders
         WHERE mitra_id = $1
           AND CASE WHEN $2::timestamptz IS NOT NULL THEN assigned_at < $2
               ELSE status IN ('ASSIGNED', 'ON_THE_WAY', 'ARRIVED', 'IN_PROGRESS', 'AWAITING_PAYMENT')
                    OR assigned_at >= NOW() - INTERVAL '7 days'
                    OR visit_date >= (NOW() AT TIME ZONE 'Asia/Jakarta')::date END
         ORDER BY assigned_at DESC NULLS LAST LIMIT $3"
    ))
    .bind(mitra_id)
    .bind(before)
    .bind(if before.is_some() { JOB_PAGE } else { RECENT_JOBS })
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// `false` bila tawarannya sudah lebih dulu dijawab atau habis waktunya.
pub async fn decline(
    pool: &PgPool,
    mitra_id: Uuid,
    offer_id: Uuid,
    reason: Option<&str>,
) -> AppResult<bool> {
    let (order_id, declined) = repo::decline_offer(pool, offer_id, mitra_id, reason).await?;
    top_up_offers(pool, order_id).await?;
    Ok(declined)
}

#[derive(Debug, Clone, Default)]
pub struct Advance {
    pub to: String,
    pub code: Option<String>,
    pub at: Option<LatLng>,
    /// Android melaporkan lokasinya dari aplikasi GPS palsu.
    pub is_mocked: bool,
}

fn is_next_stage(from: &str, to: &str) -> bool {
    matches!(
        (from, to),
        ("ASSIGNED", "ON_THE_WAY")
            | ("ON_THE_WAY", "ARRIVED" | "IN_PROGRESS")
            | ("ARRIVED", "IN_PROGRESS")
            | ("IN_PROGRESS", "AWAITING_PAYMENT")
    )
}

pub async fn advance(
    pool: &PgPool,
    mitra_id: Uuid,
    order_id: Uuid,
    step: &Advance,
) -> AppResult<OrderRow> {
    let order = find_job(pool, mitra_id, order_id).await?;
    if !is_next_stage(&order.status, &step.to) {
        return Err(conflict("Tahap pekerjaan tidak berurutan."));
    }
    if step.is_mocked {
        note_gps_anomaly(pool, order_id).await?;
        return Err(conflict(
            "Lokasi GPS palsu terdeteksi. Matikan aplikasi lokasi palsu lalu coba lagi.",
        ));
    }
    let proof = match step.to.as_str() {
        "ON_THE_WAY" => {
            ensure_may_depart(&order, Utc::now())?;
            ArrivalProof::default()
        }
        "ARRIVED" => arrival_proof(&order, step.at)?,
        // Kode dari HP pelanggan sudah membuktikan mitra ada di pintu, jadi GPS yang meleset
        // hanya dicatat.
        "IN_PROGRESS" => {
            check_start_code(pool, &order, step.code.as_deref()).await?;
            door_proof(&order, step.at)
        }
        _ => {
            require_proof_photos(pool, &order).await?;
            ArrivalProof::default()
        }
    };
    repo::advance_order_status(pool, order_id, mitra_id, &order.status, &step.to, proof).await
}

/// Mulai kapan mitra boleh berangkat; `None` = sekarang juga.
pub fn departs_from(order: &OrderRow) -> AppResult<Option<DateTime<Utc>>> {
    depart_opens_at(
        order.visit_date,
        VisitSlot::parse(&order.visit_slot)?,
        &order.district_code,
    )
}

fn ensure_may_depart(order: &OrderRow, now: DateTime<Utc>) -> AppResult<()> {
    let Some(opens_at) = departs_from(order)?.filter(|at| now < *at) else {
        return Ok(());
    };
    Err(AppError::Conflict(format!(
        "Jadwal kunjungan {} {}. Berangkat bisa mulai pukul {}.",
        day_text(order.visit_date),
        VisitSlot::parse(&order.visit_slot)?.window(),
        local_clock(opens_at, &order.district_code)?
    )))
}

fn meters_from_home(order: &OrderRow, at: LatLng) -> Option<f64> {
    point(order.lat, order.lng).map(|home| at.distance_meters(home))
}

/// "Sudah sampai, pelanggan belum keluar": tanpa kode, jadi GPS harus dekat alamat.
fn arrival_proof(order: &OrderRow, at: Option<LatLng>) -> AppResult<ArrivalProof> {
    let at = at.ok_or_else(|| {
        invalid(
            "Lokasi HP belum terbaca. Nyalakan lokasi, atau langsung pindai kode di HP pelanggan.",
        )
    })?;
    ensure_in_indonesia(at)?;
    let meters = meters_from_home(order, at);
    if let Some(far) = meters.filter(|m| *m > ARRIVED_MAX_METERS) {
        return Err(AppError::Conflict(format!(
            "Kamu masih sekitar {far:.0} meter dari alamat pelanggan. Dekati lokasi (maks. {ARRIVED_MAX_METERS:.0} m), atau pindai kode di HP pelanggan."
        )));
    }
    Ok(proof_at(at, meters, false))
}

fn door_proof(order: &OrderRow, at: Option<LatLng>) -> ArrivalProof {
    let Some(at) = at else {
        return ArrivalProof::default();
    };
    if !at.is_in_indonesia() {
        return ArrivalProof {
            is_suspicious: true,
            ..ArrivalProof::default()
        };
    }
    let meters = meters_from_home(order, at);
    proof_at(at, meters, meters.is_some_and(|m| m > ARRIVED_MAX_METERS))
}

fn proof_at(at: LatLng, meters: Option<f64>, is_suspicious: bool) -> ArrivalProof {
    ArrivalProof {
        lat: Some(at.lat),
        lng: Some(at.lng),
        distance_m: meters.map(|m| m as i32),
        is_suspicious,
    }
}

async fn check_start_code(pool: &PgPool, order: &OrderRow, code: Option<&str>) -> AppResult<()> {
    let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) else {
        return Err(conflict(
            "Pindai kode di HP pelanggan, atau minta kode 4 angkanya.",
        ));
    };
    if repo::is_start_code_locked(pool, order.id).await? {
        return Err(conflict(
            "Kode salah beberapa kali. Tunggu 5 menit, lalu minta pelanggan membuka halaman pesanannya.",
        ));
    }
    if code == order.start_code_4digit {
        return Ok(());
    }
    repo::record_start_code_failure(pool, order.id).await?;
    Err(conflict(
        "Kode mulai kerja salah. Cek lagi 4 angka di HP pelanggan.",
    ))
}

async fn service_of(pool: &PgPool, order: &OrderRow) -> AppResult<catalog_pricing::ServiceInfo> {
    catalog_pricing::find_services(pool, std::slice::from_ref(&order.service_code))
        .await?
        .remove(&order.service_code)
        .ok_or_else(|| {
            AppError::Internal(format!(
                "Layanan {} hilang dari katalog.",
                order.service_code
            ))
        })
}

/// Jasa yang menyangkut orang tidak difoto; selain itu satu foto sebelum dan satu sesudah.
async fn require_proof_photos(pool: &PgPool, order: &OrderRow) -> AppResult<()> {
    let service = service_of(pool, order).await?;
    if !service.needs_photos {
        return Ok(());
    }
    for (kind, wanted, fallback) in [
        (
            "BEFORE",
            &service.details.photos_before,
            "kondisi sebelum dikerjakan",
        ),
        (
            "AFTER",
            &service.details.photos_after,
            "hasil sesudah dikerjakan",
        ),
    ] {
        if repo::count_order_photos_by_kind(pool, order.id, kind).await? == 0 {
            let label = wanted.first().map_or(fallback, |p| p.label.as_str());
            return Err(AppError::Conflict(format!("Foto dulu: {label}.")));
        }
    }
    Ok(())
}

async fn note_gps_anomaly(pool: &PgPool, order_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE orders_dispatch.orders SET gps_anomaly_count = gps_anomaly_count + 1 WHERE id = $1",
    )
    .bind(order_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Posisi selama menuju pelanggan; tampil di peta pelanggan.
pub async fn share_position(
    pool: &PgPool,
    mitra_id: Uuid,
    order_id: Uuid,
    at: LatLng,
    is_mocked: bool,
) -> AppResult<()> {
    ensure_in_indonesia(at)?;
    let order = repo::find_order_by_id(pool, order_id)
        .await?
        .filter(|o| o.mitra_id == Some(mitra_id) && o.status == "ON_THE_WAY")
        .ok_or_else(|| conflict("Lokasi hanya dibagikan saat menuju pelanggan."))?;
    if is_mocked {
        note_gps_anomaly(pool, order_id).await?;
        return Err(conflict(
            "Lokasi GPS palsu terdeteksi. Matikan aplikasi lokasi palsu.",
        ));
    }
    if has_jumped(&order, at, Utc::now()) {
        note_gps_anomaly(pool, order_id).await?;
    }
    sqlx::query(
        "UPDATE orders_dispatch.orders
         SET mitra_location = ST_SetSRID(ST_MakePoint($3, $4), 4326)::geography,
             mitra_located_at = NOW()
         WHERE id = $1 AND mitra_id = $2 AND status = 'ON_THE_WAY'",
    )
    .bind(order_id)
    .bind(mitra_id)
    .bind(at.lng)
    .bind(at.lat)
    .execute(pool)
    .await?;
    partner::shift::save_position(pool, mitra_id, at).await
}

fn has_jumped(order: &OrderRow, at: LatLng, now: DateTime<Utc>) -> bool {
    let Some((last, seen_at)) = point(order.mitra_lat, order.mitra_lng).zip(order.mitra_located_at)
    else {
        return false;
    };
    let hours = (now - seen_at).num_milliseconds().max(1) as f64 / 3_600_000.0;
    let km = last.distance_meters(at) / 1000.0;
    // Selisih kecil bisa terjadi hanya karena sinyal, walau jedanya sangat singkat.
    km >= 2.0 && km / hours > MAX_SPEED_KMH
}

pub struct NewPhoto<'a> {
    pub is_before: bool,
    pub slot: Option<&'a str>,
    pub r2_key: &'a str,
    pub media_id: Option<Uuid>,
}

pub async fn add_photo(
    pool: &PgPool,
    mitra_id: Uuid,
    order_id: Uuid,
    photo: NewPhoto<'_>,
) -> AppResult<OrderPhotoRow> {
    let order = find_job(pool, mitra_id, order_id).await?;
    let status = order.status.as_str();
    if photo.is_before && !matches!(status, "ARRIVED" | "IN_PROGRESS") {
        return Err(conflict("Foto sebelum diambil setelah tiba di lokasi."));
    }
    if !photo.is_before && !matches!(status, "IN_PROGRESS" | "AWAITING_PAYMENT") {
        return Err(conflict("Foto sesudah diambil setelah mulai kerja."));
    }
    let service = service_of(pool, &order).await?;
    let (kind, slots) = if photo.is_before {
        ("BEFORE", &service.details.photos_before)
    } else {
        ("AFTER", &service.details.photos_after)
    };
    let slot = photo.slot.map(str::trim).filter(|s| !s.is_empty());
    // Layanan di luar aplikasi tidak punya daftar foto, jadi nama fotonya bebas.
    if slot.is_some_and(|slot| !slots.is_empty() && slots.iter().all(|s| s.id != slot)) {
        return Err(invalid("Jenis foto bukti tidak dikenal."));
    }
    let limit = slots.len().clamp(1, MAX_PHOTOS_PER_STAGE);
    if repo::count_order_photos_by_kind(pool, order_id, kind).await? >= limit as i64 {
        return Err(AppError::Conflict(format!(
            "Maksimal {limit} foto untuk tahap ini."
        )));
    }
    repo::insert_order_photo(
        pool,
        order_id,
        kind,
        slot.unwrap_or_default(),
        photo.r2_key,
        photo.media_id,
    )
    .await
}

pub struct NewExtra<'a> {
    pub description: &'a str,
    pub amount_rp: i64,
    pub r2_key: Option<&'a str>,
    pub media_id: Option<Uuid>,
}

pub async fn propose_extra(
    pool: &PgPool,
    mitra_id: Uuid,
    order_id: Uuid,
    extra: NewExtra<'_>,
) -> AppResult<OrderExtraRow> {
    let order = find_job(pool, mitra_id, order_id).await?;
    let description = extra.description.trim();
    if !(3..=120).contains(&description.chars().count()) {
        return Err(invalid(
            "Tulis pekerjaan atau suku cadangnya (3–120 karakter).",
        ));
    }
    if extra.amount_rp < EXTRAS_MIN_RP {
        return Err(invalid("Biaya tambahan minimal Rp 10.000."));
    }
    if extra.amount_rp > EXTRAS_MAX_RP {
        return Err(invalid("Biaya tambahan maksimal Rp 20.000.000."));
    }
    let photo = extra.r2_key.map(str::trim).filter(|k| !k.is_empty());
    if extra.amount_rp >= EXTRAS_PHOTO_REQUIRED_RP
        && photo.is_none()
        && service_of(pool, &order).await?.needs_photos
    {
        return Err(invalid(
            "Biaya tambahan mulai Rp100.000 wajib pakai foto bukti.",
        ));
    }
    repo::insert_order_extra(
        pool,
        order_id,
        mitra_id,
        description,
        extra.amount_rp,
        photo,
        extra.media_id,
    )
    .await
}

pub async fn withdraw_extra(
    pool: &PgPool,
    mitra_id: Uuid,
    order_id: Uuid,
    extra_id: Uuid,
) -> AppResult<OrderExtraRow> {
    find_job(pool, mitra_id, order_id).await?;
    repo::decline_extra(pool, order_id, extra_id, "WITHDRAWN").await
}

/// Mitra berhalangan: pesanannya dicarikan pengganti dan skor mutunya turun.
pub async fn release(pool: &PgPool, mitra_id: Uuid, order_id: Uuid, reason: &str) -> AppResult<()> {
    let reason = reason.trim();
    if !(5..=300).contains(&reason.chars().count()) {
        return Err(invalid("Tulis alasan berhalangan (5–300 karakter)."));
    }
    let order = find_job(pool, mitra_id, order_id).await?;
    let expiry = compute_search_expiry(
        order.visit_date,
        VisitSlot::parse(&order.visit_slot)?,
        &order.district_code,
        Utc::now(),
    )?;
    repo::release_order(pool, order_id, mitra_id, &order.status, reason, expiry).await?;
    find_replacement(pool, order_id).await?;
    refresh_quality(pool, mitra_id).await?;
    review_offers(pool, mitra_id).await
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AbsenceProof {
    pub media_id: Option<Uuid>,
    pub at: Option<LatLng>,
    pub is_mocked: bool,
}

/// Pelanggan tidak bisa ditemui setelah mitra menunggu: batal dengan biaya "sudah tiba".
pub async fn customer_absent(
    pool: &PgPool,
    mitra_id: Uuid,
    order_id: Uuid,
    proof: AbsenceProof,
) -> AppResult<OrderRow> {
    let order = find_job(pool, mitra_id, order_id).await?;
    let arrived_at = order
        .arrived_at
        .filter(|_| order.status == "ARRIVED")
        .ok_or_else(|| conflict("Tombol ini hanya untuk pekerjaan yang sudah tiba di lokasi."))?;
    if proof.is_mocked {
        note_gps_anomaly(pool, order_id).await?;
        return Err(conflict(
            "Lokasi GPS palsu terdeteksi. Matikan aplikasi lokasi palsu.",
        ));
    }
    if let Some(at) = proof.at {
        ensure_in_indonesia(at)?;
        if let Some(far) = meters_from_home(&order, at).filter(|m| *m > ARRIVED_MAX_METERS) {
            return Err(AppError::Conflict(format!(
                "Kamu masih sekitar {far:.0} meter dari alamat pelanggan. Pastikan berada di lokasi sebelum menandai pelanggan tidak ada."
            )));
        }
    }
    let allowed_at = arrived_at + Duration::minutes(NO_SHOW_WAIT_MINUTES);
    if Utc::now() < allowed_at {
        return Err(AppError::Conflict(format!(
            "Tunggu dan hubungi pelanggan dulu. Bisa ditandai pelanggan tidak ada mulai pukul {}.",
            local_clock(allowed_at, &order.district_code)?
        )));
    }

    let mut tx = pool.begin().await?;
    repo::lock_customer_tx(&mut tx, order.customer_id).await?;
    let locked = repo::lock_order_tx(&mut tx, order_id).await?;
    if locked.mitra_id != Some(mitra_id) || locked.status != "ARRIVED" {
        return Err(conflict("Status pekerjaan sudah berubah."));
    }
    let waiver = repo::cancel_waiver_available_tx(&mut tx, order.customer_id).await?;
    let (fee, waived) = compute_customer_cancel_fee(&locked, waiver, Utc::now())?;
    let updated = repo::cancel_order_tx(
        &mut tx,
        &CancelOrderUpdate {
            order_id,
            from_status: "ARRIVED".to_owned(),
            cancelled_by: "MITRA_NO_SHOW".to_owned(),
            reason: Some("Pelanggan tidak bisa ditemui di lokasi".to_owned()),
            fee_rp: fee.as_i64(),
            waived,
            safety_compensation_rp: 0,
            safety_compensation_status: "NONE".to_owned(),
        },
    )
    .await?;
    if let Some(media_id) = proof.media_id {
        sqlx::query("UPDATE orders_dispatch.orders SET no_show_media_id = $2 WHERE id = $1")
            .bind(order_id)
            .bind(media_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(updated)
}

#[derive(Debug, Clone)]
pub struct SafetyCancel {
    pub order: OrderRow,
    /// Diambil dari dana DOKU Wallet pelanggan yang sedang tertahan.
    pub compensation_rp: i64,
    pub needs_review: bool,
    pub reason: String,
}

/// Mitra selalu boleh berhenti demi keselamatan dan tidak dinilai buruk karenanya. Ganti ongkosnya
/// hanya dari dana tertahan pelanggan; otomatis sekali dalam 30 hari, selebihnya ditinjau admin.
pub async fn safety_cancel(
    pool: &PgPool,
    mitra_id: Uuid,
    order_id: Uuid,
    reason: &str,
    note: Option<&str>,
) -> AppResult<SafetyCancel> {
    let label = match reason {
        "GENDER_MISMATCH" => "Penerima layanan tidak sesuai ketentuan gender pesanan",
        "UNSAFE_LOCATION" => "Lokasi atau situasi dinilai tidak aman oleh partner",
        "HARASSMENT" => "Perilaku tidak pantas atau pelanggaran kode etik keamanan",
        _ => return Err(invalid("Pilih alasan pembatalan keamanan yang valid.")),
    };
    let reason_text = match note.map(str::trim).filter(|n| !n.is_empty()) {
        Some(note) => format!("{label} — {note}"),
        None => label.to_owned(),
    };
    let mut tx = pool.begin().await?;
    repo::lock_mitra_tx(&mut tx, mitra_id).await?;
    let order = repo::lock_order_tx(&mut tx, order_id).await?;
    let has_departed = matches!(
        order.status.as_str(),
        "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS"
    );
    if order.mitra_id != Some(mitra_id) || !(has_departed || order.status == "ASSIGNED") {
        return Err(conflict(
            "Pesanan tidak sedang aktif untuk pembatalan keamanan.",
        ));
    }
    if reason == "GENDER_MISMATCH" && order.partner_gender.is_none() {
        return Err(invalid(
            "Alasan beda gender hanya berlaku untuk layanan yang mewajibkan ketentuan gender.",
        ));
    }
    let (compensation_rp, status) = if has_departed && order.wallet_status == "HELD" {
        let recent = repo::count_recent_safety_cancels_tx(&mut tx, mitra_id).await?;
        let status = if recent < AUTO_SAFETY_COMPENSATIONS_PER_30_DAYS {
            "HOLD"
        } else {
            "REVIEW"
        };
        (SAFETY_COMPENSATION_RP.min(order.locked_total_rp), status)
    } else {
        (0, "NONE")
    };
    let updated = repo::cancel_order_tx(
        &mut tx,
        &CancelOrderUpdate {
            order_id,
            from_status: order.status,
            cancelled_by: "MITRA_SAFETY".to_owned(),
            reason: Some(reason_text.clone()),
            fee_rp: 0,
            waived: true,
            safety_compensation_rp: compensation_rp,
            safety_compensation_status: status.to_owned(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(SafetyCancel {
        order: updated,
        compensation_rp: if status == "HOLD" { compensation_rp } else { 0 },
        needs_review: status == "REVIEW",
        reason: reason_text,
    })
}

pub async fn has_flagged(pool: &PgPool, mitra_id: Uuid, order_id: Uuid) -> AppResult<bool> {
    let flagged = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM orders_dispatch.customer_flags
                       WHERE order_id = $1 AND mitra_id = $2)",
    )
    .bind(order_id)
    .bind(mitra_id)
    .fetch_one(pool)
    .await?;
    Ok(flagged)
}

/// Pesanan pelanggan ini tidak ditawarkan lagi ke mitra yang menandainya, dan tim Mintol dikabari.
pub async fn flag_customer(
    pool: &PgPool,
    account_id: Uuid,
    mitra_id: Uuid,
    order_id: Uuid,
    reasons: &[String],
    note: Option<&str>,
) -> AppResult<()> {
    let order = find_job(pool, mitra_id, order_id).await?;
    if !matches!(
        order.status.as_str(),
        "ARRIVED" | "IN_PROGRESS" | "AWAITING_PAYMENT" | "COMPLETED" | "CANCELLED"
    ) {
        return Err(conflict(
            "Pelanggan bisa ditandai setelah kamu tiba di lokasi.",
        ));
    }
    if reasons.is_empty() {
        return Err(invalid("Pilih minimal satu alasan."));
    }
    let labels: Vec<&str> = reasons
        .iter()
        .map(|reason| {
            FLAG_REASONS
                .iter()
                .find(|(code, _)| code == reason)
                .map(|(_, label)| *label)
                .ok_or_else(|| invalid("Alasan tidak dikenal."))
        })
        .collect::<AppResult<_>>()?;
    let mut tx = pool.begin().await?;
    let added = sqlx::query(
        "INSERT INTO orders_dispatch.customer_flags
             (customer_id, flag_type, reason, created_by, mitra_id, order_id)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (order_id, mitra_id) DO NOTHING",
    )
    .bind(order.customer_id)
    .bind(reasons.join(","))
    .bind(note.unwrap_or_default())
    .bind(account_id)
    .bind(mitra_id)
    .bind(order_id)
    .execute(&mut *tx)
    .await?;
    if added.rows_affected() == 0 {
        return Err(conflict("Kamu sudah menandai pelanggan di pesanan ini."));
    }
    let mut message = format!(
        "Partner menandai pelanggan {} bermasalah: {}.",
        order.code,
        labels.join(", ")
    );
    if let Some(note) = note {
        message.push_str(&format!("\nCatatan: {note}"));
    }
    open_support_ticket_tx(
        &mut tx,
        account_id,
        "mitra",
        Some(order_id),
        "PELANGGAN",
        &message,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Mengingatkan pelanggan yang belum membayar, paling sering tiap 10 menit.
pub async fn remind_payment(pool: &PgPool, mitra_id: Uuid, order_id: Uuid) -> AppResult<()> {
    let order = find_job(pool, mitra_id, order_id).await?;
    if order.status != "AWAITING_PAYMENT" {
        return Err(conflict("Pesanan ini tidak sedang menunggu pembayaran."));
    }
    let mut tx = pool.begin().await?;
    let nudged = sqlx::query(
        "UPDATE orders_dispatch.orders SET payment_nudged_at = NOW()
         WHERE id = $1 AND status = 'AWAITING_PAYMENT'
           AND (payment_nudged_at IS NULL
                OR payment_nudged_at <= NOW() - make_interval(mins => $2))",
    )
    .bind(order_id)
    .bind(NUDGE_GAP_MINUTES)
    .execute(&mut *tx)
    .await?;
    if nudged.rows_affected() == 0 {
        return Err(conflict(
            "Pelanggan baru saja diingatkan. Coba lagi 10 menit lagi.",
        ));
    }
    insert_outbox_event_tx(
        &mut tx,
        "PAYMENT_NUDGED",
        "HIGH",
        &serde_json::json!({ "order_id": order_id, "mitra_id": mitra_id }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: LatLng = LatLng {
        lat: -6.2442,
        lng: 106.7989,
    };

    fn order() -> OrderRow {
        OrderRow {
            lat: Some(HOME.lat),
            lng: Some(HOME.lng),
            ..OrderRow::default()
        }
    }

    #[test]
    fn stages_cannot_be_skipped_except_by_the_customer_code() {
        assert!(is_next_stage("ON_THE_WAY", "IN_PROGRESS"));
        assert!(!is_next_stage("ASSIGNED", "ARRIVED"));
        assert!(!is_next_stage("ARRIVED", "AWAITING_PAYMENT"));
        assert!(!is_next_stage("COMPLETED", "ON_THE_WAY"));
    }

    #[test]
    fn arriving_needs_a_position_near_the_address() {
        assert!(arrival_proof(&order(), None).is_err());
        let near = LatLng {
            lat: HOME.lat + 0.004,
            ..HOME
        };
        assert_eq!(
            arrival_proof(&order(), Some(near)).unwrap().distance_m,
            Some(445)
        );
        let far = LatLng {
            lat: HOME.lat + 0.005,
            ..HOME
        };
        assert!(arrival_proof(&order(), Some(far)).is_err());
        // Dengan kode dari pelanggan, posisi yang jauh hanya dicatat.
        assert!(door_proof(&order(), Some(far)).is_suspicious);
        assert!(!door_proof(&order(), Some(near)).is_suspicious);
    }
}
