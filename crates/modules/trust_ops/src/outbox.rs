use std::sync::Arc;

use adapters::{AiVisionProvider, ObjectStorage, ProofJudgmentInput, PushPayload, PushProvider};
use identity::list_push_tokens_for_account;
use shared::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::repo;

#[derive(Clone)]
pub struct WorkerDeps {
    pub pool: PgPool,
    pub ai: Arc<dyn AiVisionProvider>,
    pub push: Arc<dyn PushProvider>,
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
        "ORDER_CREATED"
        | "ORDER_ASSIGNED"
        | "ORDER_STATUS_CHANGED"
        | "EXTRA_PROPOSED"
        | "PAYMENT_SETTLED"
        | "WALLET_NOT_READY"
        | "PAYOUT_SETTLED" => {
            if let Some(account_str) = payload["customer_id"]
                .as_str()
                .or_else(|| payload["account_id"].as_str())
                && let Ok(account_id) = Uuid::parse_str(account_str)
            {
                let tokens = list_push_tokens_for_account(&deps.pool, account_id).await?;
                for token in tokens {
                    let _ = deps
                        .push
                        .send_push(PushPayload {
                            push_token: token,
                            title: push_title(topic).to_owned(),
                            body: "Buka aplikasi Mintol untuk melihat detailnya.".to_owned(),
                            data_json: payload.clone(),
                        })
                        .await;
                }
            }
            Ok(None)
        }
        _ => {
            tracing::info!(topic, "topik outbox diakui tanpa aksi khusus tambahan");
            Ok(None)
        }
    }
}

fn push_title(topic: &str) -> &'static str {
    match topic {
        "ORDER_CREATED" => "Pesanan kamu sudah kami terima",
        "ORDER_ASSIGNED" => "Mitra sudah ditemukan",
        "EXTRA_PROPOSED" => "Mitra mengajukan biaya tambahan",
        "PAYMENT_SETTLED" => "Pembayaran berhasil",
        "WALLET_NOT_READY" => "Uang di DOKU Wallet belum bisa dipakai",
        "PAYOUT_SETTLED" => "Pencairan saldo berhasil",
        _ => "Ada pembaruan pesanan kamu",
    }
}
