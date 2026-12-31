//! Alamat `/app/...` dengan bentuk data yang dibaca aplikasi Mintol. Lapisan ini hanya
//! menerjemahkan dan menggabungkan modul; aturan bisnis tetap di modul masing-masing.

mod account;
mod addresses;
mod config;
mod public;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRef, FromRequest, Request, rejection::JsonRejection},
    routing::{get, patch, post},
};
use identity::{IdentityService, JwtKeys};
use serde::de::DeserializeOwned;
use shared::AppError;
use sqlx::PgPool;

pub use config::PublicConfig;

#[derive(Clone)]
pub struct AppApi {
    pub identity: Arc<IdentityService>,
    pub config: Arc<PublicConfig>,
}

impl AppApi {
    fn pool(&self) -> &PgPool {
        &self.identity.pool
    }
}

impl FromRef<AppApi> for JwtKeys {
    fn from_ref(state: &AppApi) -> Self {
        state.identity.jwt.clone()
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
        .fallback(async || AppError::NotFound("Fitur ini belum tersedia.".to_owned()))
        .with_state(state)
}

/// `DELETE /v1/me` memakai pemeriksaan yang sama dengan aplikasi.
pub fn v1_router(state: AppApi) -> Router {
    Router::new()
        .route("/me", axum::routing::delete(account::delete_account))
        .with_state(state)
}
