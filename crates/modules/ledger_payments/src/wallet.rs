//! Uang pelanggan di DOKU Wallet miliknya: menghubungkan akun, menahan, mengambil, dan melepas.
//! Setiap perintah dicatat sebelum dikirim; bila DOKU tidak menjawab, hasilnya ditanyakan lewat
//! cek status, tidak pernah ditebak.

use std::{collections::HashSet, sync::Arc};

use adapters::{
    CreateWalletAccountInput, CustomerToken, DokuWalletClient, UnbindWalletInput, WalletError,
    WalletHoldCommand, WalletOp, WalletOpStatus, WalletOtpInput, WalletProvider, WalletResult,
};
use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use identity::{find_account_by_id, verify_account_pin};
use orders_dispatch::{
    VisitSlot, choose_wallet, find_order_by_id, list_wallet_orders, repo::OrderRow,
    set_wallet_status, transition_safety_compensation_tx, visit_window_start,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::{AppError, AppResult, DokuConfig, Rupiah, decrypt_secret, encrypt_secret};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    repo::{self, PaymentInvoiceRow},
    service::{LedgerService, wallet_due},
    wallet_repo::{self, NewWalletHold, NewWalletLink, TokenUpdate, WalletHoldRow, WalletLinkRow},
};

pub const NOT_LINKED: &str = "DOKU_BELUM_TERHUBUNG";
pub const NOT_ENOUGH: &str = "SALDO_KURANG";
/// DOKU melepas tahanan setelah 24 jam, jadi uang baru ditahan menjelang kunjungan.
const HOLD_BEFORE_VISIT_HOURS: i64 = 3;
/// Sebelum mitra berangkat, tahanan harus masih cukup lama untuk sampai pekerjaannya selesai.
const MIN_HOLD_LEFT_HOURS: i64 = 12;
/// Token diperbarui sedikit lebih awal supaya tidak habis di tengah perintah.
const TOKEN_MARGIN_SECS: i64 = 60;
const TOKEN_WAIT_TRIES: u32 = 12;
const TOKEN_WAIT_MS: u64 = 500;
const OTP_RESEND_SECS: i64 = 60;
/// Selama ini perintah yang belum dikenal DOKU dianggap masih di jalan.
const SEND_LEASE_MINUTES: i64 = 5;
const RETRY_UNSURE_SECS: i64 = 60;
const RETRY_SHORT_SECS: i64 = 5 * 60;

#[derive(Clone)]
pub struct WalletService {
    pub ledger: LedgerService,
    pub provider: Arc<dyn WalletProvider>,
    /// Bahan kunci enkripsi token pelanggan.
    pub token_secret: String,
    pub public_url: String,
    pub app_return_url: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct StartWalletLinkRequest {
    /// Nama lengkap sesuai e-KTP; bawaan memakai nama akun Mintol.
    pub name: Option<String>,
    pub email: Option<String>,
    /// Diisi bila pelanggan sudah punya akun DOKU.
    pub doku_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct WalletOtpRequest {
    pub otp: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ConfirmWalletLinkRequest {
    pub code: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UnlinkWalletRequest {
    pub pin: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ChooseWalletRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WalletStepDto {
    /// `OTP` = minta kode, `WEB` = buka `url` di browser, `DONE` = selesai.
    pub next: &'static str,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WalletPaymentDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub order_code: String,
    pub amount_rp: i64,
    pub paid_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CustomerWalletDto {
    pub linked: bool,
    /// `OTP`, `PIN`, `BINDING`, `LINKED`, `EXPIRED`, atau kosong bila belum pernah menghubungkan.
    pub link_status: Option<String>,
    pub phone: String,
    pub account_name: String,
    /// Kosong bila belum terhubung atau DOKU sedang tidak menjawab.
    pub available_balance_rp: Option<i64>,
    pub held_balance_rp: i64,
    pub payments: Vec<WalletPaymentDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OrderWalletDto {
    pub order_id: Uuid,
    pub wallet_status: String,
}

/// Hasil sebuah perintah uang ke DOKU.
enum Outcome {
    Done(Box<WalletHoldRow>),
    /// Saldo kurang: tidak ada uang yang bergerak.
    Short,
    /// Ditolak pasti: tidak ada uang yang bergerak.
    Refused,
    /// Belum pasti; diperiksa lagi pada putaran berikutnya.
    Unsure,
}

impl WalletService {
    /// `None` bila fitur DOKU Wallet tidak dinyalakan.
    pub fn from_config(
        ledger: &LedgerService,
        config: Option<&DokuConfig>,
    ) -> AppResult<Option<Self>> {
        let Some(doku) = config else { return Ok(None) };
        let (Some(wallet), Some(client)) = (&doku.wallet, DokuWalletClient::from_config(doku)?)
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            ledger: ledger.clone(),
            provider: Arc::new(client),
            token_secret: format!("mintol-doku-token:{}", doku.secret_key),
            public_url: wallet.public_url.clone(),
            app_return_url: wallet.app_return_url.clone(),
        }))
    }

    fn pool(&self) -> &PgPool {
        &self.ledger.pool
    }

    // ---------- Menghubungkan akun ----------

    fn return_url(&self) -> String {
        format!("{}/v1/webhooks/doku/wallet-return", self.public_url)
    }

    fn app_url(&self, query: &str) -> String {
        let joiner = if self.app_return_url.contains('?') {
            '&'
        } else {
            '?'
        };
        format!("{}{joiner}{query}", self.app_return_url)
    }

    /// Belum punya akun DOKU: dibuatkan, lalu OTP dan PIN. Sudah punya: langsung ke halaman
    /// persetujuan DOKU. Nomor HP selalu nomor akun Mintol ini.
    pub async fn start_link(
        &self,
        account_id: Uuid,
        req: &StartWalletLinkRequest,
    ) -> AppResult<WalletStepDto> {
        let (phone, account_name) = self.account_contact(account_id).await?;
        let current = wallet_repo::find_link(self.pool(), account_id).await?;
        if current.as_ref().is_some_and(|l| l.status == "LINKED") {
            return Err(AppError::Conflict(
                "DOKU Wallet sudah terhubung.".to_owned(),
            ));
        }
        let name = clean(req.name.as_deref()).unwrap_or(account_name);
        if name.chars().count() < 3 {
            return Err(AppError::Validation(
                "Isi nama lengkap sesuai e-KTP.".to_owned(),
            ));
        }
        let email = clean(req.email.as_deref());
        // Percobaan sebelumnya sudah punya akun DOKU: tidak perlu dibuat lagi.
        let known_id = current.as_ref().and_then(|l| l.doku_account_id.clone());
        let doku_id = clean(req.doku_id.as_deref()).or(known_id.filter(|_| email.is_none()));
        let link_ref = Uuid::new_v4().to_string();
        if let Some(doku_id) = doku_id {
            if !is_doku_id(&doku_id) {
                return Err(AppError::Validation("DOKU ID tidak valid.".to_owned()));
            }
            let url = self.bind(account_id, link_ref, name, doku_id).await?;
            return Ok(open_page(url));
        }
        let email = email
            .filter(|e| is_email(e))
            .ok_or_else(|| AppError::Validation("Isi email yang aktif.".to_owned()))?;
        let resend_after = Utc::now() - Duration::seconds(OTP_RESEND_SECS);
        if current.is_some_and(|l| l.status == "OTP" && l.updated_at > resend_after) {
            return Err(AppError::Conflict(
                "Kode baru saja dikirim. Tunggu 1 menit untuk minta lagi.".to_owned(),
            ));
        }
        let created = self
            .provider
            .create_account(CreateWalletAccountInput {
                external_ref: link_ref.clone(),
                name: name.clone(),
                phone,
                email,
                redirect_url: self.return_url(),
            })
            .await;
        let reference_no = match created {
            Ok(reference_no) => reference_no,
            Err(err @ WalletError::Rejected { .. }) => {
                tracing::warn!(error = %err, "DOKU menolak pembuatan akun");
                return Err(AppError::Conflict(
                    "DOKU belum bisa membuatkan akun untuk nomor ini. Kalau sudah punya akun DOKU, masukkan DOKU ID-mu."
                        .to_owned(),
                ));
            }
            Err(err) => return Err(explain(err)),
        };
        self.save_link(NewWalletLink {
            account_id,
            status: "OTP",
            link_ref,
            name,
            reference_no: Some(reference_no),
            doku_account_id: None,
            link_id: None,
        })
        .await?;
        Ok(WalletStepDto {
            next: "OTP",
            url: None,
        })
    }

    async fn bind(
        &self,
        account_id: Uuid,
        link_ref: String,
        name: String,
        doku_account_id: String,
    ) -> AppResult<String> {
        let binding = self
            .provider
            .bind(&link_ref, &doku_account_id, &self.return_url())
            .await
            .map_err(explain)?;
        if !binding.consent_url.starts_with("https://") {
            return Err(AppError::ExternalService(
                "Halaman persetujuan DOKU tidak tersedia.".to_owned(),
            ));
        }
        self.save_link(NewWalletLink {
            account_id,
            status: "BINDING",
            link_ref,
            name,
            reference_no: None,
            doku_account_id: Some(doku_account_id),
            link_id: binding.link_id,
        })
        .await?;
        Ok(binding.consent_url)
    }

    async fn save_link(&self, link: NewWalletLink) -> AppResult<()> {
        if wallet_repo::save_link(self.pool(), &link).await? {
            Ok(())
        } else {
            Err(AppError::Conflict(
                "DOKU Wallet sudah terhubung.".to_owned(),
            ))
        }
    }

    /// OTP untuk membuat akun, atau untuk memutus akun yang sudah terhubung.
    pub async fn verify_otp(&self, account_id: Uuid, otp: &str) -> AppResult<WalletStepDto> {
        let no_code = || AppError::Conflict("Tidak ada kode yang ditunggu.".to_owned());
        let link = wallet_repo::find_link(self.pool(), account_id)
            .await?
            .ok_or_else(no_code)?;
        let unlinking = link.status == "LINKED";
        let (external_ref, reference_no) = match link.status.as_str() {
            "LINKED" => (link.unlink_ref, link.unlink_reference_no),
            "OTP" => (Some(link.link_ref), link.reference_no),
            _ => (None, None),
        };
        let external_ref = external_ref.ok_or_else(no_code)?;
        let reference_no = reference_no.ok_or_else(no_code)?;
        let otp = otp.trim();
        if !(4..=8).contains(&otp.len()) || !otp.chars().all(|c| c.is_ascii_digit()) {
            return Err(AppError::Validation("Kode OTP berupa angka.".to_owned()));
        }

        let pin_page = self
            .provider
            .verify_otp(WalletOtpInput {
                external_ref: external_ref.clone(),
                reference_no,
                otp: otp.to_owned(),
                device_id: account_id.to_string(),
            })
            .await
            .map_err(explain)?;
        if unlinking {
            wallet_repo::delete_link(self.pool(), account_id, &external_ref).await?;
            return Ok(WalletStepDto {
                next: "DONE",
                url: None,
            });
        }
        let url = pin_page
            .filter(|url| url.starts_with("https://"))
            .ok_or_else(|| {
                AppError::ExternalService("Halaman PIN DOKU tidak tersedia.".to_owned())
            })?;
        wallet_repo::mark_link_waiting_pin(self.pool(), &external_ref).await?;
        Ok(open_page(url))
    }

    /// Browser pelanggan kembali dari DOKU: pertama membawa accountId (PIN jadi), lalu authCode
    /// (setuju). Mengembalikan alamat tujuan berikutnya; gagal pun kembali ke aplikasi.
    ///
    /// Akun belum terhubung di sini. Alamat persetujuan bisa dikirim ke orang lain, jadi kode
    /// konfirmasi hanya diberikan ke HP yang menyetujui dan harus dikirim balik oleh akun yang sama.
    pub async fn handle_return(
        &self,
        status: &str,
        link_ref: &str,
        doku_account_id: &str,
        auth_code: &str,
    ) -> String {
        let next = if status == "SUCCESS" && !link_ref.is_empty() {
            self.next_after_return(link_ref, doku_account_id, auth_code)
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(error = %err, "kembali dari DOKU gagal diproses");
                    None
                })
        } else {
            None
        };
        next.unwrap_or_else(|| self.app_url("status=gagal"))
    }

    async fn next_after_return(
        &self,
        link_ref: &str,
        doku_account_id: &str,
        auth_code: &str,
    ) -> AppResult<Option<String>> {
        let Some(link) = wallet_repo::find_link_by_ref(self.pool(), link_ref).await? else {
            return Ok(None);
        };
        if link.status == "PIN" && is_doku_id(doku_account_id) {
            let url = self
                .bind(
                    link.account_id,
                    link.link_ref,
                    link.name,
                    doku_account_id.to_owned(),
                )
                .await?;
            return Ok(Some(url));
        }
        if link.status != "BINDING" || auth_code.is_empty() {
            return Ok(None);
        }
        let mut bytes = [0_u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let code = URL_SAFE_NO_PAD.encode(bytes);
        let sealed = encrypt_secret(&self.token_secret, auth_code)?;
        let saved =
            wallet_repo::save_consent(self.pool(), link_ref, &sealed, &sha256_hex(&code)).await?;
        Ok(saved.then(|| self.app_url(&format!("status=setuju&code={code}"))))
    }

    pub async fn confirm_link(&self, account_id: Uuid, code: &str) -> AppResult<CustomerWalletDto> {
        let mismatch = || {
            AppError::Conflict(
                "Persetujuan DOKU tidak cocok. Ulangi menghubungkan dari awal.".to_owned(),
            )
        };
        let link = wallet_repo::find_link(self.pool(), account_id)
            .await?
            .filter(|l| {
                l.status == "BINDING"
                    && l.confirm_hash.as_deref() == Some(sha256_hex(code.trim()).as_str())
            })
            .ok_or_else(mismatch)?;
        let auth_code_enc = link.auth_code_enc.as_deref().ok_or_else(mismatch)?;
        let doku_account_id = link.doku_account_id.as_deref().ok_or_else(mismatch)?;
        if wallet_repo::is_linked_elsewhere(self.pool(), doku_account_id, account_id).await? {
            return Err(AppError::Conflict(
                "DOKU Wallet ini sudah terhubung ke akun Mintol lain.".to_owned(),
            ));
        }
        let auth_code = decrypt_secret(&self.token_secret, auth_code_enc)?;
        let token = self
            .provider
            .token_from_auth_code(&auth_code)
            .await
            .map_err(explain)?;
        if !self.store_token(&link, &token).await? {
            return Err(mismatch());
        }
        self.summary(account_id).await
    }

    pub async fn start_unlink(&self, account_id: Uuid, pin: &str) -> AppResult<WalletStepDto> {
        verify_account_pin(self.pool(), account_id, pin).await?;
        let link = self.linked(account_id).await?;
        if wallet_repo::has_live_hold(self.pool(), account_id).await? {
            return Err(AppError::Conflict(
                "Masih ada uang pesanan yang ditahan. Tunggu pesanannya selesai dulu.".to_owned(),
            ));
        }
        let (phone, _) = self.account_contact(account_id).await?;
        let unlink_ref = Uuid::new_v4().to_string();
        let reference_no = self
            .provider
            .unbind(UnbindWalletInput {
                external_ref: unlink_ref.clone(),
                link_id: link.link_id.unwrap_or_default(),
                device_id: account_id.to_string(),
                phone,
            })
            .await
            .map_err(explain)?;
        wallet_repo::save_unlink(self.pool(), account_id, &unlink_ref, &reference_no).await?;
        Ok(WalletStepDto {
            next: "OTP",
            url: None,
        })
    }

    async fn linked(&self, account_id: Uuid) -> AppResult<WalletLinkRow> {
        wallet_repo::find_link(self.pool(), account_id)
            .await?
            .filter(|l| l.status == "LINKED")
            .ok_or_else(not_linked)
    }

    async fn account_contact(&self, account_id: Uuid) -> AppResult<(String, String)> {
        let account = find_account_by_id(self.pool(), account_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Akun tidak ditemukan.".to_owned()))?;
        Ok((account.phone_e164, account.name))
    }

    // ---------- Token pelanggan ----------

    async fn store_token(&self, link: &WalletLinkRow, token: &CustomerToken) -> AppResult<bool> {
        let refresh_token_enc = match &token.refresh_token {
            Some(refresh) => Some(encrypt_secret(&self.token_secret, refresh)?),
            None => None,
        };
        let update = TokenUpdate {
            access_token_enc: encrypt_secret(&self.token_secret, &token.access_token)?,
            expires_at: token.expires_at,
            refresh_token_enc,
        };
        wallet_repo::save_token(self.pool(), link, &update).await
    }

    /// `stale` = token yang baru saja ditolak DOKU. Gagal di sini berarti belum ada perintah
    /// apa pun yang terkirim.
    async fn customer_token(&self, account_id: Uuid, stale: Option<&str>) -> WalletResult<String> {
        for _ in 0..TOKEN_WAIT_TRIES {
            let link = self.linked(account_id).await.map_err(as_wallet_error)?;
            if let Some(token) = self.usable_token(&link, stale) {
                return Ok(token);
            }
            let claimed = wallet_repo::claim_token_renewal(self.pool(), &link)
                .await
                .map_err(as_wallet_error)?;
            if claimed {
                return self.renew_token(&link).await;
            }
            // Proses lain sedang memperbaruinya: pakai hasilnya.
            tokio::time::sleep(std::time::Duration::from_millis(TOKEN_WAIT_MS)).await;
        }
        Err(WalletError::Unsure(
            "token pelanggan masih diperbarui proses lain".to_owned(),
        ))
    }

    fn usable_token(&self, link: &WalletLinkRow, stale: Option<&str>) -> Option<String> {
        let fresh_until = Utc::now() + Duration::seconds(TOKEN_MARGIN_SECS);
        link.access_token_expires_at
            .filter(|at| *at > fresh_until)?;
        // Kunci DOKU diganti: token lama tidak terbaca, cukup minta yang baru.
        decrypt_secret(&self.token_secret, link.access_token_enc.as_deref()?)
            .ok()
            .filter(|token| Some(token.as_str()) != stale)
    }

    /// Token hanya hidup 15 menit, sedangkan uang diambil berjam-jam kemudian.
    async fn renew_token(&self, link: &WalletLinkRow) -> WalletResult<String> {
        let result = match self.token_from_link(link).await {
            Ok(token) => Ok(token),
            Err(first) => match self.token_from_refresh(link).await {
                Ok(token) => Ok(token),
                // Satu saja belum pasti berarti sambungannya belum tentu habis.
                Err(WalletError::Rejected { .. }) => Err(first),
                Err(second) => Err(second),
            },
        };
        match result {
            Ok(token) => {
                let saved = self
                    .store_token(link, &token)
                    .await
                    .map_err(as_wallet_error)?;
                if saved {
                    Ok(token.access_token)
                } else {
                    Err(as_wallet_error(not_linked()))
                }
            }
            Err(err) => {
                tracing::warn!(account_id = %link.account_id, error = %err, "token DOKU belum bisa diperbarui");
                let expired = matches!(err, WalletError::Rejected { .. });
                wallet_repo::finish_failed_renewal(self.pool(), link, expired)
                    .await
                    .map_err(as_wallet_error)?;
                Err(if expired {
                    as_wallet_error(not_linked())
                } else {
                    err
                })
            }
        }
    }

    async fn token_from_link(&self, link: &WalletLinkRow) -> WalletResult<CustomerToken> {
        let doku_account_id = link.doku_account_id.as_deref().unwrap_or_default();
        let auth_code = self.provider.auth_code_for(doku_account_id).await?;
        self.provider.token_from_auth_code(&auth_code).await
    }

    async fn token_from_refresh(&self, link: &WalletLinkRow) -> WalletResult<CustomerToken> {
        let refresh = link
            .refresh_token_enc
            .as_deref()
            .and_then(|sealed| decrypt_secret(&self.token_secret, sealed).ok())
            .ok_or_else(|| WalletError::Rejected {
                code: "REFRESH".to_owned(),
                message: "refresh token tidak ada".to_owned(),
            })?;
        self.provider.token_from_refresh(&refresh).await
    }

    // ---------- Saldo & pilihan bayar ----------

    /// Saldo aktif di DOKU, di luar yang sedang ditahan.
    async fn balance(&self, account_id: Uuid) -> WalletResult<i64> {
        let token = self.customer_token(account_id, None).await?;
        match self.provider.balance(&token).await {
            Err(err) if err.token_invalid() => {
                let fresh = self.customer_token(account_id, Some(&token)).await?;
                self.provider.balance(&fresh).await
            }
            other => other,
        }
    }

    pub async fn summary(&self, account_id: Uuid) -> AppResult<CustomerWalletDto> {
        let (phone, account_name) = self.account_contact(account_id).await?;
        let was_linked = wallet_repo::find_link(self.pool(), account_id)
            .await?
            .is_some_and(|l| l.status == "LINKED");
        let available_balance_rp = if was_linked {
            match self.balance(account_id).await {
                Ok(balance) => Some(balance),
                Err(err) => {
                    tracing::warn!(%account_id, error = %err, "saldo DOKU Wallet gagal dibaca");
                    None
                }
            }
        } else {
            None
        };
        // Dibaca lagi: membaca saldo bisa mendapati sambungannya sudah habis.
        let link = wallet_repo::find_link(self.pool(), account_id).await?;
        let payments = wallet_repo::list_captured(self.pool(), account_id).await?;
        Ok(CustomerWalletDto {
            linked: link.as_ref().is_some_and(|l| l.status == "LINKED"),
            link_status: link.as_ref().map(|l| l.status.clone()),
            phone,
            account_name: link.map_or(account_name, |l| l.name),
            available_balance_rp,
            held_balance_rp: wallet_repo::sum_held(self.pool(), account_id).await?,
            payments: payments
                .into_iter()
                .map(|h| WalletPaymentDto {
                    id: h.id,
                    order_id: h.order_id,
                    order_code: h.order_code,
                    amount_rp: h.captured_rp.unwrap_or(h.amount_rp),
                    paid_at: h.updated_at,
                })
                .collect(),
        })
    }

    /// Dipakai sebelum memesan: saldo kurang tidak boleh meninggalkan pesanan yang setengah jadi.
    pub async fn ensure_balance(&self, account_id: Uuid, needed_rp: i64) -> AppResult<()> {
        let balance = self.balance(account_id).await.map_err(explain)?;
        ensure_enough(needed_rp, balance)
    }

    /// Memilih atau membatalkan bayar dari DOKU Wallet. Saldonya dicek sekarang, uangnya baru
    /// ditahan menjelang kunjungan oleh `mintol-worker`.
    pub async fn choose_for_order(
        &self,
        account_id: Uuid,
        order_id: Uuid,
        enabled: bool,
    ) -> AppResult<OrderWalletDto> {
        if enabled {
            let order = find_order_by_id(self.pool(), order_id)
                .await?
                .ok_or_else(|| AppError::NotFound("Pesanan tidak ditemukan.".to_owned()))?;
            if order.customer_id != account_id {
                return Err(AppError::Forbidden);
            }
            let held = wallet_repo::find_live_hold(self.pool(), order_id)
                .await?
                .map_or(0, |h| h.amount_rp);
            let balance = self.balance(account_id).await.map_err(explain)?;
            ensure_enough(order.locked_total_rp, held + balance)?;
        }
        let order = choose_wallet(self.pool(), order_id, account_id, enabled).await?;
        if enabled {
            self.ledger.close_other_invoices(order_id).await?;
        }
        Ok(OrderWalletDto {
            order_id: order.id,
            wallet_status: order.wallet_status,
        })
    }

    // ---------- Penyapu (mintol-worker) ----------

    /// Satu putaran: pastikan perintah yang menggantung, bukukan uang yang sudah diambil, lalu
    /// tahan, ambil, atau lepas uang sesuai status tiap pesanan. Aman dijalankan berulang.
    pub async fn run_sweep(&self) -> AppResult<()> {
        for hold in wallet_repo::list_open_ops(self.pool()).await? {
            if let Err(err) = self.settle(hold.clone()).await {
                tracing::warn!(hold_ref = %hold.hold_ref, error = %err, "cek perintah DOKU gagal");
            }
        }
        for (external_ref, captured_rp) in wallet_repo::list_unbooked_captures(self.pool()).await? {
            if let Err(err) = self.ledger.apply_payment(&external_ref, captured_rp).await {
                tracing::error!(%external_ref, error = %err, "uang DOKU Wallet belum terbukukan");
            }
        }

        // Tahanan dibaca sebelum pesanan, agar tahanan pesanan yang masih aktif tidak ikut dilepas.
        let idle = wallet_repo::list_idle_holds(self.pool()).await?;
        let orders = list_wallet_orders(self.pool()).await?;
        let now = Utc::now();
        for order in &orders {
            if order.wallet_next_at.is_some_and(|at| at > now) {
                continue;
            }
            if let Err(err) = self.sync_order(order, now).await {
                tracing::error!(order_id = %order.id, error = %err, "sinkron DOKU Wallet gagal");
                let retry = now + Duration::seconds(RETRY_UNSURE_SECS);
                set_wallet_status(self.pool(), order.id, &order.wallet_status, Some(retry)).await?;
            }
        }
        let active: HashSet<Uuid> = orders.iter().map(|o| o.id).collect();
        for hold in idle {
            if !active.contains(&hold.order_id)
                && let Err(err) = self.release(hold.clone()).await
            {
                tracing::warn!(hold_ref = %hold.hold_ref, error = %err, "lepas tahanan gagal");
            }
        }
        Ok(())
    }

    async fn sync_order(&self, order: &OrderRow, now: DateTime<Utc>) -> AppResult<()> {
        match order.status.as_str() {
            "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS" => {
                let outcome = self.ensure_hold(order, order.locked_total_rp, 0).await?;
                self.record_hold(order, &outcome, now).await
            }
            "ASSIGNED" if hold_is_due(order, now)? => {
                let outcome = self
                    .ensure_hold(order, order.locked_total_rp, MIN_HOLD_LEFT_HOURS)
                    .await?;
                self.record_hold(order, &outcome, now).await
            }
            // Belum waktunya: uang pelanggan tidak dikunci lebih lama dari yang perlu.
            "SEARCHING" | "ASSIGNED" => {
                if self.release_for(order.id).await? && order.wallet_status == "HELD" {
                    set_wallet_status(self.pool(), order.id, "WAITING", None).await?;
                }
                Ok(())
            }
            _ => self.collect(order, now).await,
        }
    }

    async fn record_hold(
        &self,
        order: &OrderRow,
        outcome: &Outcome,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        let (status, wait_secs) = match outcome {
            Outcome::Done(_) => ("HELD", 0),
            Outcome::Short => ("SHORT", RETRY_SHORT_SECS),
            Outcome::Refused => ("FAILED", 0),
            Outcome::Unsure => (order.wallet_status.as_str(), RETRY_UNSURE_SECS),
        };
        if status == order.wallet_status && wait_secs == 0 {
            return Ok(());
        }
        let next_at = (wait_secs > 0).then(|| now + Duration::seconds(wait_secs));
        set_wallet_status(self.pool(), order.id, status, next_at).await
    }

    /// Pekerjaan selesai atau dibatalkan: ambil yang harus dibayar, lepaskan sisanya.
    async fn collect(&self, order: &OrderRow, now: DateTime<Utc>) -> AppResult<()> {
        let Some(invoice) = self.ledger.open_wallet_invoice(order.id).await? else {
            // Pelanggan yang sedang membayar lewat QRIS/VA ditunggu sampai tagihannya selesai.
            if wallet_due(order).is_none() && self.release_for(order.id).await? {
                set_wallet_status(self.pool(), order.id, "DONE", None).await?;
            }
            return Ok(());
        };
        let outcome = self.collect_invoice(order, &invoice).await?;
        match outcome {
            Outcome::Done(hold) => {
                let paid_rp = hold.captured_rp.unwrap_or(invoice.amount_rp);
                self.ledger
                    .apply_payment(&invoice.external_ref, paid_rp)
                    .await?;
                set_wallet_status(self.pool(), order.id, "DONE", None).await
            }
            Outcome::Unsure => {
                let retry = now + Duration::seconds(RETRY_UNSURE_SECS);
                set_wallet_status(self.pool(), order.id, &order.wallet_status, Some(retry)).await
            }
            // Pasti tidak terambil: buka lagi jalan bayar QRIS/VA dan kembalikan yang tertahan.
            Outcome::Short | Outcome::Refused => {
                repo::mark_invoice_failed(self.pool(), invoice.id).await?;
                // Mitra tidak ikut rugi karena DOKU: ganti ongkosnya diputuskan admin.
                let mut tx = self.pool().begin().await?;
                transition_safety_compensation_tx(&mut tx, order.id, "HOLD", "REVIEW").await?;
                tx.commit().await?;
                set_wallet_status(self.pool(), order.id, "FAILED", None).await?;
                self.release_for(order.id).await?;
                Ok(())
            }
        }
    }

    async fn collect_invoice(
        &self,
        order: &OrderRow,
        invoice: &PaymentInvoiceRow,
    ) -> AppResult<Outcome> {
        if let Some(live) = wallet_repo::find_live_hold(self.pool(), order.id).await?
            && live.op.is_some()
            && self.settle(live).await?.op.is_some()
        {
            return Ok(Outcome::Unsure);
        }
        if let Some(captured) =
            wallet_repo::find_captured_for_invoice(self.pool(), invoice.id).await?
        {
            return Ok(Outcome::Done(Box::new(captured)));
        }
        match self.ensure_hold(order, invoice.amount_rp, 0).await? {
            Outcome::Done(hold) => {
                self.run_op(&hold, "CAPTURE", invoice.amount_rp, Some(invoice.id))
                    .await
            }
            other => Ok(other),
        }
    }

    // ---------- Tahan, ambil, lepas ----------

    /// Memastikan pesanan punya satu tahanan sebesar `amount_rp`. DOKU tidak bisa menambah atau
    /// memperpanjang tahanan, jadi yang kurang atau hampir habis dilepas lalu ditahan ulang.
    async fn ensure_hold(
        &self,
        order: &OrderRow,
        amount_rp: i64,
        min_left_hours: i64,
    ) -> AppResult<Outcome> {
        let live = match wallet_repo::find_live_hold(self.pool(), order.id).await? {
            Some(hold) if hold.op.is_some() => self.settle(hold).await?,
            Some(hold) => hold,
            None => return self.authorize(order, amount_rp).await,
        };
        if live.op.is_some() {
            return Ok(Outcome::Unsure);
        }
        if live.status != "HELD" {
            return self.authorize(order, amount_rp).await;
        }
        let needed_until = Utc::now() + Duration::hours(min_left_hours);
        let fresh = live.expires_at.is_some_and(|at| at > needed_until);
        if fresh && live.amount_rp >= amount_rp {
            return Ok(Outcome::Done(Box::new(live)));
        }
        if fresh {
            // Tahanan lama tidak dilepas bila saldonya jelas tidak cukup untuk yang baru.
            match self.balance(order.customer_id).await {
                Ok(free) if live.amount_rp + free < amount_rp => return Ok(Outcome::Short),
                Ok(_) => {}
                Err(WalletError::Unsure(_)) => return Ok(Outcome::Unsure),
                Err(WalletError::Rejected { .. }) => return Ok(Outcome::Refused),
            }
        }
        let previous_rp = live.amount_rp;
        if !self.release(live).await? {
            return Ok(Outcome::Unsure);
        }
        let outcome = self.authorize(order, amount_rp).await?;
        // Saldo terpakai di sela-sela: pesanan tidak boleh kehilangan tahanan lamanya.
        if matches!(outcome, Outcome::Short) && previous_rp < amount_rp {
            self.authorize(order, previous_rp).await?;
        }
        Ok(outcome)
    }

    async fn authorize(&self, order: &OrderRow, amount_rp: i64) -> AppResult<Outcome> {
        if let Err(err) = self.customer_token(order.customer_id, None).await {
            return Ok(refusal(&err));
        }
        let hold = wallet_repo::insert_pending_hold(
            self.pool(),
            &NewWalletHold {
                account_id: order.customer_id,
                order_id: order.id,
                order_code: order.code.clone(),
                hold_ref: format!("DWH-{}", Uuid::new_v4()),
                amount_rp,
            },
        )
        .await?;
        match hold {
            Some(hold) => self.execute(hold).await,
            None => Ok(Outcome::Unsure),
        }
    }

    async fn run_op(
        &self,
        hold: &WalletHoldRow,
        op: &str,
        amount_rp: i64,
        invoice_id: Option<Uuid>,
    ) -> AppResult<Outcome> {
        // Token disiapkan sebelum perintah dicatat: gagal di sini berarti belum ada yang terkirim.
        if let Err(err) = self.customer_token(hold.account_id, None).await {
            return Ok(refusal(&err));
        }
        let prefix = if op == "CAPTURE" { "DWC-" } else { "DWV-" };
        // Perintah yang tidak pernah sampai diulang dengan nomor yang sama, supaya DOKU menolak
        // bila ternyata sudah dijalankan.
        let op_ref = hold
            .op_ref
            .clone()
            .filter(|r| r.starts_with(prefix))
            .unwrap_or_else(|| format!("{prefix}{}", Uuid::new_v4()));
        let started =
            wallet_repo::start_hold_op(self.pool(), hold, op, &op_ref, amount_rp, invoice_id)
                .await?;
        match started {
            Some(started) => self.execute(started).await,
            None => Ok(Outcome::Unsure),
        }
    }

    /// Mengirim perintah yang sudah tercatat, lalu mencatat hasilnya.
    async fn execute(&self, hold: WalletHoldRow) -> AppResult<Outcome> {
        let target = done_status(hold.op.as_deref());
        match self.send_with_token(&hold).await {
            Ok(reference_no) => {
                let done = wallet_repo::close_hold_op(
                    self.pool(),
                    &hold,
                    target,
                    reference_no.as_deref(),
                    false,
                )
                .await?;
                Ok(Outcome::Done(Box::new(done)))
            }
            Err(err @ WalletError::Rejected { .. }) => {
                tracing::warn!(hold_ref = %hold.hold_ref, op = ?hold.op, error = %err, "DOKU menolak perintah");
                self.undo(&hold, false).await?;
                Ok(refusal(&err))
            }
            Err(err) => {
                tracing::warn!(hold_ref = %hold.hold_ref, op = ?hold.op, error = %err, "perintah DOKU belum pasti");
                let checked = self.settle(hold).await?;
                if checked.op.is_none() && checked.status == target {
                    Ok(Outcome::Done(Box::new(checked)))
                } else {
                    Ok(Outcome::Unsure)
                }
            }
        }
    }

    /// Token ditolak berarti perintahnya belum jalan, jadi aman diulang sekali.
    async fn send_with_token(&self, hold: &WalletHoldRow) -> WalletResult<Option<String>> {
        let token = match self.customer_token(hold.account_id, None).await {
            Ok(token) => token,
            Err(err) => return Err(not_sent(&err)),
        };
        match self.send(hold, &token).await {
            Err(err) if err.token_invalid() => {
                match self.customer_token(hold.account_id, Some(&token)).await {
                    Ok(fresh) => self.send(hold, &fresh).await,
                    Err(err) => Err(not_sent(&err)),
                }
            }
            other => other,
        }
    }

    async fn send(&self, hold: &WalletHoldRow, token: &str) -> WalletResult<Option<String>> {
        let amount_rp = hold.op_amount_rp.unwrap_or(hold.amount_rp);
        if hold.op.as_deref() == Some("AUTH") {
            let reference = self.provider.hold(&hold.hold_ref, amount_rp, token).await?;
            return Ok(Some(reference).filter(|r| !r.is_empty()));
        }
        let command = WalletHoldCommand {
            external_ref: hold.op_ref.clone().unwrap_or_default(),
            hold_ref: hold.hold_ref.clone(),
            hold_reference_no: hold.reference_no.clone().unwrap_or_default(),
            amount_rp,
            title: format!("Pesanan Mintol {}", hold.order_code),
        };
        if hold.op.as_deref() == Some("CAPTURE") {
            self.provider.capture(command, token).await?;
        } else {
            self.provider.void(command, token).await?;
        }
        Ok(None)
    }

    /// Menanyakan ke DOKU hasil perintah yang belum pasti, lalu mencatatnya.
    async fn settle(&self, hold: WalletHoldRow) -> AppResult<WalletHoldRow> {
        let (Some(op), Some(op_ref)) = (hold.op.as_deref(), hold.op_ref.as_deref()) else {
            return Ok(hold);
        };
        let kind = match op {
            "AUTH" => WalletOp::Auth,
            "CAPTURE" => WalletOp::Capture,
            _ => WalletOp::Void,
        };
        match self.provider.status(op_ref, kind).await {
            WalletOpStatus::Done { reference_no } => {
                // Nomor referensi tahanan hanya datang dari perintah menahan.
                let reference = reference_no.as_deref().filter(|_| kind == WalletOp::Auth);
                wallet_repo::close_hold_op(
                    self.pool(),
                    &hold,
                    done_status(Some(op)),
                    reference,
                    false,
                )
                .await
            }
            WalletOpStatus::Unknown => Ok(hold),
            WalletOpStatus::Failed => self.undo(&hold, false).await,
            WalletOpStatus::NotFound => {
                let lease_start = Utc::now() - Duration::minutes(SEND_LEASE_MINUTES);
                if hold.op_at.is_some_and(|at| at > lease_start) {
                    return Ok(hold);
                }
                self.undo(&hold, true).await
            }
        }
    }

    /// Perintah pasti tidak jalan: tahanan kembali seperti semula.
    async fn undo(&self, hold: &WalletHoldRow, keep_ref: bool) -> AppResult<WalletHoldRow> {
        let status = if hold.op.as_deref() == Some("AUTH") {
            "FAILED"
        } else {
            "HELD"
        };
        wallet_repo::close_hold_op(self.pool(), hold, status, None, keep_ref).await
    }

    async fn release_for(&self, order_id: Uuid) -> AppResult<bool> {
        match wallet_repo::find_live_hold(self.pool(), order_id).await? {
            Some(hold) => self.release(hold).await,
            None => Ok(true),
        }
    }

    /// `true` bila uangnya pasti sudah tidak ditahan.
    async fn release(&self, hold: WalletHoldRow) -> AppResult<bool> {
        let hold = self.settle(hold).await?;
        if hold.op.is_some() {
            return Ok(false);
        }
        if hold.status != "HELD" {
            return Ok(true);
        }
        match self.run_op(&hold, "VOID", hold.amount_rp, None).await? {
            Outcome::Done(_) => Ok(true),
            Outcome::Refused if hold.expires_at.is_some_and(|at| at <= Utc::now()) => {
                wallet_repo::mark_hold_lapsed(self.pool(), hold.id).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

/// Fitur dimatikan: pesanan yang terlanjur memilih DOKU Wallet dikembalikan ke QRIS/VA.
pub async fn return_wallet_orders_to_checkout(pool: &PgPool) -> AppResult<usize> {
    let orders = list_wallet_orders(pool).await?;
    for order in &orders {
        set_wallet_status(pool, order.id, "FAILED", None).await?;
    }
    Ok(orders.len())
}

/// Uang ditahan mulai 3 jam sebelum jendela kunjungan.
fn hold_is_due(order: &OrderRow, now: DateTime<Utc>) -> AppResult<bool> {
    let start = visit_window_start(
        order.visit_date,
        VisitSlot::parse(&order.visit_slot)?,
        &order.district_code,
    )?;
    Ok(start.is_none_or(|at| at - Duration::hours(HOLD_BEFORE_VISIT_HOURS) <= now))
}

fn done_status(op: Option<&str>) -> &'static str {
    match op {
        Some("AUTH") => "HELD",
        Some("CAPTURE") => "CAPTURED",
        _ => "VOIDED",
    }
}

fn refusal(err: &WalletError) -> Outcome {
    match err {
        WalletError::Unsure(_) => Outcome::Unsure,
        WalletError::Rejected { code, .. } if code == NOT_SENT => Outcome::Unsure,
        WalletError::Rejected { .. } if err.insufficient_funds() => Outcome::Short,
        WalletError::Rejected { .. } => Outcome::Refused,
    }
}

const NOT_SENT: &str = "NOT_SENT";

/// Token gagal disiapkan: perintahnya pasti belum jalan, tetapi boleh dicoba lagi nanti.
fn not_sent(err: &WalletError) -> WalletError {
    match err {
        WalletError::Unsure(message) => WalletError::Rejected {
            code: NOT_SENT.to_owned(),
            message: message.clone(),
        },
        rejected => rejected.clone(),
    }
}

fn not_linked() -> AppError {
    AppError::Coded {
        status: StatusCode::CONFLICT,
        code: NOT_LINKED,
        message: "DOKU Wallet belum terhubung atau sambungannya sudah habis. Hubungkan dulu, ya."
            .to_owned(),
    }
}

fn as_wallet_error(err: AppError) -> WalletError {
    match err {
        AppError::Coded { code, message, .. } => WalletError::Rejected {
            code: code.to_owned(),
            message,
        },
        other => WalletError::Unsure(other.to_string()),
    }
}

/// Penolakan DOKU dalam kalimat yang bisa ditindaklanjuti pelanggan.
fn ensure_enough(needed_rp: i64, available_rp: i64) -> AppResult<()> {
    let shortfall = needed_rp - available_rp;
    if shortfall <= 0 {
        return Ok(());
    }
    Err(AppError::Coded {
        status: StatusCode::CONFLICT,
        code: NOT_ENOUGH,
        message: format!(
            "Saldo DOKU Wallet kurang {}. Isi dulu lewat aplikasi DOKU.",
            Rupiah(shortfall)
        ),
    })
}

fn explain(err: WalletError) -> AppError {
    let WalletError::Rejected { code, .. } = &err else {
        return err.into();
    };
    if code == NOT_LINKED {
        return not_linked();
    }
    let is_case =
        |http: &str, case: &str| code.len() == 7 && code.starts_with(http) && code.ends_with(case);
    if is_case("404", "15") {
        return AppError::Validation("Kode OTP salah atau sudah kedaluwarsa.".to_owned());
    }
    if is_case("403", "05") || is_case("403", "18") {
        return AppError::Conflict(
            "DOKU Wallet ini sedang dibekukan atau tidak aktif. Hubungi DOKU.".to_owned(),
        );
    }
    err.into()
}

fn open_page(url: String) -> WalletStepDto {
    WalletStepDto {
        next: "WEB",
        url: Some(url),
    }
}

fn clean(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

fn is_doku_id(raw: &str) -> bool {
    (6..=32).contains(&raw.len()) && raw.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_email(raw: &str) -> bool {
    let Some((user, domain)) = raw.split_once('@') else {
        return false;
    };
    let domain_ok = domain
        .rsplit_once('.')
        .is_some_and(|(host, tld)| !host.is_empty() && !tld.is_empty());
    !user.is_empty() && domain_ok && !domain.contains('@') && !raw.contains(char::is_whitespace)
}

fn sha256_hex(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn customer_input_is_checked() {
        assert!(is_email("wati@contoh.test"));
        for bad in ["", "wati", "wati@", "@a.b", "a b@c.d", "a@b", "a@b@c.d"] {
            assert!(!is_email(bad), "{bad}");
        }
        assert!(is_doku_id("1234567890") && !is_doku_id("12345") && !is_doku_id("12345678?x=1"));
    }
}
