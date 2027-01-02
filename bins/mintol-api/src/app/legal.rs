//! Halaman publik Kebijakan Privasi dan perjanjian; tautannya dipakai aplikasi dan toko aplikasi.
//! Isinya di `legal/*.md` dan harus sama dengan yang benar-benar dilakukan server ini.

use axum::{
    extract::Path,
    response::{Html, IntoResponse},
};
use chrono::NaiveDate;
use identity::legal::LEGAL_VERSION;
use orders_dispatch::schedule::long_date_text;
use partner::shift::MITRA_TERMS_VERSION;
use shared::{AppError, AppResult};

use super::documents::escape;

/// Identitas badan usaha di dokumen hukum dan kwitansi; wajib diisi di production.
pub struct Company {
    pub entity: String,
    address: String,
    pub contact: String,
    privacy_contact: String,
}

impl Company {
    pub fn from_env() -> Self {
        let read = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
        let contact = read("LEGAL_CONTACT").unwrap_or_else(|| "support@criova.id".to_owned());
        Self {
            entity: read("LEGAL_ENTITY").unwrap_or_else(|| "PT. Putra Sakti Ambunu".to_owned()),
            address: read("LEGAL_ADDRESS").unwrap_or_else(|| "[alamat kantor]".to_owned()),
            privacy_contact: read("LEGAL_DPO_EMAIL").unwrap_or_else(|| contact.clone()),
            contact,
        }
    }
}

pub async fn page(Path(document): Path<String>) -> AppResult<impl IntoResponse> {
    let (title, text, version) = match document.as_str() {
        "privasi" => (
            "Kebijakan Privasi",
            include_str!("legal/privasi.md"),
            LEGAL_VERSION,
        ),
        "ketentuan" => (
            "Ketentuan Layanan",
            include_str!("legal/ketentuan.md"),
            LEGAL_VERSION,
        ),
        "mitra" => (
            "Perjanjian Kemitraan Partner Mintol",
            include_str!("legal/mitra.md"),
            MITRA_TERMS_VERSION,
        ),
        "hapus-akun" => (
            "Hapus akun Mintol",
            include_str!("legal/hapus-akun.md"),
            LEGAL_VERSION,
        ),
        _ => return Err(AppError::NotFound("Halaman tidak ditemukan.".to_owned())),
    };
    let since: NaiveDate = version
        .parse()
        .map_err(|err| AppError::Internal(format!("Tanggal dokumen hukum salah: {err}")))?;
    let company = Company::from_env();
    Ok(Html(
        include_str!("legal.html")
            .replace("{{title}}", &escape(title))
            .replace("{{entity}}", &escape(&company.entity))
            .replace("{{since}}", &long_date_text(since))
            .replace("{{body}}", &body(text, &company)),
    ))
}

/// Judul `## ` dan paragraf `- `, sama seperti berkas aslinya.
fn body(text: &str, company: &Company) -> String {
    let filled = text
        .replace("{entity}", &company.entity)
        .replace("{address}", &company.address)
        .replace("{contact}", &company.contact)
        .replace("{dpo}", &company.privacy_contact);
    filled
        .lines()
        .filter_map(|line| {
            let heading = line
                .strip_prefix("## ")
                .map(|h| format!("<h2>{}</h2>", escape(h)));
            heading.or_else(|| {
                line.strip_prefix("- ")
                    .map(|p| format!("<p>{}</p>", escape(p)))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_keep_every_line_and_escape_the_company_name() {
        let company = Company {
            entity: "PT <Uji>".to_owned(),
            address: "Jl. Uji 1".to_owned(),
            contact: "cs@contoh.id".to_owned(),
            privacy_contact: "dpo@contoh.id".to_owned(),
        };
        for text in [
            include_str!("legal/privasi.md"),
            include_str!("legal/ketentuan.md"),
            include_str!("legal/mitra.md"),
            include_str!("legal/hapus-akun.md"),
        ] {
            let html = body(text, &company);
            let lines = text.lines().filter(|l| !l.is_empty()).count();
            assert_eq!(
                html.matches("<p>").count() + html.matches("<h2>").count(),
                lines
            );
            assert!(!html.contains('{') && !html.contains("<Uji>"));
        }
    }
}
