use std::sync::Arc;

use adapters::{AiVisionProvider, ObjectStorage, ProofJudgmentInput};
use async_trait::async_trait;
use shared::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::repo;

/// Mengabari orang tentang sebuah peristiwa. Isinya milik `realtime_comms`; di sini hanya
/// antreannya, supaya modul ini tidak bergantung pada pesanan.
#[async_trait]
pub trait EventNotifier: Send + Sync {
    /// Topik yang tidak perlu dikabarkan dilewati tanpa kesalahan.
    async fn notify(&self, topic: &str, payload: &serde_json::Value) -> AppResult<()>;
}

#[derive(Clone)]
pub struct WorkerDeps {
    pub pool: PgPool,
    pub ai: Arc<dyn AiVisionProvider>,
    pub notifier: Arc<dyn EventNotifier>,
    pub storage: Arc<dyn ObjectStorage>,
    pub media_bucket: String,
}

#[derive(Debug, Clone)]
pub struct AiPhotoVerdictOutcome {
    pub order_id: Uuid,
    pub kind: String,
    pub verdict: String,
}

#[derive(Debug, Clone)]
pub struct OutboxOutcome {
    pub topic: String,
    pub ai_verdict: Option<AiPhotoVerdictOutcome>,
}

/// Mengklaim dan mengeksekusi 1 event `outbox_events` berdasarkan urutan prioritas:
/// `CRITICAL -> HIGH -> NORMAL -> LOW`. Mengembalikan `Ok(Some(outcome))` bila ada job yang diproses.
pub async fn process_next_outbox_event(deps: &WorkerDeps) -> AppResult<Option<OutboxOutcome>> {
    let Some(ev) = repo::claim_next_outbox_event(&deps.pool).await? else {
        return Ok(None);
    };

    let res = dispatch_outbox_event(deps, &ev.topic, &ev.payload_json).await;
    match res {
        Ok(ai_verdict) => {
            repo::mark_outbox_done(&deps.pool, ev.id).await?;
            tracing::info!(
                event_id = %ev.id,
                topic = %ev.topic,
                priority = %ev.priority,
                "outbox event selesai diproses"
            );
            Ok(Some(OutboxOutcome {
                topic: ev.topic,
                ai_verdict,
            }))
        }
        Err(err) => {
            let msg = err.to_string();
            repo::schedule_outbox_retry(&deps.pool, ev.id, ev.attempts + 1, &msg).await?;
            tracing::warn!(
                event_id = %ev.id,
                topic = %ev.topic,
                priority = %ev.priority,
                error = %msg,
                "outbox event gagal, dijadwalkan ulang"
            );
            Ok(Some(OutboxOutcome {
                topic: ev.topic,
                ai_verdict: None,
            }))
        }
    }
}

async fn dispatch_outbox_event(
    deps: &WorkerDeps,
    topic: &str,
    payload: &serde_json::Value,
) -> AppResult<Option<AiPhotoVerdictOutcome>> {
    match topic {
        "AI_PROOF_CHECK" => {
            let order_id = payload["order_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or_else(|| {
                    AppError::Validation(
                        "Payload AI_PROOF_CHECK wajib menyertakan order_id.".to_owned(),
                    )
                })?;
            let kind = payload["kind"].as_str().unwrap_or("AFTER").to_owned();
            let r2_key = payload["r2_key"].as_str().unwrap_or_default();
            let service_code = payload["service_code"]
                .as_str()
                .unwrap_or("cuci-ac-split")
                .to_owned();
            let photo_url = if r2_key.is_empty() {
                String::new()
            } else {
                deps.storage.presign_get(&deps.media_bucket, r2_key, 120)?
            };

            let judgment = deps
                .ai
                .judge_work_photo(ProofJudgmentInput {
                    order_id,
                    service_code,
                    kind: kind.clone(),
                    photo_url,
                })
                .await?;

            Ok(Some(AiPhotoVerdictOutcome {
                order_id,
                kind,
                verdict: judgment.verdict,
            }))
        }
        _ => {
            deps.notifier.notify(topic, payload).await?;
            Ok(None)
        }
    }
}
