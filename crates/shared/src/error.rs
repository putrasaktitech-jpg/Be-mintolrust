use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use thiserror::Error;
use utoipa::ToSchema;

pub type AppResult<T> = Result<T, AppError>;

/// Format JSON seragam yang dikirim ke client saat terjadi error.
#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorResponse {
    pub code: &'static str,
    pub message: String,
}

/// Error terpusat untuk seluruh modul Mintol.
/// Detail teknis hanya dicatat di log server, tidak pernah dibocorkan ke client.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("Permintaan tidak valid: {0}")]
    Validation(String),

    #[error("Autentikasi diperlukan atau sesi sudah kedaluwarsa.")]
    Unauthorized,

    #[error("Akses ditolak.")]
    Forbidden,

    #[error("Data tidak ditemukan.")]
    NotFound(String),

    #[error("Terjadi konflik status data: {0}")]
    Conflict(String),

    /// Penolakan yang harus dikenali aplikasi lewat `code`, bukan lewat teksnya.
    #[error("Ditolak {code}: {message}")]
    Coded {
        status: StatusCode,
        code: &'static str,
        message: String,
    },

    #[error("Terlalu banyak percobaan. Silakan coba beberapa saat lagi.")]
    RateLimited,

    #[error("Overflow pada perhitungan nominal.")]
    ArithmeticOverflow,

    #[error("Kesalahan database internal: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Layanan eksternal sedang bermasalah: {0}")]
    ExternalService(String),

    #[error("Kesalahan internal server: {0}")]
    Internal(String),
}

impl AppError {
    /// Penolakan 403 yang menjelaskan apa yang harus dilakukan pengguna.
    pub fn blocked(message: impl Into<String>) -> Self {
        Self::Coded {
            status: StatusCode::FORBIDDEN,
            code: "FORBIDDEN",
            message: message.into(),
        }
    }

    #[must_use]
    pub const fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Validation(_) => (StatusCode::BAD_REQUEST, "VALIDATION_ERROR"),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "UNAUTHORIZED"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "FORBIDDEN"),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND"),
            Self::Conflict(_) => (StatusCode::CONFLICT, "CONFLICT"),
            Self::Coded { status, code, .. } => (*status, code),
            Self::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED"),
            Self::ExternalService(_) => (StatusCode::BAD_GATEWAY, "EXTERNAL_SERVICE_ERROR"),
            Self::ArithmeticOverflow | Self::Database(_) | Self::Internal(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_SERVER_ERROR")
            }
        }
    }

    #[must_use]
    pub fn client_message(&self) -> String {
        match self {
            Self::Validation(msg)
            | Self::NotFound(msg)
            | Self::Conflict(msg)
            | Self::Coded { message: msg, .. } => msg.clone(),
            Self::Unauthorized => "Sesi kamu sudah berakhir. Silakan masuk kembali, ya.".to_owned(),
            Self::Forbidden => "Kamu tidak memiliki izin untuk mengakses data ini.".to_owned(),
            Self::RateLimited => {
                "Terlalu banyak percobaan dalam waktu singkat. Tunggu sebentar lalu coba lagi, ya."
                    .to_owned()
            }
            Self::ExternalService(_) => {
                "Layanan mitra pendukung sedang sibuk. Coba beberapa saat lagi, ya.".to_owned()
            }
            Self::ArithmeticOverflow | Self::Database(_) | Self::Internal(_) => {
                "Terjadi kendala pada server kami. Tim Mintol sedang menanganinya.".to_owned()
            }
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        if status.is_server_error() {
            tracing::error!(error = %self, code, "server error");
        } else {
            tracing::warn!(error = %self, code, "client error");
        }

        let body = ErrorResponse {
            code,
            message: self.client_message(),
        };
        (status, Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_errors_never_leak_raw_details_to_client() {
        let err = AppError::Internal("SELECT * FROM accounts password_hash leak".to_owned());
        let (status, code) = err.status_and_code();
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(code, "INTERNAL_SERVER_ERROR");
        assert!(!err.client_message().contains("SELECT"));
        assert!(!err.client_message().contains("password_hash"));
    }
}
