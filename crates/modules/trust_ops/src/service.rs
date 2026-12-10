use std::{collections::BTreeMap, sync::Arc};

use adapters::{AiVisionProvider, DiagnosisTurnInput, ObjectStorage};
use serde::Serialize;
use serde_json::{Value, json};
use shared::{AppError, AppResult};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::repo;

pub const MAX_UPLOAD_SIZE_BYTES: i64 = 5 * 1024 * 1024;
pub const PRESIGN_PUT_EXPIRES_SECS: u64 = 300;
pub const PRESIGN_GET_EXPIRES_SECS: u64 = 120;
pub const MAX_DIAGNOSIS_AI_TURNS: i32 = 2;

#[derive(Debug, Clone)]
pub struct StorageBuckets {
    pub kyc_bucket: String,
    pub media_bucket: String,
}

#[derive(Clone)]
pub struct TrustOpsService {
    pub pool: PgPool,
    pub storage: Arc<dyn ObjectStorage>,
    pub ai: Arc<dyn AiVisionProvider>,
    pub buckets: StorageBuckets,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DiagnosisSessionDto {
    pub session_id: Uuid,
    pub engine: String,
    pub ai_turns: i32,
    pub remaining_turns: i32,
    pub recommended_service: Option<String>,
    pub follow_up_question: Option<String>,
    pub summary: String,
    pub prefill_json: Value,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PresignUploadDto {
    pub media_id: Uuid,
    pub bucket: String,
    pub r2_key: String,
    pub upload_url: String,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SignedDownloadDto {
    pub media_id: Uuid,
    pub signed_url: String,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PublicConfigDto {
    pub configs: BTreeMap<String, Value>,
}

impl TrustOpsService {
    pub async fn presign_upload(
        &self,
        owner_account_id: Uuid,
        purpose: &str,
        content_type: &str,
        size_bytes: i64,
    ) -> AppResult<PresignUploadDto> {
        let normalized_purpose = normalize_purpose(purpose)?;
        let (normalized_ct, ext) = normalize_image_content_type(content_type)?;

        if !(1..=MAX_UPLOAD_SIZE_BYTES).contains(&size_bytes) {
            return Err(AppError::Validation(
                "Ukuran file maksimal 5 MB dan tidak boleh kosong.".to_owned(),
            ));
        }

        let bucket = if matches!(normalized_purpose, "KTP" | "SELFIE" | "SKCK") {
            self.buckets.kyc_bucket.clone()
        } else {
            self.buckets.media_bucket.clone()
        };

        let r2_key = format!(
            "{}/{}/{}.{}",
            normalized_purpose.to_ascii_lowercase(),
            owner_account_id,
            Uuid::new_v4(),
            ext
        );

        let upload_url =
            self.storage
                .presign_put(&bucket, &r2_key, normalized_ct, PRESIGN_PUT_EXPIRES_SECS)?;

        let media_id = repo::insert_media_object(
            &self.pool,
            owner_account_id,
            normalized_purpose,
            &bucket,
            &r2_key,
            normalized_ct,
            size_bytes,
        )
        .await?;

        Ok(PresignUploadDto {
            media_id,
            bucket,
            r2_key,
            upload_url,
            expires_in_secs: PRESIGN_PUT_EXPIRES_SECS,
        })
    }

    pub async fn confirm_upload(&self, account_id: Uuid, media_id: Uuid) -> AppResult<()> {
        let media = repo::find_media_object(&self.pool, media_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Data media tidak ditemukan.".to_owned()))?;

        // Anti-IDOR: hanya pemilik media yang boleh mengonfirmasi upload-nya
        if media.owner_account_id != account_id {
            return Err(AppError::Forbidden);
        }

        repo::mark_media_ready(&self.pool, media_id).await
    }

    pub async fn signed_download_url(
        &self,
        requester_id: Uuid,
        requester_role: &str,
        media_id: Uuid,
    ) -> AppResult<SignedDownloadDto> {
        let media = repo::find_media_object(&self.pool, media_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Data media tidak ditemukan.".to_owned()))?;

        let is_admin = matches!(requester_role, "SUPERADMIN" | "OPS_MITRA" | "CS");
        if media.owner_account_id != requester_id && !is_admin {
            return Err(AppError::Forbidden);
        }

        let signed_url =
            self.storage
                .presign_get(&media.r2_bucket, &media.r2_key, PRESIGN_GET_EXPIRES_SECS)?;

        Ok(SignedDownloadDto {
            media_id,
            signed_url,
            expires_in_secs: PRESIGN_GET_EXPIRES_SECS,
        })
    }

    pub async fn get_public_config(&self) -> AppResult<PublicConfigDto> {
        let rows = repo::list_remote_configs(&self.pool).await?;
        let configs = rows
            .into_iter()
            .map(|r| (r.key, r.value_json))
            .collect::<BTreeMap<_, _>>();
        Ok(PublicConfigDto { configs })
    }

    /// Konsultasi keluhan awal pelanggan dengan Gemini Flash-Lite (maksimal 2 giliran AI),
    /// dilengkapi fallback deterministik berbasis aturan.
    pub async fn diagnose_customer_complaint(
        &self,
        account_id: Uuid,
        session_id: Option<Uuid>,
        complaint: &str,
    ) -> AppResult<DiagnosisSessionDto> {
        let trimmed = complaint.trim();
        if trimmed.is_empty() {
            return Err(AppError::Validation(
                "Keluhan pelanggan wajib diisi untuk diagnosa.".to_owned(),
            ));
        }

        let existing = match session_id {
            Some(sid) => Some(
                repo::find_diagnosis_session(&self.pool, sid, account_id)
                    .await?
                    .ok_or_else(|| {
                        AppError::NotFound("Sesi diagnosa tidak ditemukan.".to_owned())
                    })?,
            ),
            None => None,
        };

        let next_turn = existing.as_ref().map_or(1, |s| s.ai_turns + 1);
        if next_turn > MAX_DIAGNOSIS_AI_TURNS {
            return Err(AppError::Conflict(
                "Batas 2 giliran konsultasi AI tercapai; silakan lanjutkan pemesanan layanan yang disarankan."
                    .to_owned(),
            ));
        }

        let result = self
            .ai
            .diagnose_complaint(DiagnosisTurnInput {
                complaint: trimmed.to_owned(),
                turn_number: next_turn,
            })
            .await?;

        let mut entries = existing
            .as_ref()
            .and_then(|s| s.entries_json.as_array().cloned())
            .unwrap_or_default();
        entries.push(json!({
            "turn": next_turn,
            "complaint": trimmed,
            "recommended_service": result.recommended_service,
            "engine": result.engine,
        }));
        let entries_val = Value::Array(entries);

        let saved = if let Some(prev) = existing {
            repo::update_diagnosis_session(
                &self.pool,
                prev.id,
                &result.engine,
                &entries_val,
                Some(&result.recommended_service),
                next_turn,
                &result.prefill_json,
            )
            .await?
        } else {
            repo::create_diagnosis_session(
                &self.pool,
                account_id,
                &result.engine,
                &entries_val,
                Some(&result.recommended_service),
                next_turn,
                &result.prefill_json,
            )
            .await?
        };

        Ok(DiagnosisSessionDto {
            session_id: saved.id,
            engine: saved.engine,
            ai_turns: saved.ai_turns,
            remaining_turns: (MAX_DIAGNOSIS_AI_TURNS - saved.ai_turns).max(0),
            recommended_service: saved.recommended_service,
            follow_up_question: result.follow_up_question,
            summary: result.summary,
            prefill_json: saved.prefill_json,
        })
    }
}

fn normalize_purpose(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "KTP" => Ok("KTP"),
        "SELFIE" => Ok("SELFIE"),
        "SKCK" => Ok("SKCK"),
        "JOB_BEFORE" => Ok("JOB_BEFORE"),
        "JOB_AFTER" => Ok("JOB_AFTER"),
        "WARRANTY" => Ok("WARRANTY"),
        "DAMAGE" => Ok("DAMAGE"),
        "EXTRAS" => Ok("EXTRAS"),
        _ => Err(AppError::Validation(
            "Tujuan upload media tidak dikenali.".to_owned(),
        )),
    }
}

fn normalize_image_content_type(raw: &str) -> AppResult<(&'static str, &'static str)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => Ok(("image/jpeg", "jpg")),
        "image/png" => Ok(("image/png", "png")),
        "image/webp" => Ok(("image/webp", "webp")),
        _ => Err(AppError::Validation(
            "Format foto harus JPEG, PNG, atau WebP.".to_owned(),
        )),
    }
}
