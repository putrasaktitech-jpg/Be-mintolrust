//! Alamat `/app/...` dengan bentuk data yang dibaca aplikasi Mintol. Lapisan ini hanya
//! menerjemahkan dan menggabungkan modul; aturan bisnis tetap di modul masing-masing.

mod account;
mod addresses;
mod aftercare;
#[cfg(test)]
mod aftercare_tests;
mod care;
#[cfg(test)]
mod care_tests;
mod catalog;
mod chat;
mod config;
mod diagnosis;
mod documents;
mod groups;
#[cfg(test)]
mod groups_tests;
mod home;
mod legal;
mod maps;
mod mitra_account;
#[cfg(test)]
mod mitra_account_tests;
#[cfg(test)]
mod mitra_job_tests;
mod mitra_jobs;
mod mitra_money;
#[cfg(test)]
mod mitra_money_tests;
mod mitra_quality;
#[cfg(test)]
mod mitra_skill_tests;
mod mitra_skills;
mod mitra_terms;
mod notifications;
#[cfg(test)]
mod order_tests;
mod order_view;
mod orders;
mod payment;
mod profiles;
mod public;
#[cfg(test)]
mod retention_tests;
mod rewards;
#[cfg(test)]
mod rewards_tests;
mod support;
#[cfg(test)]
mod tests;
mod uploads;
#[cfg(test)]
mod watch_tests;

use std::sync::Arc;

use adapters::OpenMapsClient;
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, FromRef, FromRequest, FromRequestParts, Query, Request,
        rejection::JsonRejection,
    },
    http::request::Parts,
    routing::{get, patch, post, put},
};
use chrono::Utc;
use identity::{AuthUser, IdentityService, JwtKeys};
use ledger_payments::{LedgerService, WalletService};
use orders_dispatch::OrdersService;
use partner::{PartnerService, get_mitra_id_for_account};
use realtime_comms::RealtimeService;
use serde::de::DeserializeOwned;
use shared::{AppError, AppResult, UrlSigner};
use sqlx::PgPool;
use trust_ops::{MAX_APP_UPLOAD_BYTES, TrustOpsService, file_link_ttl};
use uuid::Uuid;

pub use config::PublicConfig;

#[derive(Clone)]
pub struct AppApi {
    pub identity: Arc<IdentityService>,
    pub orders: Arc<OrdersService>,
    pub ledger: Arc<LedgerService>,
    /// `None` selama DOKU Wallet belum dibuka.
    pub wallet: Option<Arc<WalletService>>,
    pub trust_ops: Arc<TrustOpsService>,
    pub realtime: Arc<RealtimeService>,
    pub partner: Arc<PartnerService>,
    pub maps: Arc<OpenMapsClient>,
    pub links: Arc<Links>,
    pub config: Arc<PublicConfig>,
}

/// Penanda tangan tautan yang dibuka tanpa masuk, satu kunci per jenis tautan.
pub struct Links {
    files: UrlSigner,
    receipts: UrlSigner,
    visits: UrlSigner,
}

impl Links {
    pub fn new(secret: &str) -> Self {
        Self {
            files: UrlSigner::new(secret, "mintol-file"),
            receipts: UrlSigner::new(secret, "mintol-receipt"),
            visits: UrlSigner::new(secret, "mintol-visit-share"),
        }
    }
}

impl AppApi {
    fn pool(&self) -> &PgPool {
        &self.identity.pool
    }

    fn wallet(&self) -> AppResult<&WalletService> {
        self.wallet
            .as_deref()
            .ok_or_else(|| AppError::Conflict("DOKU Wallet belum dibuka.".to_owned()))
    }

    /// Alamat relatif terhadap server; berlaku satu jam.
    fn file_url(&self, id: Uuid) -> String {
        let signed = self
            .links
            .files
            .query(&id.to_string(), file_link_ttl(), Utc::now());
        format!("/files/{id}?{signed}")
    }
}

impl FromRef<AppApi> for JwtKeys {
    fn from_ref(state: &AppApi) -> Self {
        state.identity.jwt.clone()
    }
}

/// Akun yang masuk lewat aplikasi pelanggan; sesi mitra ditolak.
struct Customer(Uuid);

impl FromRequestParts<AppApi> for Customer {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppApi,
    ) -> Result<Self, Self::Rejection> {
        account_for(parts, state, "customer").await.map(Self)
    }
}

/// Akun yang masuk lewat aplikasi mitra; belum tentu sudah mendaftar sebagai mitra.
struct Mitra(Uuid);

impl Mitra {
    async fn id(&self, state: &AppApi) -> AppResult<Uuid> {
        get_mitra_id_for_account(state.pool(), self.0).await
    }
}

impl FromRequestParts<AppApi> for Mitra {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppApi,
    ) -> Result<Self, Self::Rejection> {
        account_for(parts, state, "mitra").await.map(Self)
    }
}

async fn account_for(parts: &mut Parts, state: &AppApi, audience: &str) -> AppResult<Uuid> {
    let user = AuthUser::from_request_parts(parts, state).await?;
    if user.audience == audience {
        Ok(user.account_id)
    } else {
        Err(AppError::Forbidden)
    }
}

/// `Json` bawaan membalas isi yang salah dengan teks mentah; aplikasi menampilkan `message`.
struct AppJson<T>(T);

impl<S, T> FromRequest<S> for AppJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Json(value) =
            Json::<T>::from_request(req, state)
                .await
                .map_err(|err: JsonRejection| {
                    tracing::debug!(error = %err, "isi permintaan aplikasi tidak terbaca");
                    AppError::Validation(
                        "Data yang dikirim tidak lengkap atau tidak sesuai.".to_owned(),
                    )
                })?;
        Ok(Self(value))
    }
}

/// `Query` bawaan membalas parameter yang salah dengan teks mentah.
struct AppQuery<T>(T);

impl<S, T> FromRequestParts<S> for AppQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Query(value) = Query::<T>::from_request_parts(parts, state)
            .await
            .map_err(|err| {
                tracing::debug!(error = %err, "parameter aplikasi tidak terbaca");
                AppError::Validation("Permintaan tidak lengkap atau tidak sesuai.".to_owned())
            })?;
        Ok(Self(value))
    }
}

/// Gambar cuplikan video dari aplikasi; isinya tidak dipakai.
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Kode kecamatan Kemendagri, mis. `31.74.01`.
fn require_district(code: &str) -> AppResult<()> {
    let is_code = code.len() == 8
        && code.bytes().enumerate().all(|(i, b)| match i {
            2 | 5 => b == b'.',
            _ => b.is_ascii_digit(),
        });
    if is_code {
        Ok(())
    } else {
        Err(AppError::Validation("Kecamatan tidak valid.".to_owned()))
    }
}

/// Halaman dan berkas yang dibuka lewat tautan bertanda tangan, di luar `/app`.
pub fn link_router(state: AppApi) -> Router {
    Router::new()
        .route("/files/{id}", get(uploads::file))
        .route("/receipts/{id}", get(documents::receipt_page))
        .route("/kunjungan/{id}", get(documents::visit_page))
        .route("/bareng/{code}", get(groups::invite_page))
        .route("/bareng/{code}/claim", post(groups::claim_invite))
        .route("/legal/{document}", get(legal::page))
        .route("/sertifikat/{number}", get(mitra_skills::certificate_page))
        .with_state(state)
}

pub fn router(state: AppApi) -> Router {
    Router::new()
        .route("/config", get(public::config))
        .route("/catalog/provinces", get(public::provinces))
        .route(
            "/catalog/provinces/{code}/regencies",
            get(public::regencies),
        )
        .route(
            "/catalog/regencies/{code}/districts",
            get(public::districts),
        )
        .route("/catalog/ac-types", get(public::ac_types))
        .route("/catalog/app-fee", get(public::app_fee))
        .route("/catalog/categories", get(catalog::categories))
        .route("/catalog/services", get(catalog::services))
        .route(
            "/catalog/customer-services",
            get(catalog::customer_services),
        )
        .route("/catalog/payout-channels", get(catalog::payout_channels))
        .route("/customer/services", get(catalog::signed_in_services))
        .route("/auth/otp/request", post(account::request_otp))
        .route("/auth/otp/verify", post(account::verify_otp))
        .route("/auth/refresh", post(account::refresh))
        .route("/auth/logout", post(account::logout))
        .route(
            "/me",
            get(account::me)
                .patch(account::rename)
                .delete(account::delete_account),
        )
        .route("/pin", get(account::pin_status).post(account::set_pin))
        .route("/pin/reset", post(account::reset_pin))
        .route("/pin/available", post(account::pin_available))
        .route("/pin/login", post(account::pin_login))
        .route(
            "/consents",
            get(account::consents).post(account::give_consents),
        )
        .route(
            "/consents/{kind}",
            axum::routing::delete(account::withdraw_consent),
        )
        .route(
            "/devices",
            post(account::register_device).delete(account::remove_device),
        )
        .route(
            "/customer/addresses",
            get(addresses::list).post(addresses::create),
        )
        .route(
            "/customer/addresses/{id}",
            patch(addresses::update).delete(addresses::remove),
        )
        .route(
            "/customer/addresses/{id}/default",
            post(addresses::make_default),
        )
        .route("/customer/mitras/favorites", get(profiles::list_favorites))
        .route("/customer/mitras/{id}", get(profiles::mitra_profile))
        .route(
            "/customer/mitras/{id}/favorite",
            put(profiles::add_favorite).delete(profiles::remove_favorite),
        )
        .merge(order_routes())
        .merge(care_routes())
        .merge(reward_routes())
        .merge(group_routes())
        .merge(wallet_routes())
        .merge(mitra_routes())
        .merge(shared_routes())
        .fallback(async || AppError::NotFound("Fitur ini belum tersedia.".to_owned()))
        .with_state(state)
}

fn care_routes() -> Router<AppApi> {
    Router::new()
        .route("/customer/home-items", get(care::list_home_items))
        .route("/customer/home-items/{service}", put(care::save_home_item))
        .route("/customer/orders/{id}/plan", post(care::create_plan))
        .route("/customer/plans", get(care::list_plans))
        .route(
            "/customer/plans/{id}",
            patch(care::change_plan).delete(care::cancel_plan),
        )
        .route("/customer/plans/{id}/skip", post(care::skip_plan))
        .route("/customer/diagnosis", post(diagnosis::start))
        .route("/customer/diagnosis/last", get(diagnosis::last))
        .route("/customer/diagnosis/history", get(diagnosis::history))
        .route("/customer/diagnosis/{id}", get(diagnosis::get))
        .route("/customer/diagnosis/{id}/answer", post(diagnosis::answer))
        .route("/customer/diagnosis/{id}/notify", post(diagnosis::notify))
        .route("/customer/demands", post(diagnosis::demand))
}

fn group_routes() -> Router<AppApi> {
    Router::new()
        .route("/customer/groups", post(groups::create))
        .route(
            "/customer/groups/pending-invite",
            get(groups::pending_invite),
        )
        .route("/customer/groups/{code}", get(groups::get))
        .route(
            "/customer/groups/orders/{id}/delegate-code",
            patch(groups::delegate_code),
        )
}

fn reward_routes() -> Router<AppApi> {
    Router::new()
        .route("/customer/promos", get(rewards::list_promos))
        .route("/customer/promos/claim", post(rewards::claim_promo))
        .route("/customer/rewards", get(rewards::summary))
        .route("/customer/rewards/checkin", post(rewards::check_in))
        .route("/customer/rewards/history", get(rewards::history))
        .route("/customer/rewards/exchange", post(rewards::exchange))
        .route(
            "/customer/rewards/referral",
            get(rewards::referral).post(rewards::claim_referral),
        )
        .route("/customer/plus", get(rewards::plus))
        .route("/customer/plus/subscribe", post(rewards::subscribe_plus))
}

fn order_routes() -> Router<AppApi> {
    Router::new()
        .route("/customer/home-feed", get(home::feed))
        .route("/customer/quote", get(orders::quote))
        .route("/customer/visit-options", get(orders::visit_options))
        .route("/customer/slot-hints", get(orders::slot_hints))
        .route("/customer/orders", get(orders::list).post(orders::create))
        .route("/customer/orders/{id}", get(orders::get))
        .route(
            "/customer/orders/{id}/visit-options",
            get(orders::order_visit_options),
        )
        .route("/customer/orders/{id}/cancel", post(orders::cancel))
        .route(
            "/customer/orders/{id}/confirm-done",
            post(orders::confirm_done),
        )
        .route(
            "/customer/orders/{id}/extras/{extra_id}/approve",
            post(orders::approve_extra),
        )
        .route(
            "/customer/orders/{id}/extras/{extra_id}/decline",
            post(orders::decline_extra),
        )
        .route("/customer/orders/{id}/reschedule", post(orders::reschedule))
        .route("/customer/orders/{id}/rating", post(orders::rate))
        .route("/customer/orders/{id}/warranty", post(aftercare::claim))
        .route("/customer/warranty/{id}/confirm", post(aftercare::confirm))
        .route(
            "/customer/warranty/{id}/escalate",
            post(aftercare::escalate),
        )
        .route("/customer/orders/{id}/damage", post(aftercare::report))
        .route(
            "/customer/damage/{id}/resolve",
            post(aftercare::close_report),
        )
        .route(
            "/customer/damage/{id}/escalate",
            post(aftercare::escalate_report),
        )
        .route(
            "/orders/{id}/report-impostor",
            post(aftercare::report_impostor),
        )
        .route(
            "/customer/orders/{id}/result-check",
            post(orders::result_check),
        )
        .route(
            "/customer/orders/{id}/receipt",
            get(documents::receipt_link),
        )
        .route("/customer/orders/{id}/share", get(documents::share_link))
        .route(
            "/customer/orders/{id}/payment",
            get(payment::get).post(payment::create_bill),
        )
        .route("/customer/orders/{id}/pay", post(payment::simulated_pay))
        .route(
            "/customer/orders/{id}/pay-wallet",
            post(payment::pay_with_wallet),
        )
        .route(
            "/customer/orders/{id}/messages",
            get(chat::customer_thread).post(chat::customer_send),
        )
        .route("/customer/chats", get(chat::customer_chats))
}

fn wallet_routes() -> Router<AppApi> {
    Router::new()
        .route("/customer/doku-wallet", get(payment::wallet))
        .route(
            "/customer/doku-wallet/link/start",
            post(payment::start_link),
        )
        .route(
            "/customer/doku-wallet/link/otp",
            post(payment::verify_link_otp),
        )
        .route(
            "/customer/doku-wallet/link/confirm",
            post(payment::confirm_link),
        )
        .route("/customer/doku-wallet/unlink", post(payment::unlink))
}

fn mitra_account_routes() -> Router<AppApi> {
    Router::new()
        .route(
            "/mitra/registration",
            get(mitra_account::registration).post(mitra_account::submit_registration),
        )
        .route("/mitra/skck", post(mitra_account::submit_skck))
        .route("/mitra/terms", get(mitra_terms::get))
        .route("/mitra/terms/accept", post(mitra_terms::accept))
        .route(
            "/mitra/work",
            get(mitra_account::get_work).patch(mitra_account::change_work),
        )
        .route(
            "/mitra/work/payout-account",
            post(mitra_account::change_bank).delete(mitra_account::cancel_bank_change),
        )
        .route("/mitra/posts", get(mitra_account::list_posts))
        .route("/mitra/posts/unread", get(mitra_account::unread_posts))
        .route("/mitra/posts/{id}/read", post(mitra_account::read_post))
        .route("/mitra/prices/hint", get(mitra_account::price_hint))
        .route("/mitra/profile", get(profiles::own_profile))
}

fn mitra_skill_routes() -> Router<AppApi> {
    Router::new()
        .route("/mitra/qualifications", get(mitra_skills::list))
        .route(
            "/mitra/qualifications/standards-ack",
            post(mitra_skills::acknowledge_standards),
        )
        .route("/mitra/qualification/{id}", get(mitra_skills::get))
        .route(
            "/mitra/qualification/{id}/license",
            post(mitra_skills::save_license),
        )
        .route(
            "/mitra/qualification/{id}/video-session",
            post(mitra_skills::start_video),
        )
        .route(
            "/mitra/qualification/{id}/video-session/{session}/check-step",
            post(mitra_skills::check_step).layer(DefaultBodyLimit::max(MAX_FRAME_BYTES)),
        )
        .route(
            "/mitra/qualification/{id}/video-session/{session}/submit",
            post(mitra_skills::send_video),
        )
        .route(
            "/mitra/qualification/{id}/video-session/{session}/result",
            get(mitra_skills::video_result),
        )
        .route(
            "/mitra/qualification/{id}/services",
            post(mitra_skills::toggle_services),
        )
        .route("/mitra/certificates", get(mitra_skills::certificates))
        .route("/mitra/quality", get(mitra_quality::get))
        .route("/mitra/quality/retrain", post(mitra_quality::retrain))
        .route("/mitra/quality/appeal", post(mitra_quality::appeal))
        .route("/mitra/penalties", get(mitra_quality::penalties))
        .route(
            "/mitra/penalties/{id}/appeal",
            post(mitra_quality::appeal_penalty),
        )
}

fn mitra_routes() -> Router<AppApi> {
    Router::new()
        .merge(mitra_account_routes())
        .merge(mitra_skill_routes())
        .route("/mitra/online", post(mitra_jobs::set_online))
        .route("/mitra/selfie", post(mitra_jobs::save_selfie))
        .route("/mitra/location", post(mitra_jobs::save_location))
        .route("/mitra/summary", get(mitra_money::summary))
        .route("/mitra/wallet", get(mitra_money::wallet))
        .route(
            "/mitra/payouts",
            get(mitra_money::payouts).post(mitra_money::request_payout),
        )
        .route(
            "/mitra/payouts/{id}/cancel",
            post(mitra_money::cancel_payout),
        )
        .route("/mitra/offers", get(mitra_jobs::offers))
        .route("/mitra/warranty", get(aftercare::mitra_claims))
        .route("/mitra/warranty/{id}/schedule", post(aftercare::schedule))
        .route("/mitra/warranty/{id}/resolve", post(aftercare::resolve))
        .route(
            "/mitra/warranty/{id}/escalate",
            post(aftercare::mitra_escalate),
        )
        .route("/mitra/damage/{id}/respond", post(aftercare::respond))
        .route("/mitra/offers/{id}/accept", post(mitra_jobs::accept_offer))
        .route(
            "/mitra/offers/{id}/decline",
            post(mitra_jobs::decline_offer),
        )
        .route("/mitra/jobs", get(mitra_jobs::list))
        .route("/mitra/jobs/{id}", get(mitra_jobs::get))
        .route("/mitra/jobs/{id}/advance", post(mitra_jobs::advance))
        .route(
            "/mitra/jobs/{id}/location",
            post(mitra_jobs::share_location),
        )
        .route("/mitra/jobs/{id}/photos", post(mitra_jobs::add_photo))
        .route("/mitra/jobs/{id}/extras", post(mitra_jobs::propose_extra))
        .route(
            "/mitra/jobs/{id}/extras/{extra_id}/withdraw",
            post(mitra_jobs::withdraw_extra),
        )
        .route("/mitra/jobs/{id}/release", post(mitra_jobs::release))
        .route(
            "/mitra/jobs/{id}/customer-absent",
            post(mitra_jobs::customer_absent),
        )
        .route(
            "/mitra/jobs/{id}/safety-cancel",
            post(mitra_jobs::safety_cancel),
        )
        .route(
            "/mitra/jobs/{id}/customer-flag",
            post(mitra_jobs::flag_customer),
        )
        .route(
            "/mitra/jobs/{id}/remind-payment",
            post(mitra_jobs::remind_payment),
        )
        .route("/mitra/jobs/{id}/qris", post(mitra_jobs::open_qris))
        .route(
            "/mitra/jobs/{id}/simulate-qris-paid",
            post(mitra_jobs::simulate_paid),
        )
}

/// Dipakai aplikasi pelanggan maupun mitra.
fn shared_routes() -> Router<AppApi> {
    Router::new()
        .route("/mitra/chats", get(chat::mitra_chats))
        .route(
            "/mitra/jobs/{id}/messages",
            get(chat::mitra_thread).post(chat::mitra_send),
        )
        .route("/support", get(support::list).post(support::create))
        .route("/support/{id}/messages", post(support::follow_up))
        .route("/notifications", get(notifications::list))
        .route("/notifications/read", post(notifications::read_all))
        .route("/notifications/{id}/read", post(notifications::read_one))
        .route(
            "/uploads",
            post(uploads::create).layer(DefaultBodyLimit::max(MAX_APP_UPLOAD_BYTES)),
        )
        .route("/uploads/capture-token", post(uploads::issue_capture_token))
        .route("/maps/route", get(maps::route))
        .route("/maps/search", get(maps::search))
}

/// `DELETE /v1/me` memakai pemeriksaan yang sama dengan aplikasi.
pub fn v1_router(state: AppApi) -> Router {
    Router::new()
        .route("/me", axum::routing::delete(account::delete_account))
        .with_state(state)
}
