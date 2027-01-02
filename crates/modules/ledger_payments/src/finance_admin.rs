//! Tindakan keuangan admin: refund, kompensasi keselamatan, dan pencatatan settlement DOKU.
//! Setiap tindakan tercatat di audit log dalam transaksi yang sama.

use chrono::{DateTime, Utc};
use orders_dispatch::{
    SafetyCompensationRow, damage::compensate_damage_tx, list_safety_compensations, lock_order_tx,
    transition_safety_compensation_tx,
};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use sqlx::{Postgres, Transaction};
use trust_ops::insert_admin_audit_log_tx;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    ledger::{
        DOKU_CLEARING, WARRANTY_POOL, build_order_refund_postings, build_refund_paid_postings,
        build_safety_compensation_postings, build_settlement_postings, post_balanced_journal_tx,
    },
    repo::{self, NewRefund, RefundRow},
    service::LedgerService,
};

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateRefundRequest {
    pub amount_rp: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CompensateDamageRequest {
    /// Maksimal Rp1.000.000 untuk satu laporan.
    pub amount_rp: i64,
    /// Dibaca pelanggan dan mitra.
    pub note: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CompleteRefundRequest {
    /// Nomor referensi transfer balik ke pelanggan.
    pub transfer_ref: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReviewCompensationRequest {
    pub approve: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RecordSettlementRequest {
    /// Nomor settlement dari laporan DOKU; satu nomor hanya bisa dicatat sekali.
    pub reference: String,
    pub gross_rp: i64,
    pub fee_rp: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SettlementDto {
    pub reference: String,
    pub net_rp: i64,
    pub journal_id: Uuid,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RefundDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub invoice_id: Option<Uuid>,
    pub amount_rp: i64,
    pub reason: String,
    pub status: String,
    pub transfer_ref: Option<String>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SafetyCompensationDto {
    pub order_id: Uuid,
    pub mitra_id: Uuid,
    pub amount_rp: i64,
}

/// Dibayar dari dana garansi dulu, sisanya menjadi beban Mintol.
async fn open_refund_tx(
    tx: &mut Transaction<'_, Postgres>,
    input: &NewRefund,
    memo: &str,
) -> AppResult<RefundRow> {
    repo::advisory_lock_tx(tx, WARRANTY_POOL).await?;
    let pool_rp = repo::credit_balance_tx(tx, WARRANTY_POOL).await?;
    let refund = repo::insert_refund_tx(tx, input).await?;
    post_balanced_journal_tx(
        tx,
        &format!("refund:open:{}", refund.id),
        "REFUND",
        refund.id,
        memo,
        &build_order_refund_postings(input.amount_rp, pool_rp)?,
    )
    .await?;
    Ok(refund)
}

impl LedgerService {
    pub async fn list_refunds(&self, status: Option<&str>) -> AppResult<Vec<RefundDto>> {
        let status = match status.unwrap_or("OPEN") {
            "OPEN" => "OPEN",
            "PAID" => "PAID",
            _ => {
                return Err(AppError::Validation(
                    "Status refund harus OPEN atau PAID.".to_owned(),
                ));
            }
        };
        let rows = repo::list_refunds(&self.pool, status).await?;
        Ok(rows.into_iter().map(to_refund_dto).collect())
    }

    /// Refund keputusan admin untuk order yang sudah dibayar. Hak mitra tidak dipotong.
    pub async fn create_order_refund(
        &self,
        admin_id: Uuid,
        order_id: Uuid,
        request: &CreateRefundRequest,
    ) -> AppResult<RefundDto> {
        let reason = request.reason.trim();
        if request.amount_rp <= 0 || reason.len() < 5 {
            return Err(AppError::Validation(
                "Nominal refund harus lebih dari 0 dan alasan wajib diisi.".to_owned(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let order = lock_order_tx(&mut tx, order_id).await?;
        let (refundable_rp, has_open_refund) =
            repo::refundable_amount_tx(&mut tx, order.id).await?;
        if has_open_refund {
            return Err(AppError::Conflict(
                "Masih ada refund terbuka untuk order ini. Selesaikan dulu.".to_owned(),
            ));
        }
        if request.amount_rp > refundable_rp {
            return Err(AppError::Conflict(format!(
                "Maksimal refund untuk order ini Rp{refundable_rp}."
            )));
        }

        let refund = open_refund_tx(
            &mut tx,
            &NewRefund {
                order_id: order.id,
                invoice_id: None,
                amount_rp: request.amount_rp,
                reason: reason.to_owned(),
                created_by: Some(admin_id),
                damage_report_id: None,
            },
            &format!("Refund order {}", order.code),
        )
        .await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/orders/{id}/refunds",
            order.id,
            &serde_json::json!({ "amount_rp": request.amount_rp, "reason": reason }),
        )
        .await?;
        tx.commit().await?;
        Ok(to_refund_dto(refund))
    }

    /// Mengganti kerugian pelanggan dan menutup laporannya sekaligus.
    pub async fn compensate_damage(
        &self,
        admin_id: Uuid,
        report_id: Uuid,
        request: &CompensateDamageRequest,
    ) -> AppResult<RefundDto> {
        let mut tx = self.pool.begin().await?;
        let amount_rp = request.amount_rp;
        let order =
            compensate_damage_tx(&self.pool, &mut tx, report_id, amount_rp, &request.note).await?;
        let refund = open_refund_tx(
            &mut tx,
            &NewRefund {
                order_id: order.id,
                invoice_id: None,
                amount_rp,
                reason: format!("Ganti rugi kerusakan: {}", request.note.trim()),
                created_by: Some(admin_id),
                damage_report_id: Some(report_id),
            },
            &format!("Ganti rugi kerusakan order {}", order.code),
        )
        .await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/damage-reports/{id}/compensate",
            report_id,
            &serde_json::json!({ "amount_rp": amount_rp, "note": request.note }),
        )
        .await?;
        tx.commit().await?;
        Ok(to_refund_dto(refund))
    }

    /// Menandai uang sudah ditransfer balik ke pelanggan.
    pub async fn complete_refund(
        &self,
        admin_id: Uuid,
        refund_id: Uuid,
        request: &CompleteRefundRequest,
    ) -> AppResult<RefundDto> {
        let transfer_ref = request.transfer_ref.trim();
        if transfer_ref.len() < 5 {
            return Err(AppError::Validation(
                "Nomor referensi transfer wajib diisi.".to_owned(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let refund = repo::complete_refund_tx(&mut tx, refund_id, transfer_ref, admin_id)
            .await?
            .ok_or_else(|| {
                AppError::Conflict("Refund tidak ditemukan atau sudah selesai.".to_owned())
            })?;
        post_balanced_journal_tx(
            &mut tx,
            &format!("refund:paid:{}", refund.id),
            "REFUND",
            refund.id,
            &format!("Refund ditransfer ref {transfer_ref}"),
            &build_refund_paid_postings(refund.amount_rp)?,
        )
        .await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/refunds/{id}/complete",
            refund.id,
            &serde_json::json!({ "transfer_ref": transfer_ref }),
        )
        .await?;
        tx.commit().await?;
        Ok(to_refund_dto(refund))
    }

    pub async fn list_compensations_to_review(&self) -> AppResult<Vec<SafetyCompensationDto>> {
        let rows = list_safety_compensations(&self.pool, "REVIEW").await?;
        Ok(rows
            .into_iter()
            .map(|row| SafetyCompensationDto {
                order_id: row.order_id,
                mitra_id: row.mitra_id,
                amount_rp: row.amount_rp,
            })
            .collect())
    }

    pub async fn review_compensation(
        &self,
        admin_id: Uuid,
        order_id: Uuid,
        approve: bool,
    ) -> AppResult<()> {
        let target = if approve { "APPROVED" } else { "REJECTED" };
        let mut tx = self.pool.begin().await?;
        if !transition_safety_compensation_tx(&mut tx, order_id, "REVIEW", target).await? {
            return Err(AppError::Conflict(
                "Kompensasi tidak ditemukan atau sudah ditinjau.".to_owned(),
            ));
        }
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/safety-compensations/{id}/review",
            order_id,
            &serde_json::json!({ "approve": approve }),
        )
        .await?;
        tx.commit().await?;
        self.post_approved_compensations().await?;
        Ok(())
    }

    /// Memasukkan kompensasi keselamatan yang sudah disetujui ke dompet mitra (dipanggil worker).
    pub async fn post_approved_compensations(&self) -> AppResult<usize> {
        let mut posted = 0_usize;
        for row in list_safety_compensations(&self.pool, "APPROVED").await? {
            if self.post_compensation(&row).await? {
                posted += 1;
            }
        }
        Ok(posted)
    }

    async fn post_compensation(&self, row: &SafetyCompensationRow) -> AppResult<bool> {
        let mut tx = self.pool.begin().await?;
        if !transition_safety_compensation_tx(&mut tx, row.order_id, "APPROVED", "POSTED").await? {
            return Ok(false);
        }
        post_balanced_journal_tx(
            &mut tx,
            &format!("safety:{}", row.order_id),
            "SAFETY_COMPENSATION",
            row.order_id,
            "Kompensasi pembatalan demi keselamatan mitra",
            &build_safety_compensation_postings(row.mitra_id, row.amount_rp)?,
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Mencatat dana DOKU yang sudah masuk ke rekening perusahaan beserta potongannya.
    pub async fn record_settlement(
        &self,
        admin_id: Uuid,
        request: &RecordSettlementRequest,
    ) -> AppResult<SettlementDto> {
        let reference = request.reference.trim();
        if reference.len() < 3 || request.gross_rp <= 0 || request.fee_rp < 0 {
            return Err(AppError::Validation(
                "Nomor settlement, nominal kotor, dan potongan wajib diisi dengan benar."
                    .to_owned(),
            ));
        }
        let postings = build_settlement_postings(request.gross_rp, request.fee_rp)?;

        let mut tx = self.pool.begin().await?;
        repo::advisory_lock_tx(&mut tx, DOKU_CLEARING).await?;
        let clearing_rp = repo::credit_balance_tx(&mut tx, DOKU_CLEARING).await?;
        let settlement_id = Uuid::new_v4();
        let (journal_id, is_new) = post_balanced_journal_tx(
            &mut tx,
            &format!("settlement:{reference}"),
            "SETTLEMENT",
            settlement_id,
            &format!("Settlement DOKU {reference}"),
            &postings,
        )
        .await?;
        if !is_new {
            return Err(AppError::Conflict(
                "Nomor settlement ini sudah pernah dicatat.".to_owned(),
            ));
        }
        // Saldo clearing berada di sisi debit, jadi nilainya negatif pada sisi kredit.
        if request.gross_rp > clearing_rp.saturating_neg() {
            return Err(AppError::Conflict(
                "Nominal settlement melebihi saldo pembayaran yang belum cair di DOKU.".to_owned(),
            ));
        }
        insert_admin_audit_log_tx(
            &mut tx,
            admin_id,
            "/admin/settlements",
            settlement_id,
            &serde_json::json!({
                "reference": reference,
                "gross_rp": request.gross_rp,
                "fee_rp": request.fee_rp,
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(SettlementDto {
            reference: reference.to_owned(),
            net_rp: request
                .gross_rp
                .checked_sub(request.fee_rp)
                .ok_or(AppError::ArithmeticOverflow)?,
            journal_id,
        })
    }
}

fn to_refund_dto(row: RefundRow) -> RefundDto {
    RefundDto {
        id: row.id,
        order_id: row.order_id,
        invoice_id: row.invoice_id,
        amount_rp: row.amount_rp,
        reason: row.reason,
        status: row.status,
        transfer_ref: row.transfer_ref,
        created_at: row.created_at,
        completed_at: row.completed_at,
    }
}
