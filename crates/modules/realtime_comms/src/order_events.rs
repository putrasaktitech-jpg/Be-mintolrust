//! Kabar pesanan ke pelanggan dan mitra. Dijalankan `mintol-worker` dari outbox, jadi kegagalan
//! push tidak pernah menggagalkan pesanannya.

use std::{collections::HashMap, sync::LazyLock};

use async_trait::async_trait;
use catalog_pricing::{ServiceInfo, find_services};
use orders_dispatch::{
    find_order_by_id,
    repo::{CANCELLED_BY_IMPOSTOR_REPORT, OrderRow},
    schedule::visit_text,
};
use partner::{PartnerCard, list_partner_cards};
use serde::Deserialize;
use serde_json::{Value, json};
use shared::{AppError, AppResult, Rupiah};
use trust_ops::{ACCOUNT_NOTICE, AccountNotice, EventNotifier};
use uuid::Uuid;

use crate::service::RealtimeService;

const BODY_MAX: usize = 120;
const HONORIFICS: [&str; 7] = ["bu", "ibu", "pak", "bapak", "mas", "mbak", "kak"];

#[derive(Debug, Clone, Deserialize)]
pub struct Text {
    pub title: String,
    pub body: String,
}

/// Kata-kata per kelompok jasa, supaya pijat tidak dikabari dengan bahasa servis AC.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceVoice {
    pub role: String,
    accepted_title: String,
    accepted_body: String,
    on_the_way: Text,
    arrived: Text,
    in_progress: Text,
    awaiting_payment: Text,
    expired: Text,
    visit_status: HashMap<String, String>,
}

impl ServiceVoice {
    /// Status untuk halaman bagikan kunjungan.
    #[must_use]
    pub fn visit_status(&self, status: &str) -> Option<&str> {
        self.visit_status.get(status).map(String::as_str)
    }
}

#[derive(Deserialize)]
struct Voices {
    groups: HashMap<String, String>,
    voices: HashMap<String, ServiceVoice>,
}

static VOICES: LazyLock<Result<Voices, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("service_voices.json")).map_err(|err| err.to_string())
});

pub fn service_voice(service_code: &str) -> AppResult<&'static ServiceVoice> {
    let all = VOICES
        .as_ref()
        .map_err(|err| AppError::Internal(format!("Teks notifikasi rusak: {err}")))?;
    all.groups
        .get(service_code)
        .and_then(|group| all.voices.get(group))
        .or_else(|| all.voices.get("umum"))
        .ok_or_else(|| AppError::Internal("Teks notifikasi umum hilang.".to_owned()))
}

/// Pesanan dan orang-orang yang perlu dikabari.
struct Story {
    order: OrderRow,
    /// Mitra yang disebut peristiwanya; saat dilepas, pesanannya sendiri sudah tidak bermitra.
    partner: Option<PartnerCard>,
}

impl Story {
    fn partner_name(&self) -> &str {
        self.partner
            .as_ref()
            .and_then(|p| p.name.split_whitespace().next())
            .unwrap_or("Partner")
    }

    fn total(&self) -> Rupiah {
        Rupiah(self.order.locked_total_rp)
    }

    fn with_code(&self, text: &str) -> String {
        format!("{}: {text}", self.order.code)
    }
}

#[async_trait]
impl EventNotifier for RealtimeService {
    async fn notify(&self, topic: &str, payload: &Value) -> AppResult<()> {
        if topic == "PAYOUT_SETTLED" {
            return self.payout_settled(payload).await;
        }
        if topic == ACCOUNT_NOTICE {
            return self.account_notice(payload).await;
        }
        let Some(order_id) = uuid_in(payload, "order_id") else {
            return Ok(());
        };
        let Some(order) = find_order_by_id(&self.pool, order_id).await? else {
            return Ok(());
        };
        if topic == "OFFERS_CREATED" {
            return self.offers_created(&order, payload).await;
        }
        let partner = match uuid_in(payload, "mitra_id").or(order.mitra_id) {
            Some(id) => list_partner_cards(&self.pool, &[id]).await?.pop(),
            None => None,
        };
        let story = Story { order, partner };
        self.tell(topic, payload, &story).await
    }
}

impl RealtimeService {
    async fn tell(&self, topic: &str, payload: &Value, story: &Story) -> AppResult<()> {
        let order = &story.order;
        match topic {
            "ORDER_ASSIGNED" => {
                let voice = service_voice(&order.service_code)?;
                let title = voice.accepted_title.replace("{mitra}", story.partner_name());
                let body = visit_text(order.visit_date, &order.visit_slot)?
                    .unwrap_or_else(|| voice.accepted_body.clone());
                self.to_customer(story, &title, &body).await
            }
            "ORDER_STATUS_CHANGED" => {
                match stage_text(story, payload["status"].as_str().unwrap_or_default())? {
                    Some(text) => self.to_customer(story, &text.title, &text.body).await,
                    None => Ok(()),
                }
            }
            "ORDER_EXPIRED" => {
                let text = &service_voice(&order.service_code)?.expired;
                self.to_customer(story, &text.title, &text.body).await
            }
            "ORDER_NEEDS_SLOT" => {
                let name = self
                    .service_of(order)
                    .await?
                    .map_or_else(String::new, |s| format!("{}: ", s.name));
                self.to_customer(
                    story,
                    "Partner di jam ini penuh. Pilih jam lain, yuk",
                    &format!(
                        "{name}buka pesananmu, jam yang tersedia sudah kami siapkan. Belum ada biaya apa pun."
                    ),
                )
                .await
            }
            "ORDER_RELEASED" if payload["is_visit_moved"] == true => {
                self.to_partner(
                    story,
                    "Jadwal diubah pelanggan",
                    &story.with_code("jam barunya bentrok dengan jadwalmu, jadi pesanan ini dialihkan."),
                )
                .await
            }
            "ORDER_RELEASED" => {
                self.to_customer(
                    story,
                    "Partner berhalangan",
                    "Kami lagi carikan partner pengganti. Harga pesananmu tetap sama.",
                )
                .await
            }
            "ORDER_RESCHEDULED" => {
                match visit_text(order.visit_date, &order.visit_slot)? {
                    Some(visit) => {
                        self.to_partner(story, "Jadwal diubah pelanggan", &story.with_code(&visit))
                            .await
                    }
                    None => Ok(()),
                }
            }
            "ORDER_CANCELLED" => self.cancelled(payload, story).await,
            "EXTRA_PROPOSED" => {
                let amount = Rupiah(payload["amount_rp"].as_i64().unwrap_or_default());
                let what = clip(payload["description"].as_str().unwrap_or_default(), 60);
                self.to_customer(
                    story,
                    &format!("{} minta biaya tambahan", story.partner_name()),
                    &format!("{what} · {amount}. Setujui atau tolak di aplikasi."),
                )
                .await
            }
            "EXTRA_ANSWERED" => {
                let title = if payload["is_approved"] == true {
                    "Biaya tambahan disetujui"
                } else {
                    "Biaya tambahan ditolak"
                };
                let what = payload["description"].as_str().unwrap_or_default();
                self.to_partner(story, title, &story.with_code(what)).await
            }
            "PAYMENT_SETTLED" if payload["purpose"] == "ORDER_PAYMENT" => {
                let wage = Rupiah(order.mitra_share_rp);
                self.to_partner(
                    story,
                    "Pembayaran diterima",
                    &format!("{} lunas · upah {wage}.", order.code),
                )
                .await
            }
            "WALLET_NOT_READY" => {
                self.to_customer(
                    story,
                    "Partner belum bisa berangkat",
                    &format!(
                        "Pastikan DOKU Wallet terhubung dan saldonya minimal {} untuk {}. Kalau belum juga, pesanan dibatalkan tanpa biaya.",
                        story.total(),
                        order.code
                    ),
                )
                .await
            }
            "PAYMENT_NUDGED" => {
                let name = story.partner_name();
                self.to_customer(
                    story,
                    &format!("{name} udah beres, tinggal bayar"),
                    &format!(
                        "Pekerjaan udah beres. Tagihannya {}, yuk bayar sekarang biar {name} langsung terima upahnya.",
                        story.total()
                    ),
                )
                .await
            }
            "CUSTOMER_CONFIRMED_DONE" => {
                self.to_partner(
                    story,
                    "Pelanggan mengonfirmasi pekerjaan selesai",
                    &story.with_code(
                        "segera geser \"Selesai dikerjakan\" dan unggah foto hasil supaya pembayaran diproses.",
                    ),
                )
                .await
            }
            "ORDER_RATED" => {
                let stars = payload["stars"].as_i64().unwrap_or_default();
                let comment = payload["comment"].as_str().unwrap_or_default();
                let body = if comment.is_empty() {
                    format!("Pesanan {}.", order.code)
                } else {
                    format!("\"{comment}\"")
                };
                let name = polite_name(&order.contact_name);
                self.to_partner(story, &format!("{name} memberi {stars} bintang"), &body)
                    .await
            }
            _ => Ok(()),
        }
    }

    async fn cancelled(&self, payload: &Value, story: &Story) -> AppResult<()> {
        let order = &story.order;
        let reason = order.cancel_reason.as_deref().unwrap_or("tanpa alasan");
        let fee = Rupiah(order.cancellation_fee_rp);
        match order.cancelled_by.as_deref() {
            Some("CUSTOMER") => {
                let fee_note = if fee == Rupiah::ZERO {
                    String::new()
                } else {
                    format!(". Biaya batal {fee} untukmu setelah dibayar pelanggan.")
                };
                let body = format!(
                    "{} membatalkan {}. Alasan: {reason}{fee_note}",
                    order.contact_name, order.code
                );
                self.to_partner(story, "Pesanan dibatalkan", &body).await
            }
            Some(CANCELLED_BY_IMPOSTOR_REPORT) => {
                let body = format!(
                    "{}: pelanggan melaporkan yang datang orang lain. Tawaran dan tarik saldo ditahan sampai tim Mintol memeriksa.",
                    order.code
                );
                self.to_partner(story, "Pesanan dihentikan", &body).await
            }
            Some("MITRA_SAFETY") => {
                let taken_rp = payload["held_compensation_rp"].as_i64().unwrap_or_default();
                let fee_note = if taken_rp > 0 {
                    format!(
                        "Biaya kedatangan partner {} dipotong dari dana yang ditahan.",
                        Rupiah(taken_rp)
                    )
                } else {
                    "Kamu tidak dikenai biaya.".to_owned()
                };
                self.to_customer(
                    story,
                    &format!("Pesanan {} dibatalkan demi keamanan", order.code),
                    &clip(&format!("{reason}. {fee_note}"), BODY_MAX),
                )
                .await
            }
            Some("MITRA_NO_SHOW") => {
                let fee_note = if fee == Rupiah::ZERO {
                    "Pembatalan pertama, tanpa biaya.".to_owned()
                } else {
                    format!("Biaya batal {fee} untuk partner.")
                };
                let body = format!(
                    "Partner sudah menunggu di lokasi tapi tidak bisa menemuimu ({}). {fee_note} Merasa keliru? Sanggah lewat Bantuan dalam 24 jam.",
                    order.code
                );
                self.to_customer(story, "Pesanan dibatalkan", &body).await
            }
            _ => {
                let body = story.with_code(reason);
                self.to_customer(story, "Pesanan dibatalkan tim Mintol", &body)
                    .await?;
                self.to_partner(story, "Pekerjaan dibatalkan tim Mintol", &body)
                    .await
            }
        }
    }

    async fn offers_created(&self, order: &OrderRow, payload: &Value) -> AppResult<()> {
        let ids: Vec<Uuid> = payload["mitra_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().and_then(|s| Uuid::parse_str(s).ok()))
            .collect();
        let work = self.service_of(order).await?.map_or_else(
            || order.service_code.clone(),
            |s| s.summary(&order.variant_code, order.units),
        );
        let more = match order.items_json.as_array().map_or(0, Vec::len) {
            0 => String::new(),
            count => format!(" + {count} jasa lain"),
        };
        let title = format!("Ada order baru · {}", district_name(&order.area_label));
        let body = format!(
            "{work}{more} · upah {}. Terima sebelum diambil partner lain.",
            Rupiah(order.mitra_share_rp)
        );
        let data = json!({ "type": "offer" });
        for partner in list_partner_cards(&self.pool, &ids).await? {
            if let Some(account_id) = partner.account_id {
                self.push_account(account_id, "mitra", &title, &body, "tawaran", &data)
                    .await?;
            }
        }
        Ok(())
    }

    async fn account_notice(&self, payload: &Value) -> AppResult<()> {
        let notice: AccountNotice = serde_json::from_value(payload.clone())
            .map_err(|err| AppError::Internal(format!("Kabar akun tidak terbaca: {err}")))?;
        self.notify_account(
            notice.account_id,
            &notice.audience,
            &notice.title,
            &clip(&notice.body, BODY_MAX),
            &notice.kind,
            notice.data,
        )
        .await?;
        Ok(())
    }

    async fn payout_settled(&self, payload: &Value) -> AppResult<()> {
        let Some(account_id) = uuid_in(payload, "account_id") else {
            return Ok(());
        };
        let amount = Rupiah(payload["amount_rp"].as_i64().unwrap_or_default());
        self.notify_account(
            account_id,
            "mitra",
            "Upah sudah ditransfer",
            &format!("{amount} masuk ke rekeningmu."),
            "PAYOUT",
            json!({ "type": "payout" }),
        )
        .await?;
        Ok(())
    }

    async fn service_of(&self, order: &OrderRow) -> AppResult<Option<ServiceInfo>> {
        let codes = std::slice::from_ref(&order.service_code);
        Ok(find_services(&self.pool, codes)
            .await?
            .remove(&order.service_code))
    }

    async fn to_customer(&self, story: &Story, title: &str, body: &str) -> AppResult<()> {
        self.notify_account(
            story.order.customer_id,
            "customer",
            title,
            body,
            "ORDER",
            json!({ "type": "order", "orderId": story.order.id }),
        )
        .await?;
        Ok(())
    }

    async fn to_partner(&self, story: &Story, title: &str, body: &str) -> AppResult<()> {
        let Some(account_id) = story.partner.as_ref().and_then(|p| p.account_id) else {
            return Ok(());
        };
        self.notify_account(
            account_id,
            "mitra",
            title,
            &clip(body, BODY_MAX),
            "ORDER",
            json!({ "type": "job", "orderId": story.order.id }),
        )
        .await?;
        Ok(())
    }
}

fn stage_text(story: &Story, status: &str) -> AppResult<Option<Text>> {
    let voice = service_voice(&story.order.service_code)?;
    let text = match status {
        "ON_THE_WAY" => &voice.on_the_way,
        "ARRIVED" => &voice.arrived,
        "IN_PROGRESS" => &voice.in_progress,
        "AWAITING_PAYMENT" => &voice.awaiting_payment,
        _ => return Ok(None),
    };
    let fill = |raw: &str| {
        raw.replace("{mitra}", story.partner_name())
            .replace("{total}", &story.total().to_string())
    };
    Ok(Some(Text {
        title: fill(&text.title),
        body: fill(&text.body),
    }))
}

fn uuid_in(payload: &Value, key: &str) -> Option<Uuid> {
    payload[key].as_str().and_then(|s| Uuid::parse_str(s).ok())
}

/// Kecamatan saja dari "Tebet, Jakarta Selatan".
#[must_use]
pub fn district_name(area_label: &str) -> &str {
    area_label.split(", ").next().unwrap_or(area_label)
}

/// Nama depan, dengan sapaannya bila ada: "Bu Wati".
#[must_use]
pub fn polite_name(full: &str) -> String {
    let mut words = full.split_whitespace();
    let first = words.next().unwrap_or("Pelanggan");
    match words.next() {
        Some(second) if HONORIFICS.contains(&first.to_lowercase().as_str()) => {
            format!("{first} {second}")
        }
        _ => first.to_owned(),
    }
}

#[must_use]
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max - 1).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_service_group_has_its_own_words() {
        let all = VOICES.as_ref().unwrap();
        for (service, group) in &all.groups {
            assert!(all.voices.contains_key(group), "{service}");
        }
        let massage = service_voice("pijat_badan").unwrap();
        assert_ne!(massage.role, service_voice("cuci").unwrap().role);
        assert_eq!(service_voice("jasa_baru").unwrap().role, "Partner");
    }

    #[test]
    fn names_and_long_texts_are_shortened() {
        assert_eq!(polite_name("Bu Wati Sari"), "Bu Wati");
        assert_eq!(polite_name("Wati Sari"), "Wati");
        assert_eq!(clip("empat", 5), "empat");
        assert_eq!(clip("enam huruf", 6), "enam…");
        assert_eq!(district_name("Tebet, Jakarta Selatan"), "Tebet");
    }
}
