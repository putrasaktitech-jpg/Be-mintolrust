//! Pencairan saldo mitra. Prinsipnya: setiap item hanya pernah dikirim SATU kali, dan hasil yang
//! belum pasti (timeout, 5xx) tetap `SENT` sampai DOKU atau admin memastikan hasil akhirnya.

use adapters::{
    BankAccountInput, DisbursementInput, DisbursementOutcome, DisbursementStatusInput,
    holder_names_match, normalize_bank_code,
};
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use orders_dispatch::{
    damage::held_wages,
    partner_stats::{week_progress, week_start},
    watch::ensure_no_escalated_job,
};
use partner::{VerifiedPayoutBankDto, get_verified_payout_bank, record_payout_bank_verdict};
use serde::Deserialize;
use shared::{AppError, AppResult, Rupiah};
use trust_ops::{insert_admin_audit_log_tx, insert_outbox_event_tx};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    ledger::{BIFAST_FEE_RP, build_payout_postings, mitra_payable_code, post_balanced_journal_tx},
    repo::{self, NewPayoutItem, PayoutBatchRow, PayoutItemRow},
    service::{
        DEFAULT_MIN_PAYOUT_RP, LedgerService, PayoutBatchSummaryDto, PayoutItemDto,
        to_payout_item_dto,
    },
};

/// Biaya tarik saldo yang dibayar mitra, sama dengan krayo-api.
pub const PARTNER_PAYOUT_FEE_RP: i64 = 2_500;

#[derive(Debug, Clone, Copy)]
pub struct PartnerBalance {
    pub available_rp: i64,
    pub pending_rp: i64,
    pub paid_out_rp: i64,
    /// Upah pesanan yang laporan kerusakannya masih diperiksa.
    pub damage_hold_rp: i64,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ResolvePayoutItemRequest {
    /// `true` bila dashboard DOKU menunjukkan dana sudah terkirim, `false` bila gagal/dana kembali.
    pub transferred: bool,
    /// Nomor referensi atau catatan bukti dari dashboard DOKU.
    pub evidence: String,
}

fn today_wib() -> NaiveDate {
    let now = Utc::now();
    FixedOffset::east_opt(7 * 3600).map_or_else(
        || now.date_naive(),
        |wib| now.with_timezone(&wib).date_naive(),
    )
}

fn payout_ref(item_id: Uuid) -> String {
    format!("PO-{}", item_id.simple())
}

impl LedgerService {
    /// Membuat batch pencairan; mitra tanpa rekening siap (mis. cooldown 24 jam) dilewati.
    pub async fn create_weekly_payout_batch(
        &self,
        admin_account_id: Uuid,
        period_start: NaiveDate,
        period_end: NaiveDate,
        min_payout_rp: Option<i64>,
    ) -> AppResult<PayoutBatchSummaryDto> {
        self.ensure_payout_enabled()?;
        if period_start > period_end || period_end > today_wib() {
            return Err(AppError::Validation(
                "Periode tidak valid: awal harus sebelum akhir dan akhir tidak boleh di masa depan."
                    .to_owned(),
            ));
        }
        let min_rp = min_payout_rp.unwrap_or(DEFAULT_MIN_PAYOUT_RP).max(10_000);

        let mut tx = self.pool.begin().await?;
        repo::advisory_lock_tx(&mut tx, "payout-batch").await?;
        let candidates = repo::list_eligible_mitra_balances_tx(&mut tx, period_end, min_rp).await?;

        let mut included = Vec::new();
        let mut skipped_cooldown_count = 0_usize;
        for candidate in candidates {
            let held_rp = held_wages(&self.pool, candidate.mitra_id).await?;
            let amount_rp = candidate.available_balance_rp - held_rp;
            if amount_rp < min_rp {
                continue;
            }
            if ensure_no_escalated_job(&self.pool, candidate.mitra_id)
                .await
                .is_err()
            {
                skipped_cooldown_count += 1;
                continue;
            }
            match get_verified_payout_bank(&self.pool, candidate.mitra_id).await {
                Ok(bank) => included.push(NewPayoutItem {
                    mitra_id: candidate.mitra_id,
                    amount_rp,
                    bank_code: bank.bank_code,
                    account_number_masked: bank.account_number_masked,
                }),
                Err(AppError::Conflict(_) | AppError::NotFound(_)) => skipped_cooldown_count += 1,
                Err(err) => return Err(err),
            }
        }
        if included.is_empty() {
            return Err(AppError::Conflict(
                "Tidak ada mitra yang memenuhi syarat pencairan (saldo cukup, rekening siap, dan tidak ada pencairan berjalan)."
                    .to_owned(),
            ));
        }

        let (batch, items) = repo::insert_payout_batch_tx(
            &mut tx,
            period_start,
            period_end,
            admin_account_id,
            &included,
        )
        .await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_account_id,
            "/admin/payout-batches",
            batch.id,
            &serde_json::json!({
                "count": items.len(),
                "total_rp": items.iter().map(|item| item.amount_rp).sum::<i64>(),
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(to_batch_dto(batch, items, skipped_cooldown_count))
    }

    pub async fn get_payout_batch(&self, batch_id: Uuid) -> AppResult<PayoutBatchSummaryDto> {
        let batch = repo::find_payout_batch(&self.pool, batch_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Batch payout tidak ditemukan.".to_owned()))?;
        let items = repo::list_batch_items(&self.pool, batch_id).await?;
        Ok(to_batch_dto(batch, items, 0))
    }

    /// Mengirim item `PENDING` pada batch. Aman dipanggil berulang atau bersamaan.
    pub async fn process_payout_batch(
        &self,
        admin_account_id: Uuid,
        batch_id: Uuid,
    ) -> AppResult<PayoutBatchSummaryDto> {
        self.ensure_payout_enabled()?;
        let batch = repo::find_payout_batch(&self.pool, batch_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Batch payout tidak ditemukan.".to_owned()))?;
        if !matches!(batch.status.as_str(), "APPROVED" | "PROCESSING") {
            return self.get_payout_batch(batch_id).await;
        }

        let mut tx = self.pool.begin().await?;
        insert_admin_audit_log_tx(
            &mut tx,
            admin_account_id,
            "/admin/payout-batches/{id}/process",
            batch_id,
            &serde_json::json!({}),
        )
        .await?;
        tx.commit().await?;

        for item in repo::list_batch_items(&self.pool, batch_id).await? {
            if item.status != "PENDING" {
                continue;
            }
            self.try_send(&item).await?;
        }
        self.get_payout_batch(batch_id).await
    }

    /// Masalah pada satu mitra tidak boleh menghentikan pencairan mitra lain.
    async fn try_send(&self, item: &PayoutItemRow) -> AppResult<()> {
        if let Err(err) = self.send_payout_item(item).await {
            tracing::error!(error = %err, item_id = %item.id, "item pencairan belum selesai");
            repo::note_payout_item(&self.pool, item.id, "Kendala sementara, perlu dicek ulang")
                .await?;
        }
        repo::refresh_batch_status(&self.pool, item.batch_id).await?;
        Ok(())
    }

    #[must_use]
    pub fn payout_enabled(&self) -> bool {
        self.payment.payout_enabled()
    }

    /// Jatah bebas biaya tarik pekan ini yang sudah terpakai.
    pub async fn used_free_payouts(&self, mitra_id: Uuid, now: DateTime<Utc>) -> AppResult<i64> {
        repo::count_quest_payouts(&self.pool, mitra_id, week_start(now)).await
    }

    /// Saldo yang bisa ditarik, yang sedang diproses, dan yang sudah ditransfer.
    pub async fn partner_balance(&self, mitra_id: Uuid) -> AppResult<PartnerBalance> {
        let ledger =
            repo::get_mitra_wallet_balance(&self.pool, &mitra_payable_code(mitra_id)).await?;
        let pending_rp = repo::sum_active_payouts(&self.pool, mitra_id).await?;
        let damage_hold_rp = held_wages(&self.pool, mitra_id).await?;
        Ok(PartnerBalance {
            available_rp: (ledger.available_balance_rp - pending_rp - damage_hold_rp).max(0),
            pending_rp,
            paid_out_rp: repo::sum_settled_payouts(&self.pool, mitra_id).await?,
            damage_hold_rp,
        })
    }

    pub async fn list_partner_payouts(&self, mitra_id: Uuid) -> AppResult<Vec<PayoutItemRow>> {
        repo::list_mitra_payout_items(&self.pool, mitra_id).await
    }

    /// Mitra menarik saldonya sendiri; uangnya langsung dikirim lewat Kirim DOKU.
    pub async fn request_payout(
        &self,
        mitra_id: Uuid,
        amount_rp: i64,
        now: DateTime<Utc>,
    ) -> AppResult<PayoutItemRow> {
        self.ensure_payout_enabled()?;
        if amount_rp < DEFAULT_MIN_PAYOUT_RP {
            return Err(AppError::Validation(format!(
                "Tarik saldo minimal {}.",
                Rupiah(DEFAULT_MIN_PAYOUT_RP)
            )));
        }
        ensure_no_escalated_job(&self.pool, mitra_id).await?;
        let bank = get_verified_payout_bank(&self.pool, mitra_id).await?;
        if normalize_bank_code(&bank.bank_code).is_none() {
            return Err(AppError::Conflict(
                "Tarik saldo belum bisa ke tujuan ini. Ganti ke rekening bank, ya.".to_owned(),
            ));
        }
        let progress = week_progress(&self.pool, mitra_id, now).await?;

        let mut tx = self.pool.begin().await?;
        // Kunci yang sama dengan pencairan pekanan, jadi saldo tidak bisa dipakai dua kali.
        repo::advisory_lock_tx(&mut tx, "payout-batch").await?;
        let balance = self.partner_balance(mitra_id).await?;
        if balance.pending_rp > 0 {
            return Err(AppError::Conflict(
                "Masih ada tarik saldo yang sedang diproses.".to_owned(),
            ));
        }
        if amount_rp > balance.available_rp {
            let mut message = format!("Saldo tersedia {}.", Rupiah(balance.available_rp));
            if balance.damage_hold_rp > 0 {
                message.push_str(&format!(
                    " {} ditahan karena laporan kerusakan sedang diperiksa.",
                    Rupiah(balance.damage_hold_rp)
                ));
            }
            return Err(AppError::Validation(message));
        }
        let used = self.used_free_payouts(mitra_id, now).await?;
        let is_free = progress.free_payouts_remaining(used) > 0;
        let item = repo::insert_requested_payout_tx(
            &mut tx,
            today_wib(),
            &NewPayoutItem {
                mitra_id,
                amount_rp,
                bank_code: bank.bank_code,
                account_number_masked: bank.account_number_masked,
            },
            if is_free { 0 } else { PARTNER_PAYOUT_FEE_RP },
            is_free,
        )
        .await?;
        tx.commit().await?;

        self.try_send(&item).await?;
        self.require_payout_of(mitra_id, item.id).await
    }

    /// Hanya selama uangnya belum diserahkan ke DOKU.
    pub async fn cancel_payout(&self, mitra_id: Uuid, item_id: Uuid) -> AppResult<PayoutItemRow> {
        let item = self.require_payout_of(mitra_id, item_id).await?;
        let mut tx = self.pool.begin().await?;
        let cancelled = repo::mark_payout_item_failed_tx(
            &mut tx,
            item.id,
            "PENDING",
            "Dibatalkan oleh partner",
        )
        .await?;
        tx.commit().await?;
        if !cancelled {
            return Err(AppError::Conflict(if item.status == "SENT" {
                "Uangnya sedang dikirim ke rekeningmu, jadi tidak bisa dibatalkan lagi.".to_owned()
            } else {
                "Penarikan ini sudah selesai diproses.".to_owned()
            }));
        }
        repo::refresh_batch_status(&self.pool, item.batch_id).await?;
        self.require_payout_of(mitra_id, item_id).await
    }

    async fn require_payout_of(&self, mitra_id: Uuid, item_id: Uuid) -> AppResult<PayoutItemRow> {
        repo::find_payout_item(&self.pool, item_id)
            .await?
            .filter(|item| item.mitra_id == mitra_id)
            .ok_or_else(|| AppError::NotFound("Penarikan tidak ditemukan.".to_owned()))
    }

    async fn send_payout_item(&self, item: &PayoutItemRow) -> AppResult<()> {
        let bank = match get_verified_payout_bank(&self.pool, item.mitra_id).await {
            Ok(bank) => bank,
            Err(AppError::Conflict(reason) | AppError::NotFound(reason)) => {
                return self.fail_payout_item(item, "PENDING", &reason).await;
            }
            Err(err) => return Err(err),
        };
        let Some(bank_code) = normalize_bank_code(&bank.bank_code) else {
            return self
                .fail_payout_item(item, "PENDING", "Bank belum didukung untuk pencairan")
                .await;
        };
        let balance =
            repo::get_mitra_wallet_balance(&self.pool, &mitra_payable_code(item.mitra_id)).await?;
        let held_rp = held_wages(&self.pool, item.mitra_id).await?;
        if balance.available_balance_rp - held_rp < item.amount_rp {
            return self
                .fail_payout_item(item, "PENDING", "Saldo mitra berubah dan tidak lagi cukup")
                .await;
        }

        let inquiry = self
            .payment
            .inquire_bank_account(BankAccountInput {
                bank_code: bank_code.to_owned(),
                account_number: bank.account_number.clone(),
                holder_name: bank.holder_name.clone(),
                amount_rp: item.net_rp(),
            })
            .await?;
        let name_matches = holder_names_match(&bank.holder_name, &inquiry.holder_name);
        record_payout_bank_verdict(
            &self.pool,
            item.mitra_id,
            &bank.account_number,
            name_matches,
        )
        .await?;
        if !name_matches {
            return self
                .fail_payout_item(
                    item,
                    "PENDING",
                    "Nama pemilik rekening di bank berbeda dari data mitra",
                )
                .await;
        }

        let claimed = repo::claim_payout_item(
            &self.pool,
            item.id,
            bank_code,
            &bank.account_number,
            &bank.account_number_masked,
            inquiry.fee_rp.unwrap_or(BIFAST_FEE_RP),
        )
        .await?;
        if !claimed {
            return Ok(()); // Proses lain sudah mengirim item ini.
        }

        self.transfer_claimed_item(item, bank_code, bank, inquiry.session_id)
            .await
    }

    async fn transfer_claimed_item(
        &self,
        item: &PayoutItemRow,
        bank_code: &str,
        bank: VerifiedPayoutBankDto,
        session_id: String,
    ) -> AppResult<()> {
        let outcome = self
            .payment
            .disburse(DisbursementInput {
                external_ref: payout_ref(item.id),
                bank_code: bank_code.to_owned(),
                account_number: bank.account_number,
                holder_name: bank.holder_name,
                beneficiary_phone: bank.phone_e164,
                amount_rp: item.net_rp(),
                session_id,
            })
            .await
            .unwrap_or_else(|err| DisbursementOutcome::Pending {
                reason: err.to_string(),
            });
        self.record_outcome(item, outcome).await
    }

    async fn record_outcome(
        &self,
        item: &PayoutItemRow,
        outcome: DisbursementOutcome,
    ) -> AppResult<()> {
        match outcome {
            DisbursementOutcome::Settled { provider_ref } => {
                let reference = provider_ref.unwrap_or_else(|| payout_ref(item.id));
                self.settle_payout_item(item.id, &reference, None).await
            }
            DisbursementOutcome::Rejected { reason } => {
                self.fail_payout_item(item, "SENT", &reason).await
            }
            DisbursementOutcome::Pending { reason } => {
                tracing::warn!(item_id = %item.id, reason, "hasil transfer belum pasti");
                repo::note_payout_item(&self.pool, item.id, &reason).await
            }
        }
    }

    async fn settle_payout_item(
        &self,
        item_id: Uuid,
        reference: &str,
        audit: Option<(Uuid, &ResolvePayoutItemRequest)>,
    ) -> AppResult<()> {
        let mut tx = self.pool.begin().await?;
        if !repo::mark_payout_item_settled_tx(&mut tx, item_id, reference).await? {
            return Ok(());
        }
        // Dibaca ulang karena biaya transfer baru diketahui saat item diklaim.
        let item = repo::find_payout_item(&self.pool, item_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Item payout tidak ditemukan.".to_owned()))?;
        let postings = build_payout_postings(
            item.mitra_id,
            item.amount_rp,
            item.admin_fee_rp,
            item.fee_rp.unwrap_or(BIFAST_FEE_RP),
        )?;
        post_balanced_journal_tx(
            &mut tx,
            &format!("payout:{}:{}", item.batch_id, item.id),
            "PAYOUT",
            item.id,
            &format!("Pencairan BI-Fast mitra {}", item.mitra_id),
            &postings,
        )
        .await?;
        if let Some((admin_id, request)) = audit {
            audit_resolution(&mut tx, admin_id, item_id, request).await?;
        }
        let account_id = get_verified_payout_bank(&self.pool, item.mitra_id)
            .await
            .ok()
            .and_then(|bank| bank.account_id);
        insert_outbox_event_tx(
            &mut tx,
            "PAYOUT_SETTLED",
            "HIGH",
            &serde_json::json!({
                "batch_id": item.batch_id,
                "item_id": item.id,
                "mitra_id": item.mitra_id,
                "account_id": account_id,
                "amount_rp": item.amount_rp,
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn fail_payout_item(
        &self,
        item: &PayoutItemRow,
        from_status: &str,
        reason: &str,
    ) -> AppResult<()> {
        let mut tx = self.pool.begin().await?;
        repo::mark_payout_item_failed_tx(&mut tx, item.id, from_status, reason).await?;
        tx.commit().await?;
        tracing::warn!(item_id = %item.id, reason, "pencairan mitra gagal, saldo tetap utuh");
        Ok(())
    }

    /// Memastikan hasil akhir transfer yang belum pasti lewat cek status DOKU (dipanggil worker).
    pub async fn poll_sent_payouts(&self) -> AppResult<usize> {
        if !self.payment.payout_enabled() {
            return Ok(0);
        }
        for item in repo::list_waiting_requests(&self.pool).await? {
            self.try_send(&item).await?;
        }
        let items = repo::list_sent_items_to_poll(&self.pool).await?;
        for item in &items {
            let outcome = self
                .payment
                .inquire_disbursement(DisbursementStatusInput {
                    external_ref: payout_ref(item.id),
                    bank_code: item.bank_code.clone(),
                    account_number: item.bank_account_number.clone().unwrap_or_default(),
                })
                .await
                .unwrap_or_else(|err| DisbursementOutcome::Pending {
                    reason: err.to_string(),
                });
            self.record_outcome(item, outcome).await?;
            repo::refresh_batch_status(&self.pool, item.batch_id).await?;
        }
        Ok(items.len())
    }

    /// Keputusan manual admin untuk item yang tak kunjung pasti, berdasarkan dashboard DOKU.
    pub async fn resolve_payout_item(
        &self,
        admin_account_id: Uuid,
        item_id: Uuid,
        request: &ResolvePayoutItemRequest,
    ) -> AppResult<PayoutItemDto> {
        let evidence = request.evidence.trim();
        if evidence.len() < 5 {
            return Err(AppError::Validation(
                "Isi bukti dari dashboard DOKU (minimal 5 karakter).".to_owned(),
            ));
        }
        let item = repo::find_payout_item(&self.pool, item_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Item payout tidak ditemukan.".to_owned()))?;
        if item.status != "SENT" {
            return Err(AppError::Conflict(
                "Hanya pencairan yang hasilnya belum pasti yang bisa diputuskan manual.".to_owned(),
            ));
        }

        if request.transferred {
            self.settle_payout_item(item_id, evidence, Some((admin_account_id, request)))
                .await?;
        } else {
            let mut tx = self.pool.begin().await?;
            if repo::mark_payout_item_failed_tx(&mut tx, item_id, "SENT", evidence).await? {
                audit_resolution(&mut tx, admin_account_id, item_id, request).await?;
            }
            tx.commit().await?;
        }
        repo::refresh_batch_status(&self.pool, item.batch_id).await?;
        repo::find_payout_item(&self.pool, item_id)
            .await?
            .map(to_payout_item_dto)
            .ok_or_else(|| AppError::NotFound("Item payout tidak ditemukan.".to_owned()))
    }

    fn ensure_payout_enabled(&self) -> AppResult<()> {
        if self.payment.payout_enabled() {
            Ok(())
        } else {
            Err(AppError::Conflict(
                "Pencairan belum aktif karena data Kirim DOKU belum lengkap.".to_owned(),
            ))
        }
    }
}

async fn audit_resolution(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    admin_id: Uuid,
    item_id: Uuid,
    request: &ResolvePayoutItemRequest,
) -> AppResult<()> {
    insert_admin_audit_log_tx(
        tx,
        admin_id,
        "/admin/payout-items/{id}/resolve",
        item_id,
        &serde_json::json!({
            "transferred": request.transferred,
            "evidence": request.evidence,
        }),
    )
    .await
}

fn to_batch_dto(
    batch: PayoutBatchRow,
    items: Vec<PayoutItemRow>,
    skipped_cooldown_count: usize,
) -> PayoutBatchSummaryDto {
    PayoutBatchSummaryDto {
        id: batch.id,
        period_start: batch.period_start,
        period_end: batch.period_end,
        status: batch.status,
        included_count: items.len(),
        skipped_cooldown_count,
        items: items.into_iter().map(to_payout_item_dto).collect(),
    }
}
