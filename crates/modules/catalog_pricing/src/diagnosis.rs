//! Asisten keluhan dengan aturan tetap: pertanyaan singkat sampai ketemu jasa yang cocok.
//! Tidak memakai AI, jadi cerita pelanggan tidak keluar dari server ini.

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    menu::{ServiceInfo, list_open_services, list_service_categories},
    rewards::forget_account_tx,
};

const MAX_ANSWERS: usize = 6;
const MAX_TEXT: usize = 500;
const HISTORY_LIMIT: i64 = 30;
const KEPT_DAYS: i32 = 90;
/// Kesimpulan tanpa jasa yang cocok.
const NO_SERVICE: &str = "none";
const OTHER_CATEGORY: &str = "lainnya";

const AC_CHIP: &str = "AC bermasalah";
const OTHER_CHIP: &str = "Lainnya";
const RECENTLY_CLEANED: &str = "Kurang dari 3 bulan";

/// Pilihan pembuka selain AC dan "Lainnya", beserta kategorinya.
const START_CHIPS: [(&str, &str); 3] = [
    ("Pipa bocor atau mampet", "pipa"),
    ("Listrik bermasalah", "listrik"),
    ("Elektronik rusak", "elektronik"),
];

/// Urutannya penting: keluhan dicocokkan dengan gejala pertama yang kena.
const SYMPTOMS: [(&str, &[&str]); 5] = [
    (
        "Tidak dingin",
        &[
            "dingin",
            "panas",
            "sejuk",
            "gerah",
            "angin saja",
            "angin doang",
        ],
    ),
    ("Netes air", &["netes", "bocor", "air", "rembes"]),
    (
        "Bau tidak sedap",
        &["bau", "apek", "gosong", "terbakar", "asap"],
    ),
    (
        "Berisik",
        &[
            "berisik", "bunyi", "suara", "bising", "getar", "dengung", "decit",
        ],
    ),
    (
        "Tidak mau menyala",
        &[
            "mati",
            "nyala",
            "hidup",
            "nggak jalan",
            "tidak jalan",
            "remote",
            "kedip",
        ],
    ),
];

/// Kata diawali `=` harus berdiri sendiri. Yang lebih khusus lebih dulu.
const CATEGORY_WORDS: [(&str, &[&str]); 20] = [
    (
        "ac",
        &[
            "=ac",
            "aircon",
            "air con",
            "pendingin ruangan",
            "freon",
            "evaporator",
            "kompresor",
            "indoor",
            "outdoor",
        ],
    ),
    (
        "pipa",
        &[
            "pipa",
            "keran",
            "kran",
            "wastafel",
            "mampet",
            "=wc",
            "kloset",
            "septic",
            "septik",
            "toren",
            "pompa air",
            "filter ro",
            "filter air",
        ],
    ),
    (
        "listrik",
        &[
            "listrik",
            "mcb",
            "sekring",
            "korslet",
            "stop kontak",
            "stopkontak",
            "sakelar",
            "saklar",
            "lampu",
        ],
    ),
    (
        "elektronik",
        &[
            "kulkas",
            "mesin cuci",
            "=tv",
            "televisi",
            "braket",
            "water heater",
            "kompor",
            "dispenser",
            "freezer",
        ],
    ),
    (
        "bangunan",
        &[
            "atap",
            "plafon",
            "genteng",
            "tembok",
            "keramik",
            "retak",
            "cat dinding",
            "bocor",
        ],
    ),
    (
        "it",
        &["cctv", "wifi", "wi-fi", "mesh", "router", "smart home"],
    ),
    ("kunci", &["kunci pintu", "gagang pintu", "smart lock"]),
    (
        "furnitur",
        &["rakit", "ikea", "lemari", "gorden", "rak dinding"],
    ),
    (
        "kebersihan",
        &[
            "bersih",
            "sofa",
            "kasur",
            "tungau",
            "karpet",
            "laundry",
            "sepatu",
            "stroller",
            "disinfeksi",
            "setrika",
            "dapur",
        ],
    ),
    (
        "hama",
        &["rayap", "kecoa", "semut", "tikus", "fogging", "hama"],
    ),
    ("taman", &["rumput", "taman", "pangkas", "pohon", "talang"]),
    ("angkut", &["pindahan", "pickup", "angkut barang"]),
    (
        "cuci_kendaraan",
        &["cuci mobil", "poles mobil", "detailing", "interior mobil"],
    ),
    ("otomotif", &["oli mobil", "aki", "mobil mogok"]),
    ("pijat", &["pijat", "refleksi", "pegal", "urut"]),
    (
        "kecantikan",
        &[
            "salon",
            "creambath",
            "facial",
            "waxing",
            "manicure",
            "pedicure",
            "makeup",
            "cukur",
            "potong rambut",
        ],
    ),
    (
        "kesehatan",
        &["cek darah", "infus", "perawat", "tensi", "gula darah"],
    ),
    ("hewan", &["grooming", "kucing", "anjing", "anabul"]),
    (
        "pengasuhan",
        &["babysitter", "pengasuh", "lansia", "jaga bayi"],
    ),
    ("masak", &["masak", "meal prep", "catering"]),
];

static TURNS: LazyLock<Result<HashMap<String, Value>, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("diagnosis_turns.json")).map_err(|err| err.to_string())
});

fn turn(key: &str) -> AppResult<Value> {
    TURNS
        .as_ref()
        .map_err(|err| AppError::Internal(format!("Pertanyaan asisten rusak: {err}")))?
        .get(key)
        .cloned()
        .ok_or_else(|| AppError::Internal(format!("Pertanyaan asisten `{key}` hilang.")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Entry {
    Assistant { turn: Value },
    Customer { text: String },
}

fn same(answer: &str, option: &str) -> bool {
    answer.trim().to_lowercase() == option.to_lowercase()
}

fn mentions(text: &str, words: &[&str]) -> bool {
    let text = text.to_lowercase();
    words.iter().any(|word| match word.strip_prefix('=') {
        Some(alone) => text
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w == alone),
        None => text.contains(word),
    })
}

fn symptom_of(text: &str) -> Option<&'static str> {
    SYMPTOMS
        .iter()
        .find(|(name, _)| same(text, name))
        .or_else(|| SYMPTOMS.iter().find(|(_, words)| mentions(text, words)))
        .map(|(name, _)| *name)
}

/// Kategori yang paling mungkin dari keluhan pembuka.
fn category_of(answers: &[&str]) -> Option<&'static str> {
    let complaint = answers.iter().find(|a| !same(a, OTHER_CHIP))?;
    if same(complaint, AC_CHIP) || SYMPTOMS.iter().any(|(name, _)| same(complaint, name)) {
        return Some("ac");
    }
    START_CHIPS
        .iter()
        .find(|(label, _)| same(complaint, label))
        .map(|(_, category)| *category)
        .or_else(|| {
            CATEGORY_WORDS
                .iter()
                .find(|(_, words)| mentions(complaint, words))
                .map(|(category, _)| *category)
        })
}

/// Jasa cek di kategori itu; tanpa jasa cek, pelanggan memilih sendiri.
fn inspection_turn(category: Option<&str>, services: &[ServiceInfo]) -> AppResult<Value> {
    let check = services
        .iter()
        .find(|s| s.is_inspection && category == Some(s.category.as_str()));
    let mut found = turn(if check.is_some() { "inspect" } else { "choose" })?;
    if let Some(check) = check {
        found["service"] = json!(check.code);
    }
    found["category"] = json!(category.unwrap_or(OTHER_CATEGORY));
    Ok(found)
}

fn next_turn(answers: &[&str], services: &[ServiceInfo]) -> AppResult<Value> {
    let found = match answers {
        [] => first_turn(services)?,
        [only] if same(only, OTHER_CHIP) => turn("tell_us")?,
        [other, rest @ ..] if same(other, OTHER_CHIP) => next_turn(rest, services)?,
        _ if category_of(answers) == Some("ac") => ac_turn(answers)?,
        _ => inspection_turn(category_of(answers), services)?,
    };
    if found["kind"] == "question" && answers.len() >= MAX_ANSWERS {
        return inspection_turn(category_of(answers), services);
    }
    Ok(found)
}

/// Pilihan pembuka hanya menyebut kategori yang jasanya dijual.
fn first_turn(services: &[ServiceInfo]) -> AppResult<Value> {
    let is_sold = |category: &str| services.iter().any(|s| s.category == category);
    let mut chips = Vec::new();
    if is_sold("ac") {
        chips.push(AC_CHIP);
    }
    chips.extend(
        START_CHIPS
            .iter()
            .filter(|(_, category)| is_sold(category))
            .map(|(label, _)| *label),
    );
    chips.push(OTHER_CHIP);
    let mut first = turn("first")?;
    first["options"] = json!(chips);
    Ok(first)
}

fn ac_turn(answers: &[&str]) -> AppResult<Value> {
    let (complaint, rest) = match answers {
        [chip, rest @ ..] if same(chip, AC_CHIP) => match rest {
            [] => return turn("ac"),
            [symptom, rest @ ..] => (*symptom, rest),
        },
        [complaint, rest @ ..] => (*complaint, rest),
        [] => return turn("ac"),
    };
    let key = match (symptom_of(complaint), rest) {
        (Some("Tidak dingin"), []) => "cold_cleaned",
        (Some("Tidak dingin"), [_]) => "cold_outdoor",
        (Some("Tidak dingin"), [_, fan, ..]) if same(fan, "Tidak") => "cold_fan_stuck",
        (Some("Tidak dingin"), [cleaned, ..]) if same(cleaned, RECENTLY_CLEANED) => "cold_freon",
        (Some("Tidak dingin"), _) => "cold_dirty",
        (Some("Netes air"), []) => "drip_cleaned",
        (Some("Netes air"), [cleaned, ..]) if same(cleaned, RECENTLY_CLEANED) => "drip_hose",
        (Some("Netes air"), _) => "drip_dirty",
        (Some("Bau tidak sedap"), []) => "smell_kind",
        (Some("Bau tidak sedap"), [kind, ..]) if same(kind, "Gosong / terbakar") => "smell_burnt",
        (Some("Bau tidak sedap"), _) => "smell_musty",
        (Some("Berisik"), []) => "noise_where",
        (Some("Berisik"), [place, ..]) if same(place, "Unit dalam ruangan") => "noise_indoor",
        (Some("Berisik"), _) => "noise_outdoor",
        (Some("Tidak mau menyala"), []) => "off_lamp",
        (Some("Tidak mau menyala"), [lamp, ..]) if same(lamp, "Ya, berkedip") => "off_blink",
        (Some("Tidak mau menyala"), _) => "off_power",
        _ => "ac_visit",
    };
    turn(key)
}

#[derive(Debug, Serialize)]
pub struct Recommended {
    id: String,
    name: String,
    description: String,
}

/// Masalah nyata yang jasanya belum ada atau belum punya mitra; aplikasi menawarkan "Kabari saya".
#[derive(Debug, Serialize)]
pub struct Unserved {
    category: String,
    name: Option<String>,
    notify: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosisView {
    session_id: Uuid,
    engine: &'static str,
    entries: Vec<Entry>,
    done: bool,
    recommended: Option<Recommended>,
    unserved: Option<Unserved>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosisSummary {
    session_id: Uuid,
    title: String,
    updated_at: DateTime<Utc>,
    done: bool,
}

#[derive(Debug, FromRow)]
struct ChatRow {
    id: Uuid,
    entries_json: Value,
    service_code: Option<String>,
    updated_at: DateTime<Utc>,
}

impl ChatRow {
    fn entries(&self) -> AppResult<Vec<Entry>> {
        serde_json::from_value(self.entries_json.clone())
            .map_err(|err| AppError::Internal(format!("Percakapan {} rusak: {err}", self.id)))
    }
}

/// Kategori yang punya jasa dijual dan mitra aktif; dihitung pemanggil karena menyangkut modul mitra.
pub type OpenCategories = HashSet<String>;

pub struct Diagnosis {
    pub pool: PgPool,
    pub open: OpenCategories,
}

impl Diagnosis {
    pub async fn start(
        &self,
        account_id: Uuid,
        complaint: Option<&str>,
    ) -> AppResult<DiagnosisView> {
        let services = list_open_services(&self.pool).await?;
        let mut entries = vec![Entry::Assistant {
            turn: first_turn(&services)?,
        }];
        if let Some(complaint) = complaint {
            let text = clean(complaint, 2)?;
            add_answer(&mut entries, text, &services)?;
        }
        let chat: ChatRow = sqlx::query_as(
            "INSERT INTO catalog_pricing.diagnosis_chats (account_id, entries_json, service_code)
             VALUES ($1, $2, $3) RETURNING id, entries_json, service_code, updated_at",
        )
        .bind(account_id)
        .bind(to_json(&entries)?)
        .bind(service_of(&entries))
        .fetch_one(&self.pool)
        .await?;
        self.record_demand(account_id, chat.id, &entries).await?;
        self.view(&chat).await
    }

    pub async fn answer(
        &self,
        account_id: Uuid,
        chat_id: Uuid,
        text: &str,
    ) -> AppResult<DiagnosisView> {
        let text = clean(text, 1)?;
        let chat = self.find(account_id, chat_id).await?;
        if chat.service_code.is_some() {
            return Err(AppError::Conflict(
                "Diagnosa ini sudah selesai. Mulai lagi untuk keluhan lain.".to_owned(),
            ));
        }
        let services = list_open_services(&self.pool).await?;
        let mut entries = chat.entries()?;
        add_answer(&mut entries, text, &services)?;
        let saved: Option<ChatRow> = sqlx::query_as(
            "UPDATE catalog_pricing.diagnosis_chats
             SET entries_json = $3, service_code = $4, updated_at = NOW()
             WHERE id = $1 AND entries_json = $2
             RETURNING id, entries_json, service_code, updated_at",
        )
        .bind(chat.id)
        .bind(&chat.entries_json)
        .bind(to_json(&entries)?)
        .bind(service_of(&entries))
        .fetch_optional(&self.pool)
        .await?;
        let saved = saved.ok_or_else(|| {
            AppError::Conflict("Jawabanmu baru saja terkirim. Muat ulang, ya.".to_owned())
        })?;
        self.record_demand(account_id, chat.id, &entries).await?;
        self.view(&saved).await
    }

    /// Kesimpulan terakhir, supaya bisa dibuka lagi tanpa mengulang.
    pub async fn last(&self, account_id: Uuid) -> AppResult<Option<DiagnosisView>> {
        let chat: Option<ChatRow> = sqlx::query_as(
            "SELECT id, entries_json, service_code, updated_at
             FROM catalog_pricing.diagnosis_chats
             WHERE account_id = $1 AND service_code IS NOT NULL
             ORDER BY updated_at DESC LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(chat) = chat else {
            return Ok(None);
        };
        let view = self.view(&chat).await?;
        Ok(Some(DiagnosisView {
            finished_at: Some(chat.updated_at),
            ..view
        }))
    }

    pub async fn get(&self, account_id: Uuid, chat_id: Uuid) -> AppResult<DiagnosisView> {
        let chat = self.find(account_id, chat_id).await?;
        self.view(&chat).await
    }

    async fn find(&self, account_id: Uuid, chat_id: Uuid) -> AppResult<ChatRow> {
        sqlx::query_as(
            "SELECT id, entries_json, service_code, updated_at
             FROM catalog_pricing.diagnosis_chats WHERE id = $1 AND account_id = $2",
        )
        .bind(chat_id)
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::NotFound("Percakapan tidak ditemukan.".to_owned()))
    }

    /// Masalah yang belum bisa dilayani dicatat, supaya tim tahu jasa apa yang dicari.
    async fn record_demand(
        &self,
        account_id: Uuid,
        chat_id: Uuid,
        entries: &[Entry],
    ) -> AppResult<()> {
        let Some(category) = category_in(entries).filter(|c| !self.open.contains(*c)) else {
            return Ok(());
        };
        let summary: Option<String> =
            complaint_in(entries).map(|text| text.chars().take(200).collect());
        sqlx::query(
            "INSERT INTO catalog_pricing.service_demands (account_id, category, chat_id, summary)
             VALUES ($1, $2, $3, $4) ON CONFLICT (chat_id) DO NOTHING",
        )
        .bind(account_id)
        .bind(category)
        .bind(chat_id)
        .bind(summary)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn notify_for_category(&self, account_id: Uuid, category: &str) -> AppResult<()> {
        let categories = list_service_categories(&self.pool).await?;
        if !categories.iter().any(|c| c.id == category) {
            return Err(AppError::NotFound("Kategori tidak ditemukan.".to_owned()));
        }
        if self.open.contains(category) {
            return Err(AppError::Validation(
                "Layanan ini sudah bisa dipesan.".to_owned(),
            ));
        }
        sqlx::query(
            "INSERT INTO catalog_pricing.service_demands (account_id, category, wants_notice)
             VALUES ($1, $2, TRUE) ON CONFLICT DO NOTHING",
        )
        .bind(account_id)
        .bind(category)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn view(&self, chat: &ChatRow) -> AppResult<DiagnosisView> {
        let entries = chat.entries()?;
        let services = list_open_services(&self.pool).await?;
        let recommended = services
            .iter()
            .find(|s| Some(&s.code) == chat.service_code.as_ref())
            .filter(|s| self.open.contains(&s.category))
            .map(|s| Recommended {
                id: s.code.clone(),
                name: s.name.clone(),
                description: s.details.description.clone(),
            });
        let unserved = match category_in(&entries).filter(|c| !self.open.contains(*c)) {
            Some(category) => Some(self.unserved(chat.id, category).await?),
            None => None,
        };
        Ok(DiagnosisView {
            session_id: chat.id,
            engine: "rules",
            done: chat.service_code.is_some(),
            entries,
            recommended,
            unserved,
            finished_at: None,
        })
    }

    async fn unserved(&self, chat_id: Uuid, category: &str) -> AppResult<Unserved> {
        let notify: Option<bool> = sqlx::query_scalar(
            "SELECT wants_notice FROM catalog_pricing.service_demands WHERE chat_id = $1",
        )
        .bind(chat_id)
        .fetch_optional(&self.pool)
        .await?;
        let name = list_service_categories(&self.pool)
            .await?
            .into_iter()
            .find(|c| c.id == category)
            .map(|c| c.name);
        Ok(Unserved {
            category: category.to_owned(),
            name,
            notify: notify.unwrap_or(false),
        })
    }
}

/// Percakapan terbaru; judulnya keluhan pembuka. Yang belum diisi keluhan tidak ditampilkan.
pub async fn history(pool: &PgPool, account_id: Uuid) -> AppResult<Vec<DiagnosisSummary>> {
    let chats: Vec<ChatRow> = sqlx::query_as(
        "SELECT id, entries_json, service_code, updated_at FROM catalog_pricing.diagnosis_chats
         WHERE account_id = $1 ORDER BY updated_at DESC LIMIT $2",
    )
    .bind(account_id)
    .bind(HISTORY_LIMIT)
    .fetch_all(pool)
    .await?;
    let mut summaries = Vec::new();
    for chat in chats {
        if let Some(title) = complaint_in(&chat.entries()?) {
            summaries.push(DiagnosisSummary {
                session_id: chat.id,
                title: title.chars().take(80).collect(),
                updated_at: chat.updated_at,
                done: chat.service_code.is_some(),
            });
        }
    }
    Ok(summaries)
}

/// "Kabari saya" dari hasil percakapan yang jasanya belum tersedia.
pub async fn notify_for_chat(pool: &PgPool, account_id: Uuid, chat_id: Uuid) -> AppResult<()> {
    let result = sqlx::query(
        "UPDATE catalog_pricing.service_demands SET wants_notice = TRUE
         WHERE chat_id = $1 AND account_id = $2",
    )
    .bind(chat_id)
    .bind(account_id)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound("Permintaan tidak ditemukan.".to_owned()));
    }
    Ok(())
}

#[derive(Debug, Serialize, FromRow, utoipa::ToSchema)]
pub struct DemandSummary {
    pub category: String,
    pub name: Option<String>,
    pub requests: i64,
    pub people: i64,
    pub wants_notice: i64,
}

/// Jasa yang paling dicari tetapi belum bisa dipesan, terbanyak dulu.
pub async fn summarize_demands(pool: &PgPool) -> AppResult<Vec<DemandSummary>> {
    let rows = sqlx::query_as(
        "SELECT d.category, c.name, COUNT(*) AS requests, COUNT(DISTINCT d.account_id) AS people,
                COUNT(DISTINCT d.account_id) FILTER (WHERE d.wants_notice) AS wants_notice
         FROM (SELECT d.account_id, d.wants_notice, COALESCE(d.category, s.category) AS category
               FROM catalog_pricing.service_demands d
               LEFT JOIN catalog_pricing.services s ON s.code = d.service_code) d
         LEFT JOIN catalog_pricing.service_categories c ON c.id = d.category
         WHERE d.category IS NOT NULL
         GROUP BY d.category, c.name ORDER BY requests DESC",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn purge_old_chats(pool: &PgPool) -> AppResult<u64> {
    let result = sqlx::query(
        "DELETE FROM catalog_pricing.diagnosis_chats
         WHERE updated_at < NOW() - make_interval(days => $1)",
    )
    .bind(KEPT_DAYS)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub async fn forget_account(pool: &PgPool, account_id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    forget_account_tx(&mut tx, account_id).await?;
    for table in ["service_demands", "diagnosis_chats"] {
        sqlx::query(&format!(
            "DELETE FROM catalog_pricing.{table} WHERE account_id = $1"
        ))
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

fn clean(raw: &str, min: usize) -> AppResult<String> {
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if !(min..=MAX_TEXT).contains(&text.chars().count()) {
        return Err(AppError::Validation(format!(
            "Tulis ceritamu {min}–{MAX_TEXT} karakter."
        )));
    }
    Ok(text)
}

fn add_answer(entries: &mut Vec<Entry>, text: String, services: &[ServiceInfo]) -> AppResult<()> {
    entries.push(Entry::Customer { text });
    let answers: Vec<&str> = entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Customer { text } => Some(text.as_str()),
            Entry::Assistant { .. } => None,
        })
        .collect();
    let turn = next_turn(&answers, services)?;
    entries.push(Entry::Assistant { turn });
    Ok(())
}

/// Isi kesimpulan; `None` selama asisten masih bertanya.
fn conclusion<'a>(entries: &'a [Entry], field: &str) -> Option<&'a str> {
    match entries.last() {
        Some(Entry::Assistant { turn }) if turn["kind"] == "diagnosis" => turn[field].as_str(),
        _ => None,
    }
}

fn service_of(entries: &[Entry]) -> Option<&str> {
    conclusion(entries, "service").or_else(|| conclusion(entries, "kind").map(|_| NO_SERVICE))
}

fn category_in(entries: &[Entry]) -> Option<&str> {
    conclusion(entries, "category")
}

fn complaint_in(entries: &[Entry]) -> Option<&str> {
    entries.iter().find_map(|entry| match entry {
        Entry::Customer { text } => Some(text.as_str()),
        Entry::Assistant { .. } => None,
    })
}

fn to_json(entries: &[Entry]) -> AppResult<Value> {
    serde_json::to_value(entries)
        .map_err(|err| AppError::Internal(format!("Percakapan gagal disusun: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service_after(answers: &[&str]) -> Value {
        next_turn(answers, &[]).unwrap()["service"].clone()
    }

    #[test]
    fn ac_complaints_lead_to_cleaning_or_a_check() {
        assert_eq!(next_turn(&[AC_CHIP], &[]).unwrap()["kind"], "question");
        let old = "Lebih dari 6 bulan / lupa";
        for (answers, service) in [
            (vec![AC_CHIP, "Netes air", old], "cuci"),
            (vec!["Netes air", RECENTLY_CLEANED], "cek"),
            (vec!["Tidak dingin", old, "Ya"], "cuci"),
            (vec!["ac tidak dingin", "3–6 bulan lalu", "Tidak"], "cek"),
            (vec!["Tidak dingin", RECENTLY_CLEANED, "Ya"], "cek"),
            (vec!["Mau tanya soal AC saya"], "cek"),
        ] {
            assert_eq!(service_after(&answers), service, "{answers:?}");
        }
        let burnt = next_turn(&["Bau tidak sedap", "Gosong / terbakar"], &[]).unwrap();
        assert_eq!(burnt["urgent"], true);
    }

    #[test]
    fn other_complaints_are_not_forced_into_ac_questions() {
        for (complaint, category) in [
            ("Keran wastafel bocor", "pipa"),
            ("MCB sering turun", "listrik"),
            ("Kulkas tidak dingin", "elektronik"),
            ("Ada yang aneh", OTHER_CATEGORY),
        ] {
            let found = next_turn(&[OTHER_CHIP, complaint], &[]).unwrap();
            assert_eq!(found["category"], category, "{complaint}");
            assert_eq!(found["service"], NO_SERVICE);
        }
    }

    #[test]
    fn every_turn_used_here_exists() {
        for (symptom, _) in SYMPTOMS {
            for second in [
                "",
                RECENTLY_CLEANED,
                "Gosong / terbakar",
                "Unit dalam ruangan",
                "Ya, berkedip",
            ] {
                for third in ["", "Ya", "Tidak"] {
                    let answers: Vec<&str> = [symptom, second, third]
                        .into_iter()
                        .take_while(|a| !a.is_empty())
                        .collect();
                    next_turn(&answers, &[]).unwrap();
                }
            }
        }
        next_turn(&[OTHER_CHIP], &[]).unwrap();
    }
}
