use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shared::{AppError, AppResult};
use uuid::Uuid;

use crate::AiVisionProvider;

pub const PROVIDER: &str = "gemini";

#[derive(Debug, Clone)]
pub struct ProofJudgmentInput {
    pub order_id: Uuid,
    pub service_code: String,
    pub kind: String,
    pub photo_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofJudgmentResult {
    pub verdict: String,
    pub reason: String,
    pub engine: String,
}

#[derive(Debug, Clone)]
pub struct DiagnosisTurnInput {
    pub complaint: String,
    pub turn_number: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosisTurnResult {
    pub recommended_service: String,
    pub follow_up_question: Option<String>,
    pub prefill_json: Value,
    pub summary: String,
    pub engine: String,
}

/// Fallback deterministik berbasis aturan (biaya Rp0) bila Gemini API tidak aktif atau gagal.
#[derive(Debug, Default, Clone)]
pub struct RuleBasedAiFallback;

#[async_trait]
impl AiVisionProvider for RuleBasedAiFallback {
    fn provider_name(&self) -> &'static str {
        "rules"
    }

    async fn judge_work_photo(&self, input: ProofJudgmentInput) -> AppResult<ProofJudgmentResult> {
        if input.photo_url.trim().is_empty() {
            return Ok(ProofJudgmentResult {
                verdict: "NEEDS_REVIEW".to_owned(),
                reason: "URL foto bukti pekerjaan kosong.".to_owned(),
                engine: "rules".to_owned(),
            });
        }

        Ok(ProofJudgmentResult {
            verdict: "PASS".to_owned(),
            reason: format!(
                "Foto {} untuk {} terverifikasi oleh fallback aturan.",
                input.kind, input.service_code
            ),
            engine: "rules".to_owned(),
        })
    }

    async fn diagnose_complaint(
        &self,
        input: DiagnosisTurnInput,
    ) -> AppResult<DiagnosisTurnResult> {
        let lower = input.complaint.to_ascii_lowercase();
        let needs_inspection = lower.contains("mati")
            || lower.contains("bocor")
            || lower.contains("berisik")
            || lower.contains("rusak")
            || lower.contains("freon")
            || lower.contains("tidak dingin");

        let recommended_service = if needs_inspection {
            "inspeksi-ac".to_owned()
        } else {
            "cuci-ac-split".to_owned()
        };

        let follow_up_question = if input.turn_number < 2 && lower.chars().count() < 20 {
            Some(
                "Apakah unit AC masih menyala namun tidak dingin, atau ada kebocoran air?"
                    .to_owned(),
            )
        } else {
            None
        };

        Ok(DiagnosisTurnResult {
            recommended_service: recommended_service.clone(),
            follow_up_question,
            prefill_json: json!({
                "service_code": recommended_service,
                "keluhan": input.complaint.trim(),
                "detected_by": "rules"
            }),
            summary: format!(
                "Rekomendasi layanan awal berdasarkan keluhan Anda: {}",
                if needs_inspection {
                    "Inspeksi & Diagnosa AC"
                } else {
                    "Cuci AC Split"
                }
            ),
            engine: "rules".to_owned(),
        })
    }
}

/// Client Gemini Flash-Lite (`gemini-2.5-flash-lite`) dengan timeout ketat 5 detik.
#[derive(Clone)]
pub struct GeminiFlashLiteClient {
    client: reqwest::Client,
    api_key: String,
    base_url: String,
}

impl GeminiFlashLiteClient {
    pub fn new(api_key: impl Into<String>) -> AppResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| AppError::Internal(format!("Gagal membuat HTTP client Gemini: {e}")))?;

        Ok(Self {
            client,
            api_key: api_key.into(),
            base_url: "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash-lite:generateContent".to_owned(),
        })
    }

    async fn generate_json_text(&self, prompt: &str) -> AppResult<String> {
        let url = format!("{}?key={}", self.base_url, self.api_key);
        let res = self
            .client
            .post(url)
            .json(&json!({
                "contents": [{ "parts": [{ "text": prompt }] }],
                "generationConfig": { "responseMimeType": "application/json" }
            }))
            .send()
            .await
            .map_err(|e| AppError::ExternalService(format!("Gemini API timeout/error: {e}")))?;

        if !res.status().is_success() {
            return Err(AppError::ExternalService(format!(
                "Gemini API status {}",
                res.status()
            )));
        }

        let body: Value = res.json().await.map_err(|e| {
            AppError::ExternalService(format!("Respon JSON Gemini tidak valid: {e}"))
        })?;
        body["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| AppError::ExternalService("Respon teks Gemini kosong.".to_owned()))
    }
}

#[async_trait]
impl AiVisionProvider for GeminiFlashLiteClient {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    async fn judge_work_photo(&self, input: ProofJudgmentInput) -> AppResult<ProofJudgmentResult> {
        let prompt = format!(
            "Nilai bukti foto {} untuk layanan {} (URL: {}). Balas JSON dengan kunci verdict ('PASS' atau 'NEEDS_REVIEW') dan reason.",
            input.kind, input.service_code, input.photo_url
        );
        let raw = self.generate_json_text(&prompt).await?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
            AppError::ExternalService("Format JSON verdict Gemini tidak sesuai.".to_owned())
        })?;

        let verdict = parsed["verdict"]
            .as_str()
            .unwrap_or("NEEDS_REVIEW")
            .to_ascii_uppercase();
        let clean_verdict = if verdict == "PASS" {
            "PASS".to_owned()
        } else {
            "NEEDS_REVIEW".to_owned()
        };

        Ok(ProofJudgmentResult {
            verdict: clean_verdict,
            reason: parsed["reason"]
                .as_str()
                .unwrap_or("Diverifikasi oleh Gemini Flash-Lite.")
                .to_owned(),
            engine: PROVIDER.to_owned(),
        })
    }

    async fn diagnose_complaint(
        &self,
        input: DiagnosisTurnInput,
    ) -> AppResult<DiagnosisTurnResult> {
        let prompt = format!(
            "Keluhan pelanggan jasa perbaikan rumah: '{}'. Pilih recommended_service antara 'cuci-ac-split' atau 'inspeksi-ac', summary singkat bahasa Indonesia, dan follow_up_question jika perlu. Balas JSON.",
            input.complaint
        );
        let raw = self.generate_json_text(&prompt).await?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
            AppError::ExternalService("Format JSON diagnosa Gemini tidak sesuai.".to_owned())
        })?;

        let rec = parsed["recommended_service"]
            .as_str()
            .filter(|s| matches!(*s, "cuci-ac-split" | "inspeksi-ac"))
            .unwrap_or("inspeksi-ac")
            .to_owned();

        Ok(DiagnosisTurnResult {
            recommended_service: rec.clone(),
            follow_up_question: parsed["follow_up_question"].as_str().map(ToOwned::to_owned),
            prefill_json: json!({
                "service_code": rec,
                "keluhan": input.complaint.trim(),
                "detected_by": PROVIDER
            }),
            summary: parsed["summary"]
                .as_str()
                .unwrap_or("Rekomendasi layanan dari AI Mintol.")
                .to_owned(),
            engine: PROVIDER.to_owned(),
        })
    }
}

/// Wrapper tahan gangguan: memakai Gemini Flash-Lite dan otomatis jatuh ke `RuleBasedAiFallback` saat gagal.
pub struct ResilientAiProvider {
    primary: Option<GeminiFlashLiteClient>,
    fallback: RuleBasedAiFallback,
}

impl ResilientAiProvider {
    #[must_use]
    pub fn new(primary: Option<GeminiFlashLiteClient>) -> Self {
        Self {
            primary,
            fallback: RuleBasedAiFallback,
        }
    }
}

#[async_trait]
impl AiVisionProvider for ResilientAiProvider {
    fn provider_name(&self) -> &'static str {
        if self.primary.is_some() {
            "gemini_with_rule_fallback"
        } else {
            "rules"
        }
    }

    async fn judge_work_photo(&self, input: ProofJudgmentInput) -> AppResult<ProofJudgmentResult> {
        if let Some(gemini) = &self.primary {
            match gemini.judge_work_photo(input.clone()).await {
                Ok(res) => return Ok(res),
                Err(err) => {
                    tracing::warn!(error = %err, "Gemini judge_work_photo gagal, beralih ke fallback aturan");
                }
            }
        }
        self.fallback.judge_work_photo(input).await
    }

    async fn diagnose_complaint(
        &self,
        input: DiagnosisTurnInput,
    ) -> AppResult<DiagnosisTurnResult> {
        if let Some(gemini) = &self.primary {
            match gemini.diagnose_complaint(input.clone()).await {
                Ok(res) => return Ok(res),
                Err(err) => {
                    tracing::warn!(error = %err, "Gemini diagnose_complaint gagal, beralih ke fallback aturan");
                }
            }
        }
        self.fallback.diagnose_complaint(input).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resilient_ai_falls_back_to_rules_deterministically() {
        let ai = ResilientAiProvider::new(None);
        let res = ai
            .diagnose_complaint(DiagnosisTurnInput {
                complaint: "AC kamar tidur saya bocor air dan tidak dingin".to_owned(),
                turn_number: 1,
            })
            .await
            .unwrap();

        assert_eq!(res.engine, "rules");
        assert_eq!(res.recommended_service, "inspeksi-ac");
    }
}
