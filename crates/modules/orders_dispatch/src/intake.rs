//! Jawaban pelanggan atas pertanyaan jasa, dicocokkan dengan katalog.

use std::collections::HashMap;

use catalog_pricing::{IntakeField, PricedLine};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult};
use uuid::Uuid;

use crate::repo::OrderRow;

const TEXT_MAX: usize = 200;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntakeAnswer {
    pub id: String,
    pub value: Option<String>,
    pub upload_id: Option<Uuid>,
}

/// Disimpan beserta pertanyaannya, supaya tetap terbaca setelah katalog berubah.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntakeRecord {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub value: Option<String>,
    pub upload_id: Option<Uuid>,
}

/// Jasa tambahan dalam kunjungan yang sama, seperti tersimpan di `items_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderItem {
    #[serde(flatten)]
    pub line: PricedLine,
    #[serde(default)]
    pub intake: Vec<IntakeRecord>,
}

/// Kosong untuk pesanan satu jasa dan pesanan lama yang tidak menyimpan harganya.
#[must_use]
pub fn order_items(order: &OrderRow) -> Vec<OrderItem> {
    serde_json::from_value(order.items_json.clone()).unwrap_or_default()
}

#[must_use]
pub fn items_subtotal(order: &OrderRow) -> i64 {
    order_items(order).iter().map(|i| i.line.subtotal).sum()
}

#[must_use]
pub fn order_intake(order: &OrderRow) -> Vec<IntakeRecord> {
    serde_json::from_value(order.intake_json.clone()).unwrap_or_default()
}

/// Jawaban untuk pertanyaan yang tidak ada (aplikasi memakai katalog lama) diabaikan.
pub fn check_intake(
    fields: &[IntakeField],
    answers: &[IntakeAnswer],
) -> AppResult<Vec<IntakeRecord>> {
    let mut by_id = HashMap::new();
    for answer in answers {
        if by_id.insert(answer.id.as_str(), answer).is_some() {
            return Err(invalid(
                "Ada jawaban yang terkirim dua kali. Coba lagi.".to_owned(),
            ));
        }
    }
    let mut records = Vec::new();
    for field in fields {
        let answer = by_id.get(field.id.as_str());
        let is_photo = field.kind == "photo";
        let upload_id = answer.and_then(|a| a.upload_id).filter(|_| is_photo);
        let value = answer
            .and_then(|a| a.value.as_deref())
            .map(str::trim)
            .filter(|v| !v.is_empty() && !is_photo);
        if value.is_none() && upload_id.is_none() {
            if field.required {
                return Err(invalid(format!("Lengkapi dulu: {}.", field.label)));
            }
            continue;
        }
        if let Some(value) = value {
            if field.kind == "choice" && !field.options.iter().any(|o| o == value) {
                return Err(invalid(format!(
                    "Pilihan untuk \"{}\" tidak dikenal.",
                    field.label
                )));
            }
            if let Some(reason) = field.stop.get(value) {
                return Err(invalid(reason.clone()));
            }
            if field.kind == "text" && value.chars().count() > TEXT_MAX {
                return Err(invalid(format!(
                    "Jawaban \"{}\" terlalu panjang.",
                    field.label
                )));
            }
        }
        records.push(IntakeRecord {
            id: field.id.clone(),
            label: field.label.clone(),
            kind: field.kind.clone(),
            value: value.map(str::to_owned),
            upload_id,
        });
    }
    Ok(records)
}

/// Jawaban pesanan sebelumnya untuk langganan rutin: yang sudah tidak cocok dengan katalog
/// dilewati, dan mitra menanyakannya di tempat.
pub fn keep_valid_answers(fields: &[IntakeField], answers: &[IntakeAnswer]) -> Vec<IntakeRecord> {
    fields
        .iter()
        .flat_map(|field| check_intake(std::slice::from_ref(field), answers).unwrap_or_default())
        .collect()
}

fn invalid(message: String) -> AppError {
    AppError::Validation(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(id: &str, kind: &str) -> IntakeField {
        IntakeField {
            id: id.to_owned(),
            kind: kind.to_owned(),
            label: format!("Soal {id}"),
            options: vec!["Ya".to_owned(), "Tidak".to_owned()],
            placeholder: None,
            required: true,
            stop: HashMap::from([("Tidak".to_owned(), "Jasa ini butuh listrik.".to_owned())]),
        }
    }

    fn answer(id: &str, value: &str) -> IntakeAnswer {
        IntakeAnswer {
            id: id.to_owned(),
            value: Some(value.to_owned()),
            upload_id: None,
        }
    }

    fn message(result: AppResult<Vec<IntakeRecord>>) -> String {
        match result {
            Err(AppError::Validation(message)) => message,
            other => panic!("seharusnya ditolak: {other:?}"),
        }
    }

    #[test]
    fn required_known_and_allowed_answers_only() {
        let fields = [field("listrik", "choice")];
        assert_eq!(
            message(check_intake(&fields, &[])),
            "Lengkapi dulu: Soal listrik."
        );
        assert_eq!(
            message(check_intake(&fields, &[answer("listrik", "Mungkin")])),
            "Pilihan untuk \"Soal listrik\" tidak dikenal."
        );
        assert_eq!(
            message(check_intake(&fields, &[answer("listrik", "Tidak")])),
            "Jasa ini butuh listrik."
        );
        let ok = check_intake(&fields, &[answer("listrik", " Ya "), answer("lama", "x")]).unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].value.as_deref(), Some("Ya"));
    }

    #[test]
    fn a_photo_question_needs_a_photo() {
        let fields = [field("foto", "photo")];
        assert!(check_intake(&fields, &[answer("foto", "Ya")]).is_err());
    }
}
