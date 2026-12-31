use catalog_pricing::{
    CatalogService, PromoReservationInput, QuoteItemInput, QuoteRequestInput, find_services,
    get_active_service_meta, reserve_promo_tx,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use identity::get_account_phone_hash;
use partner::{get_mitra_id_for_account, penalize_mitra_quality};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{AppError, AppResult, LatLng};
use sqlx::{PgPool, Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    dispatch::{category_of, find_replacement, need_of, top_up_offers},
    pool::can_keep_partner,
    repo::{
        self, ActiveOrderRow, CancelOrderUpdate, NewOrderInsert, OrderExtraRow, OrderOfferRow,
        OrderPhotoRow, OrderRow, RescheduleUpdate,
    },
    schedule::{compute_search_expiry, ensure_visit_bookable},
    state_machine::{
        AUTO_SAFETY_COMPENSATIONS_PER_30_DAYS, EXTRAS_MAX_RP, EXTRAS_MIN_RP,
        EXTRAS_PHOTO_REQUIRED_RP, MAX_ACTIVE_ORDERS_PER_CUSTOMER, NO_SHOW_WAIT_MINUTES,
        OrderStatus, SAFETY_COMPENSATION_RP, VisitSlot, compute_customer_cancel_fee,
    },
};

#[derive(Clone)]
pub struct OrdersService {
    pub pool: PgPool,
    pub catalog: CatalogService,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOrderInput {
    pub service_code: String,
    pub variant_code: Option<String>,
    pub units: Option<i32>,
    pub items: Option<Vec<QuoteItemInput>>,
    pub promo_code: Option<String>,
    pub preferred_mitra_id: Option<Uuid>,
    pub district_code: String,
    pub lat: f64,
    pub lng: f64,
    pub dest_address_line: Option<String>,
    pub dest_district_code: Option<String>,
    pub dest_lat: Option<f64>,
    pub dest_lng: Option<f64>,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub partner_gender: Option<String>,
    pub recipient_relation: Option<String>,
    pub intake_json: Option<Value>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CustomerOrderDto {
    pub id: Uuid,
    pub code: String,
    pub status: String,
    pub service_code: String,
    pub subtotal_rp: i64,
    pub app_fee_rp: i64,
    pub promo_discount_rp: i64,
    pub extras_total_rp: i64,
    pub locked_total_rp: i64,
    pub start_code_4digit: String,
    pub mitra_id: Option<Uuid>,
    pub district_code: String,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
    pub warranty_until: Option<DateTime<Utc>>,
    /// `NONE` = tidak memakai DOKU Wallet; `SHORT`/`FAILED` = uangnya belum bisa dipakai.
    pub wallet_status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MitraJobDto {
    pub id: Uuid,
    pub code: String,
    pub status: String,
    pub service_code: String,
    pub mitra_share_rp: i64,
    pub extras_total_rp: i64,
    pub locked_total_rp: i64,
    pub district_code: String,
    pub visit_date: NaiveDate,
    pub visit_slot: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OfferDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub status: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OrderExtraDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub description: String,
    pub amount_rp: i64,
    pub photo_r2_key: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OrderPhotoDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub kind: String,
    pub slot: String,
    pub r2_key: String,
}

impl OrdersService {
    pub async fn create_order(
        &self,
        customer_id: Uuid,
        input: &CreateOrderInput,
    ) -> AppResult<CustomerOrderDto> {
        let district = input.district_code.trim();
        if district.is_empty() {
            return Err(AppError::Validation(
                "Kecamatan alamat pesanan wajib diisi.".to_owned(),
            ));
        }

        let slot = VisitSlot::parse(&input.visit_slot)?;
        let now = Utc::now();
        ensure_visit_bookable(input.visit_date, slot, district, now)?;
        let search_expires_at = compute_search_expiry(input.visit_date, slot, district, now)?;
        let service_meta = get_active_service_meta(&self.pool, &input.service_code).await?;

        if service_meta.requires_same_gender_safety && input.partner_gender.is_none() {
            return Err(AppError::Validation(
                "Layanan ini membutuhkan pilihan preferensi gender mitra demi keamanan.".to_owned(),
            ));
        }

        let quote = self
            .catalog
            .calculate_quote(&QuoteRequestInput {
                service_code: input.service_code.clone(),
                variant_code: input.variant_code.clone(),
                units: input.units,
                items: input.items.clone(),
                promo_code: input.promo_code.clone(),
            })
            .await?;

        let units = match input.items.as_ref().filter(|items| !items.is_empty()) {
            Some(items) => items.iter().map(|item| item.units).sum::<i32>().max(1),
            None => input.units.unwrap_or(1).max(1),
        };
        let price_per_unit = quote.subtotal_rp / i64::from(units);
        let items_json = input
            .items
            .as_ref()
            .and_then(|it| serde_json::to_value(it).ok())
            .unwrap_or_else(|| serde_json::json!([]));

        let promo_phone_hash = match &quote.applied_promo_code {
            Some(_) => Some(
                get_account_phone_hash(&self.pool, customer_id)
                    .await?
                    .ok_or(AppError::Unauthorized)?,
            ),
            None => None,
        };

        let mut tx = self.pool.begin().await?;
        repo::lock_customer_tx(&mut tx, customer_id).await?;
        ensure_customer_may_order(&mut tx, customer_id).await?;

        let order = repo::insert_order_with_outbox_tx(
            &mut tx,
            &NewOrderInsert {
                id: Uuid::new_v4(),
                code: generate_order_code(),
                customer_id,
                preferred_mitra_id: input.preferred_mitra_id,
                service_code: service_meta.code,
                variant_code: input.variant_code.clone().unwrap_or_default(),
                units,
                price_per_unit_rp: price_per_unit,
                items_json,
                subtotal_rp: quote.subtotal_rp,
                app_fee_rp: quote.app_fee_rp,
                partner_commission_rp: quote.partner_commission_rp,
                promo_discount_rp: quote.promo_discount_rp,
                locked_total_rp: quote.locked_total_rp,
                mitra_share_rp: quote.mitra_share_rp,
                start_code_4digit: generate_start_code(),
                district_code: district.to_owned(),
                location: Some(LatLng {
                    lat: input.lat,
                    lng: input.lng,
                }),
                dest_address_line: input.dest_address_line.clone(),
                dest_district_code: input.dest_district_code.clone(),
                dest_location: input
                    .dest_lat
                    .zip(input.dest_lng)
                    .map(|(lat, lng)| LatLng { lat, lng }),
                visit_date: input.visit_date,
                visit_slot: slot.as_str().to_owned(),
                search_expires_at,
                partner_gender: input.partner_gender.clone(),
                recipient_relation: input.recipient_relation.clone(),
                intake_json: input
                    .intake_json
                    .clone()
                    .unwrap_or_else(|| serde_json::json!({})),
                ..NewOrderInsert::default()
            },
        )
        .await?;

        if let (Some(code), Some(phone_hash)) = (quote.applied_promo_code, promo_phone_hash) {
            reserve_promo_tx(
                &mut tx,
                &PromoReservationInput {
                    code,
                    phone_hash,
                    account_id: customer_id,
                    order_id: order.id,
                    discount_rp: quote.promo_discount_rp,
                },
            )
            .await?;
        }
        tx.commit().await?;

        // Bila gagal di sini, `mintol-worker` mencari ulang mitra untuk pesanan ini.
        top_up_offers(&self.pool, order.id).await?;
        Ok(to_customer_dto(order))
    }

    pub async fn list_customer_orders(
        &self,
        customer_id: Uuid,
    ) -> AppResult<Vec<CustomerOrderDto>> {
        let rows = repo::list_customer_orders(&self.pool, customer_id).await?;
        Ok(rows.into_iter().map(to_customer_dto).collect())
    }

    pub async fn get_customer_order(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
    ) -> AppResult<CustomerOrderDto> {
        let row = require_customer_order(&self.pool, customer_id, order_id).await?;
        Ok(to_customer_dto(row))
    }

    pub async fn cancel_customer_order(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        reason: Option<&str>,
    ) -> AppResult<CustomerOrderDto> {
        let mut tx = self.pool.begin().await?;
        repo::lock_customer_tx(&mut tx, customer_id).await?;
        let row = repo::lock_order_tx(&mut tx, order_id).await?;
        if row.customer_id != customer_id {
            return Err(AppError::Forbidden);
        }
        let waiver = repo::cancel_waiver_available_tx(&mut tx, customer_id).await?;
        let (fee, waived) = compute_customer_cancel_fee(&row, waiver, Utc::now())?;

        let updated = repo::cancel_order_tx(
            &mut tx,
            &CancelOrderUpdate {
                order_id,
                from_status: row.status,
                cancelled_by: "CUSTOMER".to_owned(),
                reason: reason.map(str::to_owned),
                fee_rp: fee.as_i64(),
                waived,
                safety_compensation_rp: 0,
                safety_compensation_status: "NONE".to_owned(),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(to_customer_dto(updated))
    }

    pub async fn reschedule_customer_order(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        visit_date: NaiveDate,
        visit_slot: &str,
    ) -> AppResult<CustomerOrderDto> {
        let order = require_customer_order(&self.pool, customer_id, order_id).await?;
        let slot = VisitSlot::parse(visit_slot)?;
        let updated = move_visit(&self.pool, &order, visit_date, slot).await?;
        Ok(to_customer_dto(updated))
    }

    pub async fn list_mitra_offers(&self, mitra_account_id: Uuid) -> AppResult<Vec<OfferDto>> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let rows = repo::list_pending_offers_for_mitra(&self.pool, mitra_id).await?;
        Ok(rows.into_iter().map(to_offer_dto).collect())
    }

    pub async fn accept_mitra_offer(
        &self,
        mitra_account_id: Uuid,
        offer_id: Uuid,
    ) -> AppResult<MitraJobDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let order = repo::accept_offer_atomic(&self.pool, offer_id, mitra_id).await?;
        Ok(to_mitra_dto(order))
    }

    pub async fn decline_mitra_offer(
        &self,
        mitra_account_id: Uuid,
        offer_id: Uuid,
        reason: Option<&str>,
    ) -> AppResult<()> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        repo::decline_offer(&self.pool, offer_id, mitra_id, reason).await
    }

    pub async fn advance_mitra_job(
        &self,
        mitra_account_id: Uuid,
        order_id: Uuid,
        start_code: Option<&str>,
    ) -> AppResult<MitraJobDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let order = require_mitra_order(&self.pool, mitra_id, order_id).await?;
        let current = OrderStatus::parse(&order.status)?;
        let next = current.next_mitra_step()?;

        if next == OrderStatus::InProgress {
            if repo::is_start_code_locked(&self.pool, order.id).await? {
                return Err(AppError::RateLimited);
            }
            let supplied = start_code.map(str::trim).unwrap_or("");
            if supplied != order.start_code_4digit {
                repo::record_start_code_failure(&self.pool, order.id).await?;
                return Err(AppError::Validation(
                    "Kode mulai 4 digit dari pelanggan tidak sesuai.".to_owned(),
                ));
            }
            let before_count =
                repo::count_order_photos_by_kind(&self.pool, order.id, "BEFORE").await?;
            if before_count == 0 {
                return Err(AppError::Conflict(
                    "Unggah minimal 1 foto kondisi sebelum kerja sebelum memulai pekerjaan."
                        .to_owned(),
                ));
            }
        }

        if next == OrderStatus::AwaitingPayment {
            let after_count =
                repo::count_order_photos_by_kind(&self.pool, order.id, "AFTER").await?;
            if after_count == 0 {
                return Err(AppError::Conflict(
                    "Unggah minimal 1 foto hasil sesudah kerja sebelum menyelesaikan pekerjaan."
                        .to_owned(),
                ));
            }
        }

        let updated = repo::advance_order_status(
            &self.pool,
            order_id,
            mitra_id,
            current.as_str(),
            next.as_str(),
        )
        .await?;
        Ok(to_mitra_dto(updated))
    }

    pub async fn release_mitra_job(
        &self,
        mitra_account_id: Uuid,
        order_id: Uuid,
        reason: &str,
    ) -> AppResult<()> {
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            return Err(AppError::Validation(
                "Alasan pelepasan pekerjaan wajib diisi.".to_owned(),
            ));
        }
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let order = require_mitra_order(&self.pool, mitra_id, order_id).await?;
        let expiry = compute_search_expiry(
            order.visit_date,
            VisitSlot::parse(&order.visit_slot)?,
            &order.district_code,
            Utc::now(),
        )?;
        repo::release_order(&self.pool, order_id, mitra_id, trimmed, expiry).await?;
        // Penalti skor mutu -5 poin saat melepas order yang sudah diambil
        penalize_mitra_quality(&self.pool, mitra_id, -5).await?;
        find_replacement(&self.pool, order_id).await?;
        Ok(())
    }

    pub async fn report_customer_no_show(
        &self,
        mitra_account_id: Uuid,
        order_id: Uuid,
    ) -> AppResult<MitraJobDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let order = require_mitra_order(&self.pool, mitra_id, order_id).await?;
        if order.status != "ARRIVED" {
            return Err(AppError::Conflict(
                "Laporan pelanggan tidak di tempat hanya berlaku setelah status ARRIVED."
                    .to_owned(),
            ));
        }

        let arrived_at = order.arrived_at.ok_or_else(|| {
            AppError::Internal("Timestamp arrived_at tidak ditemukan.".to_owned())
        })?;
        if (Utc::now() - arrived_at) < Duration::minutes(NO_SHOW_WAIT_MINUTES) {
            return Err(AppError::Conflict(
                "Tunggu minimal 10 menit di lokasi sebelum menandai pelanggan no-show.".to_owned(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        repo::lock_customer_tx(&mut tx, order.customer_id).await?;
        let locked = repo::lock_order_tx(&mut tx, order_id).await?;
        ensure_job_owner(&locked, mitra_id)?;
        let waiver = repo::cancel_waiver_available_tx(&mut tx, order.customer_id).await?;
        let (fee, waived) = compute_customer_cancel_fee(&locked, waiver, Utc::now())?;
        let updated = repo::cancel_order_tx(
            &mut tx,
            &CancelOrderUpdate {
                order_id,
                from_status: "ARRIVED".to_owned(),
                cancelled_by: "MITRA_NO_SHOW".to_owned(),
                reason: Some("Pelanggan tidak bisa ditemui di lokasi.".to_owned()),
                fee_rp: fee.as_i64(),
                waived,
                safety_compensation_rp: 0,
                safety_compensation_status: "NONE".to_owned(),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(to_mitra_dto(updated))
    }

    pub async fn safety_cancel_mitra_job(
        &self,
        mitra_account_id: Uuid,
        order_id: Uuid,
    ) -> AppResult<MitraJobDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let mut tx = self.pool.begin().await?;
        repo::lock_mitra_tx(&mut tx, mitra_id).await?;
        let order = repo::lock_order_tx(&mut tx, order_id).await?;
        ensure_job_owner(&order, mitra_id)?;
        let compensation_rp = match order.status.as_str() {
            "ARRIVED" | "ON_THE_WAY" => SAFETY_COMPENSATION_RP,
            _ => {
                return Err(AppError::Conflict(
                    "Pembatalan keamanan hanya berlaku saat menuju lokasi atau sudah tiba."
                        .to_owned(),
                ));
            }
        };
        // Mitra selalu boleh membatalkan demi keselamatan; yang dibatasi hanya kompensasi otomatis.
        let recent = repo::count_recent_safety_cancels_tx(&mut tx, mitra_id).await?;
        let compensation_status = if recent < AUTO_SAFETY_COMPENSATIONS_PER_30_DAYS {
            "APPROVED"
        } else {
            "REVIEW"
        };

        let updated = repo::cancel_order_tx(
            &mut tx,
            &CancelOrderUpdate {
                order_id,
                from_status: order.status,
                cancelled_by: "MITRA_SAFETY".to_owned(),
                reason: None,
                fee_rp: 0,
                waived: true,
                safety_compensation_rp: compensation_rp,
                safety_compensation_status: compensation_status.to_owned(),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(to_mitra_dto(updated))
    }

    pub async fn add_job_photo(
        &self,
        mitra_account_id: Uuid,
        order_id: Uuid,
        kind: &str,
        slot: &str,
        r2_key: &str,
    ) -> AppResult<OrderPhotoDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let order = require_mitra_order(&self.pool, mitra_id, order_id).await?;
        if !matches!(order.status.as_str(), "ARRIVED" | "IN_PROGRESS") {
            return Err(AppError::Conflict(
                "Foto pekerjaan hanya dapat diunggah saat berada di lokasi.".to_owned(),
            ));
        }

        let norm_kind = match kind.trim().to_ascii_uppercase().as_str() {
            "BEFORE" => "BEFORE",
            "AFTER" => "AFTER",
            _ => {
                return Err(AppError::Validation(
                    "Jenis foto pekerjaan harus BEFORE atau AFTER.".to_owned(),
                ));
            }
        };
        let key = r2_key.trim();
        if key.is_empty() {
            return Err(AppError::Validation("r2_key foto wajib diisi.".to_owned()));
        }

        let photo =
            repo::insert_order_photo(&self.pool, order_id, norm_kind, slot.trim(), key).await?;
        Ok(to_photo_dto(photo))
    }

    pub async fn propose_job_extra(
        &self,
        mitra_account_id: Uuid,
        order_id: Uuid,
        description: &str,
        amount_rp: i64,
        photo_r2_key: Option<&str>,
    ) -> AppResult<OrderExtraDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        let desc = description.trim();
        if desc.is_empty() {
            return Err(AppError::Validation(
                "Keterangan biaya tambahan wajib diisi.".to_owned(),
            ));
        }
        if amount_rp < EXTRAS_MIN_RP {
            return Err(AppError::Validation(
                "Biaya tambahan minimal Rp10.000.".to_owned(),
            ));
        }
        if amount_rp > EXTRAS_MAX_RP {
            return Err(AppError::Validation(
                "Biaya tambahan maksimal Rp20.000.000.".to_owned(),
            ));
        }

        let clean_photo = photo_r2_key.map(str::trim).filter(|s| !s.is_empty());
        if amount_rp >= EXTRAS_PHOTO_REQUIRED_RP && clean_photo.is_none() {
            return Err(AppError::Validation(
                "Biaya tambahan >= Rp100.000 wajib melampirkan foto bukti.".to_owned(),
            ));
        }

        let extra =
            repo::insert_order_extra(&self.pool, order_id, mitra_id, desc, amount_rp, clean_photo)
                .await?;
        Ok(to_extra_dto(extra))
    }

    /// Mitra menarik kembali biaya tambahan yang belum dijawab pelanggan.
    pub async fn withdraw_job_extra(
        &self,
        mitra_account_id: Uuid,
        order_id: Uuid,
        extra_id: Uuid,
    ) -> AppResult<OrderExtraDto> {
        let mitra_id = get_mitra_id_for_account(&self.pool, mitra_account_id).await?;
        require_mitra_order(&self.pool, mitra_id, order_id).await?;
        let extra = repo::decline_extra(&self.pool, order_id, extra_id, "WITHDRAWN").await?;
        Ok(to_extra_dto(extra))
    }

    pub async fn approve_customer_extra(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        extra_id: Uuid,
    ) -> AppResult<CustomerOrderDto> {
        let order = require_customer_order(&self.pool, customer_id, order_id).await?;
        let is_inspection = find_services(&self.pool, std::slice::from_ref(&order.service_code))
            .await?
            .get(&order.service_code)
            .is_some_and(|service| service.is_inspection);

        let updated =
            repo::approve_extra(&self.pool, order_id, extra_id, customer_id, is_inspection).await?;
        Ok(to_customer_dto(updated))
    }

    pub async fn decline_customer_extra(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        extra_id: Uuid,
    ) -> AppResult<OrderExtraDto> {
        let _ = require_customer_order(&self.pool, customer_id, order_id).await?;
        let declined = repo::decline_extra(&self.pool, order_id, extra_id, "DECLINED").await?;
        Ok(to_extra_dto(declined))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit_rating(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        stars: i32,
        kebersihan: i32,
        ketepatan: i32,
        komunikasi: i32,
        harga: i32,
        tags: &[String],
        comment: &str,
    ) -> AppResult<Uuid> {
        let order = require_customer_order(&self.pool, customer_id, order_id).await?;
        if order.status != "COMPLETED" {
            return Err(AppError::Conflict(
                "Penilaian bisa diberikan setelah pesanan selesai.".to_owned(),
            ));
        }
        let mitra_id = order
            .mitra_id
            .ok_or_else(|| AppError::Internal("Mitra pada order selesai kosong.".to_owned()))?;

        for score in [stars, kebersihan, ketepatan, komunikasi, harga] {
            if !(1..=5).contains(&score) {
                return Err(AppError::Validation(
                    "Nilai rating harus antara 1 sampai 5.".to_owned(),
                ));
            }
        }

        repo::insert_rating(
            &self.pool,
            order_id,
            mitra_id,
            stars,
            kebersihan,
            ketepatan,
            komunikasi,
            harga,
            tags,
            comment.trim(),
        )
        .await
    }

    pub async fn submit_warranty_claim(
        &self,
        customer_id: Uuid,
        order_id: Uuid,
        description: &str,
        photo_r2_keys: &[String],
    ) -> AppResult<Uuid> {
        let order = require_customer_order(&self.pool, customer_id, order_id).await?;
        if order.status != "COMPLETED" {
            return Err(AppError::Conflict(
                "Klaim garansi hanya berlaku untuk pesanan yang sudah selesai.".to_owned(),
            ));
        }
        if order.warranty_until.is_none_or(|until| until < Utc::now()) {
            return Err(AppError::Conflict(
                "Masa garansi untuk pesanan ini sudah berakhir.".to_owned(),
            ));
        }
        let mitra_id = order
            .mitra_id
            .ok_or_else(|| AppError::Internal("Mitra pada order selesai kosong.".to_owned()))?;

        let desc = description.trim();
        if desc.is_empty() {
            return Err(AppError::Validation(
                "Deskripsi keluhan garansi wajib diisi.".to_owned(),
            ));
        }

        repo::insert_warranty_claim(&self.pool, order_id, mitra_id, desc, photo_r2_keys).await
    }
}

/// Mengembalikan pesanan pelanggan yang masih berjalan.
pub(crate) async fn ensure_customer_may_order(
    tx: &mut Transaction<'_, Postgres>,
    customer_id: Uuid,
) -> AppResult<Vec<ActiveOrderRow>> {
    if repo::has_unpaid_cancellation_fee_tx(tx, customer_id).await? {
        return Err(AppError::Conflict(
            "Kamu masih memiliki tunggakan biaya pembatalan. Lunasi dulu sebelum membuat pesanan baru."
                .to_owned(),
        ));
    }
    let active = repo::list_active_orders_tx(tx, customer_id).await?;
    if let Some(unpaid) = active.iter().find(|o| o.status == "AWAITING_PAYMENT") {
        return Err(AppError::Conflict(format!(
            "Bayar dulu tagihan {} sebelum memesan lagi.",
            unpaid.code
        )));
    }
    if active.len() >= MAX_ACTIVE_ORDERS_PER_CUSTOMER {
        return Err(AppError::Conflict(format!(
            "Maksimal {MAX_ACTIVE_ORDERS_PER_CUSTOMER} pesanan berjalan sekaligus. Selesaikan salah satu dulu."
        )));
    }
    Ok(active)
}

/// Memindahkan jadwal; mitra yang tidak bisa di jam baru dilepas tanpa penalti lalu dicarikan
/// pengganti.
pub async fn move_visit(
    pool: &PgPool,
    order: &OrderRow,
    visit_date: NaiveDate,
    slot: VisitSlot,
) -> AppResult<OrderRow> {
    let now = Utc::now();
    ensure_visit_bookable(visit_date, slot, &order.district_code, now)?;
    let detach_partner = match order.mitra_id {
        Some(mitra_id) if order.status == "ASSIGNED" && slot != VisitSlot::Asap => {
            let category = category_of(pool, &order.service_code).await?;
            let need = need_of(order, &category);
            !can_keep_partner(pool, &need, mitra_id, order.id, visit_date, slot, now).await?
        }
        _ => false,
    };
    let updated = repo::reschedule_order(
        pool,
        &RescheduleUpdate {
            order_id: order.id,
            customer_id: order.customer_id,
            visit_date,
            visit_slot: slot.as_str().to_owned(),
            search_expires_at: compute_search_expiry(visit_date, slot, &order.district_code, now)?,
            detach_partner,
        },
    )
    .await?;
    if updated.status == "SEARCHING" {
        top_up_offers(pool, order.id).await?;
    }
    Ok(updated)
}

fn ensure_job_owner(order: &OrderRow, mitra_id: Uuid) -> AppResult<()> {
    if order.mitra_id == Some(mitra_id) {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

async fn require_customer_order(
    pool: &PgPool,
    customer_id: Uuid,
    order_id: Uuid,
) -> AppResult<OrderRow> {
    let row = repo::find_order_by_id(pool, order_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Pesanan tidak ditemukan.".to_owned()))?;
    if row.customer_id != customer_id {
        return Err(AppError::Forbidden);
    }
    Ok(row)
}

async fn require_mitra_order(pool: &PgPool, mitra_id: Uuid, order_id: Uuid) -> AppResult<OrderRow> {
    let row = repo::find_order_by_id(pool, order_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Pekerjaan tidak ditemukan.".to_owned()))?;
    if row.mitra_id != Some(mitra_id) {
        return Err(AppError::Forbidden);
    }
    Ok(row)
}

/// Kode 8 karakter tanpa huruf/angka yang mirip (0/O, 1/I/L), sekitar 850 miliar kombinasi.
pub(crate) fn generate_order_code() -> String {
    const ALPHABET: &[u8; 31] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
    let mut rng = rand::rngs::OsRng;
    let code: String = (0..8)
        .map(|_| char::from(ALPHABET[rng.gen_range(0..ALPHABET.len())]))
        .collect();
    format!("MTL-{code}")
}

pub(crate) fn generate_start_code() -> String {
    let mut rng = rand::rngs::OsRng;
    let num: u32 = rng.gen_range(0..10_000);
    format!("{num:04}")
}

fn to_customer_dto(o: OrderRow) -> CustomerOrderDto {
    CustomerOrderDto {
        id: o.id,
        code: o.code,
        status: o.status,
        service_code: o.service_code,
        subtotal_rp: o.subtotal_rp,
        app_fee_rp: o.app_fee_rp,
        promo_discount_rp: o.promo_discount_rp,
        extras_total_rp: o.extras_total_rp,
        locked_total_rp: o.locked_total_rp,
        start_code_4digit: o.start_code_4digit,
        mitra_id: o.mitra_id,
        district_code: o.district_code,
        visit_date: o.visit_date,
        visit_slot: o.visit_slot,
        warranty_until: o.warranty_until,
        wallet_status: o.wallet_status,
        created_at: o.created_at,
    }
}

fn to_mitra_dto(o: OrderRow) -> MitraJobDto {
    MitraJobDto {
        id: o.id,
        code: o.code,
        status: o.status,
        service_code: o.service_code,
        mitra_share_rp: o.mitra_share_rp,
        extras_total_rp: o.extras_total_rp,
        locked_total_rp: o.locked_total_rp,
        district_code: o.district_code,
        visit_date: o.visit_date,
        visit_slot: o.visit_slot,
    }
}

fn to_offer_dto(o: OrderOfferRow) -> OfferDto {
    OfferDto {
        id: o.id,
        order_id: o.order_id,
        status: o.status,
        expires_at: o.expires_at,
    }
}

fn to_extra_dto(e: OrderExtraRow) -> OrderExtraDto {
    OrderExtraDto {
        id: e.id,
        order_id: e.order_id,
        description: e.description,
        amount_rp: e.amount_rp,
        photo_r2_key: e.photo_r2_key,
        status: e.status,
    }
}

fn to_photo_dto(p: OrderPhotoRow) -> OrderPhotoDto {
    OrderPhotoDto {
        id: p.id,
        order_id: p.order_id,
        kind: p.kind,
        slot: p.slot,
        r2_key: p.r2_key,
    }
}
