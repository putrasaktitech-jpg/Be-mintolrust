use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use identity::AuthUser;
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

use super::{AppApi, AppJson, AppQuery};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBody {
    #[serde(default)]
    purpose: String,
    order_id: Option<Uuid>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureView {
    capture_token: Uuid,
    token_id: Uuid,
    purpose: &'static str,
    expires_at: DateTime<Utc>,
}

pub async fn issue_capture_token(
    State(state): State<AppApi>,
    user: AuthUser,
    AppJson(body): AppJson<CaptureBody>,
) -> AppResult<(StatusCode, Json<CaptureView>)> {
    let token = state
        .trust_ops
        .issue_capture_token(
            user.account_id,
            &user.audience,
            &body.purpose,
            body.order_id,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(CaptureView {
            capture_token: token.id,
            token_id: token.id,
            purpose: token.purpose.as_str(),
            expires_at: token.expires_at,
        }),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadQuery {
    #[serde(default)]
    purpose: String,
    capture_token: Option<String>,
}

#[derive(Serialize)]
pub struct Uploaded {
    id: Uuid,
    url: String,
    stored: bool,
}

/// Isi permintaan adalah berkasnya langsung.
pub async fn create(
    State(state): State<AppApi>,
    user: AuthUser,
    AppQuery(query): AppQuery<UploadQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<(StatusCode, Json<Uploaded>)> {
    let token = query.capture_token.or_else(|| {
        headers
            .get("x-capture-token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    });
    let id = state
        .trust_ops
        .upload_from_app(
            user.account_id,
            &user.audience,
            &query.purpose,
            body.to_vec(),
            token.as_deref(),
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(Uploaded {
            id,
            url: state.file_url(id),
            stored: true,
        }),
    ))
}

/// Tanda tangan tautan umum: berkas, kwitansi, dan bagikan kunjungan.
#[derive(Deserialize)]
pub struct Signature {
    pub exp: i64,
    pub sig: String,
}

/// Terbuka tanpa masuk; yang menjaga adalah tanda tangan di tautannya.
pub async fn file(
    State(state): State<AppApi>,
    Path(id): Path<Uuid>,
    AppQuery(query): AppQuery<Signature>,
) -> AppResult<impl IntoResponse> {
    if !state
        .links
        .files
        .verify(&id.to_string(), query.exp, &query.sig, Utc::now())
    {
        return Err(AppError::NotFound("Berkas tidak ditemukan.".to_owned()));
    }
    let (content_type, data) = state.trust_ops.read_upload(id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, max-age=3600".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        data,
    ))
}
