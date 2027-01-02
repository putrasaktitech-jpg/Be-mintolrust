# Dokumentasi Modul `partner` (`E1-2`)

Modul `partner` (`crates/modules/partner/`) mengelola seluruh siklus teknisi Mintol: impor basis **535 teknisi Krayo**, onboarding mitra baru, verifikasi e-KYC Dukcapil (`api.co.id`), SKCK, jadwal kerja, perubahan rekening bank dengan *cooldown 24 jam*, serta aturan swafoto kehadiran `<12 jam`.

---

## Ringkasan Endpoint (`/v1`)

| Endpoint | Auth | Fungsi Utama |
|---|---|---|
| `POST /v1/admin/mitras/import-krayo` | Admin (`SUPERADMIN`/`OPS_MITRA`) | Mengimpor batch teknisi basis Krayo berstatus `INVITED` secara idempoten melalui `criova_technician_id`. |
| `POST /v1/admin/mitras/{id}/approve` | Admin (`SUPERADMIN`/`OPS_MITRA`) | Mengaktifkan status mitra dari `PENDING_REVIEW` menjadi `ACTIVE`. |
| `POST /v1/mitra/terms/accept` | Bearer JWT | Menyetujui S&K mitra & UU PDP; otomatis menautkan akun yang baru login dengan data `INVITED` berdasar nomor HP. |
| `GET` / `POST /v1/mitra/registration` | Bearer JWT | Melihat status pendaftaran atau mengajukan onboarding + e-KYC Dukcapil. |
| `POST /v1/mitra/skck` | Bearer JWT | Mengunggah key SKCK atau resi pengurusan (`skck_is_receipt = true` → batas `30 hari`). |
| `GET` / `PATCH /v1/mitra/work` | Bearer JWT | Mengatur hari kerja (`1..=7`), jam kerja, tanggal libur, dan kecamatan basis. |
| `POST /v1/mitra/work/payout-account` | Bearer JWT | Mengganti rekening pencairan (wajib verifikasi PIN lewat `identity::verify_account_pin` + mengunci `payout_cooldown_until = NOW() + 24 hours`). |
| `GET /v1/mitra/qualifications` | Bearer JWT | Melihat daftar kualifikasi kategori dan kuota `audit_orders_left`. |
| `POST /v1/mitra/selfie` | Bearer JWT | Mencatat swafoto kehadiran terbaru (`last_selfie_at = NOW()`). |
| `POST /v1/mitra/online` | Bearer JWT | Mengubah status `is_online` beserta koordinat GPS PostGIS; wajib berstatus `ACTIVE`, menyetujui S&K mitra terbaru, resi SKCK belum lewat tenggat, skor mutu minimal 60, dan swafoto segar `< 12 jam` (selain itu `403`). Saat offline posisinya dihapus. |

---

## Perlindungan Biaya & Keamanan (`E1-2`)
1. **Hemat Biaya `api.co.id` (Rp4.000/hit):** Sebelum memanggil `EkycProvider`, server menjalankan *pre-check* format NIK 16 digit gratis (`validate_nik_format`), mengecek `partner.partner_blacklist`, dan memeriksa duplikasi `nik_hash` di `partner.mitra_kyc_checks`.
2. **Enkripsi UU PDP:** NIK mentah tidak pernah disimpan polos — dienkripsi dengan **AES-256-GCM** (`nik_encrypted`) dan dicari melalui `nik_hash` (SHA-256).
3. **Pagar DOMA Payout:** Modul `ledger_payments` wajib memanggil `partner::can_receive_payout(&pool, mitra_id)` sebelum mencairkan dana agar rekening dalam masa `cooldown 24 jam` ditolak otomatis.
