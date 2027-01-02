//! Ringkasan Perjanjian Kemitraan yang disetujui mitra di aplikasi.

use axum::{Json, extract::State};
use catalog_pricing::calculator::PARTNER_COMMISSION_BPS;
use chrono::{DateTime, Utc};
use orders_dispatch::state_machine::EXTRAS_COMMISSION_BPS;
use partner::{
    MitraRow, onboarding,
    shift::{
        MITRA_TERMS_VERSION, PREVIOUS_MITRA_TERMS_VERSION, has_accepted_terms, terms_effective_at,
    },
};
use serde::Serialize;
use shared::AppResult;

use super::{AppApi, Mitra};

const TERMS_CHANGES: &str =
    "Kamu wajib datang sendiri dan tidak boleh digantikan orang lain. Boleh membawa pembantu.";

#[derive(Serialize)]
pub struct Clause {
    id: &'static str,
    title: &'static str,
    body: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpcomingTerms {
    version: &'static str,
    effective_at: DateTime<Utc>,
    changes: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermsView {
    version: &'static str,
    accepted: bool,
    accepted_at: Option<DateTime<Utc>>,
    upcoming: Option<UpcomingTerms>,
    clauses: Vec<Clause>,
}

fn clauses() -> Vec<Clause> {
    let wages = format!(
        "Upah saya = harga jasa dikurangi potongan Mintol {}%, ditambah biaya tambahan yang disetujui pelanggan dikurangi potongan {}%. Tip dan biaya batal masuk utuh. Saldo bisa ditarik ke rekening atas nama saya; perubahan potongan diberitahukan 7 hari sebelumnya.",
        PARTNER_COMMISSION_BPS / 100,
        EXTRAS_COMMISSION_BPS / 100
    );
    [
        (
            "kemitraan",
            "Mitra Mandiri & Data Benar",
            "Saya penyedia jasa mandiri, bukan karyawan Mintol: bebas online/offline, bebas menolak tawaran, boleh bekerja di tempat lain. Membiarkan tawaran tanpa jawaban saat online atau melepas pesanan yang sudah diterima berulang kali membuat tawaran saya dijeda. Tiga pesanan pertama tiap jasa dipantau, dan jasa saya dapat dijeda bila penilaiannya buruk; saya dapat mengajukan keberatan. Data e-KTP/SKCK/sertifikat yang saya berikan milik saya dan benar. Saya datang sendiri dan tidak digantikan orang lain; bila membawa pembantu, saya tetap hadir dan bertanggung jawab.",
        ),
        ("upah", "Upah & Potongan Mintol", wages.as_str()),
        (
            "keselamatan",
            "Izin, Alat & Keselamatan",
            "Saya memegang izin/sertifikat yang disyaratkan jasa saya, membawa alat wajib, menerapkan SOP keselamatan, dan berhenti serta melapor bila kondisi berbahaya atau di luar keahlian saya.",
        ),
        (
            "kejujuran",
            "Kejujuran Ceklis, Harga & Pembayaran",
            "Saya hanya mengisi ceklis & foto pekerjaan nyata, mengikuti tarif aplikasi, mengajukan biaya tambahan lewat aplikasi sebelum dikerjakan, dan menolak tunai/transfer pribadi untuk pesanan Mintol.",
        ),
        (
            "privasi",
            "Privasi Pelanggan & Pesanan Tetap di Aplikasi",
            "Saya memakai data pelanggan hanya untuk pesanannya. Pesanan Mintol tidak saya pindahkan ke luar aplikasi. Pekerjaan di luar aplikasi tidak dilindungi Mintol.",
        ),
        (
            "pernyataan",
            "Pernyataan Video",
            "Pernyataan yang saya baca di video adalah bagian dari perjanjian ini dan boleh dipakai sebagai bukti. Bila berbeda, perjanjian tertulis yang berlaku.",
        ),
        (
            "garansi",
            "Garansi & Kerusakan",
            "Saya menjadwalkan kunjungan garansi maks. 48 jam dan menanggapi laporan kerusakan dalam 48 jam. Ganti rugi ke pelanggan dibayar Mintol dan upah saya tidak dipotong, kecuali kerugian yang saya sengaja; itu diselesaikan lewat jalur hukum.",
        ),
    ]
    .map(|(id, title, body)| Clause {
        id,
        title,
        body: body.to_owned(),
    })
    .into()
}

fn terms_view(mitra: &MitraRow, now: DateTime<Utc>) -> AppResult<TermsView> {
    let accepted = has_accepted_terms(mitra.terms_version.as_deref(), now)?;
    let is_on_previous = mitra.terms_version.as_deref() == Some(PREVIOUS_MITRA_TERMS_VERSION);
    let effective_at = terms_effective_at(MITRA_TERMS_VERSION)?;
    Ok(TermsView {
        version: MITRA_TERMS_VERSION,
        accepted,
        accepted_at: mitra.terms_accepted_at.filter(|_| accepted),
        upcoming: (accepted && is_on_previous).then_some(UpcomingTerms {
            version: MITRA_TERMS_VERSION,
            effective_at,
            changes: TERMS_CHANGES,
        }),
        clauses: clauses(),
    })
}

pub async fn get(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<TermsView>> {
    let mitra = onboarding::ensure_mitra(state.pool(), account_id).await?;
    terms_view(&mitra, Utc::now()).map(Json)
}

pub async fn accept(
    State(state): State<AppApi>,
    Mitra(account_id): Mitra,
) -> AppResult<Json<TermsView>> {
    let pool = state.pool();
    let mitra = onboarding::ensure_mitra(pool, account_id).await?;
    onboarding::accept_terms(pool, mitra.id).await?;
    let mitra = onboarding::ensure_mitra(pool, account_id).await?;
    terms_view(&mitra, Utc::now()).map(Json)
}
