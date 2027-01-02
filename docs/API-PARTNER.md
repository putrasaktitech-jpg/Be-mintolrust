# Dokumentasi Modul `partner` (`E1-2`)

Modul `partner` (`crates/modules/partner/`) mengelola seluruh siklus teknisi Mintol: impor basis **535 teknisi Krayo**, onboarding mitra baru, verifikasi e-KYC Dukcapil (`api.co.id`), SKCK, jadwal kerja, perubahan rekening bank dengan *cooldown 24 jam*, serta aturan swafoto kehadiran `<12 jam`.

---

## Ringkasan Endpoint (`/v1`)

| Endpoint | Auth | Fungsi Utama |
|---|---|---|
| `POST /v1/admin/mitras/import-krayo` | Admin (`SUPERADMIN`/`OPS_MITRA`) | Mengimpor batch teknisi basis Krayo berstatus `INVITED` secara idempoten melalui `criova_technician_id`. |
| `POST /v1/admin/mitras/{id}/approve` | Admin (`SUPERADMIN`/`OPS_MITRA`) | Mengaktifkan mitra yang menunggu pemeriksaan. Ditolak (`409`) bila KTP atau SKCK asli belum ada, atau belum lulus satu pun keahlian. |
| `POST /v1/admin/mitras/{id}/reject` | Admin (`SUPERADMIN`/`OPS_MITRA`) | Mengembalikan pendaftaran untuk diperbaiki; alasannya dibaca mitra di aplikasi. |
| `POST /v1/admin/mitra-posts` | Admin (`SUPERADMIN`/`OPS_MITRA`) | Membuat pengumuman atau pelatihan untuk semua mitra. |
| `DELETE /v1/admin/mitra-posts/{id}` | Admin (`SUPERADMIN`/`OPS_MITRA`) | Mengarsipkan kabar. |
| `POST /v1/mitra/terms/accept` | Bearer JWT | Menyetujui S&K mitra & UU PDP; otomatis menautkan akun yang baru login dengan data `INVITED` berdasar nomor HP, yang harus sama dengan nomor akunnya. |
| `GET` / `POST /v1/mitra/registration` | Bearer JWT | Melihat status pendaftaran atau mengajukan onboarding + e-KYC Dukcapil. |
| `POST /v1/mitra/skck` | Bearer JWT | Mengunggah key SKCK atau resi pengurusan (`skck_is_receipt = true` → batas `14 hari`). |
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

---

## Untuk aplikasi mitra (`/app/mitra`)

| Endpoint | Fungsi |
|---|---|
| `GET` / `POST /registration` | Melihat atau mengirim berkas. NIK dan foto yang sudah tersimpan tidak perlu dikirim lagi. |
| `POST /skck` | Mengunggah SKCK asli atau resinya. |
| `GET /terms`, `POST /terms/accept` | S&K beserta ringkasannya. |
| `GET` / `PATCH /work` | Wilayah, layanan, jadwal, libur, perkenalan. Yang tidak dikirim tidak berubah. |
| `POST` / `DELETE /work/payout-account` | Ganti rekening (wajib `x-pin`) atau batalkan selama masa pengamanan 24 jam. |
| `GET /posts?kind=`, `GET /posts/unread`, `POST /posts/{id}/read` | Kabar dari tim. |
| `GET /profile` | Profil seperti yang dilihat pelanggan. |

| `GET /qualifications`, `POST /qualifications/standards-ack` | Daftar keahlian dan kemajuannya; tanda sudah membaca standar. |
| `GET /qualification/{keahlian}` | Syarat, alat, jasa yang terbuka, dijeda, atau ditutup. |
| `POST /qualification/{keahlian}/license`, `…/services` | Unggah izin; nyalakan atau matikan jasa yang sudah terbukti. |
| `POST …/video-session`, `…/{id}/check-step`, `…/{id}/submit`, `GET …/{id}/result` | Minta tiga kata acak (berlaku 5 menit), kirim videonya, lihat hasilnya. |
| `GET /certificates` | Sertifikat. Siapa pun bisa mengeceknya di `GET /sertifikat/{nomor}`. |
| `GET /quality`, `POST /quality/retrain`, `POST /quality/appeal` | Skor mutu, materi ulang, dan keberatan atas sanksi jasa. |
| `GET /penalties`, `POST /penalties/{id}/appeal` | Jeda tawaran dan keberatannya. |

Pelanggan: `GET /app/customer/mitras/{id}`, `GET /app/customer/mitras/favorites`, dan
`PUT`/`DELETE /app/customer/mitras/{id}/favorite` (paling banyak 20). Nomor HP dan rekening mitra
tidak pernah ikut.

Urutan status pendaftaran: `REGISTERING` → `PENDING_SKCK` (SKCK asli belum ada) → `PENDING_REVIEW` →
`ACTIVE`. Aktivasi selalu lewat admin. `krayo-api` bisa mengaktifkan otomatis jasa berisiko rendah; di
sini tidak. Mitra harus berusia 21 tahun ke atas, dihitung dari NIK.

Akun yang baru masuk ditautkan ke mitra undangan hanya lewat nomor HP yang sudah dibuktikan dengan OTP.

## Keahlian dan mutu

Meja kerja admin (`SUPERADMIN`/`OPS_MITRA`), semuanya tercatat di audit:

| Endpoint | Fungsi |
|---|---|
| `GET /v1/admin/skill-videos`, `GET …/{id}`, `POST …/{id}/decision` | Antrean video, tontonan beserta pembandingnya, lalu `approve` (sebutkan jasanya), `retry`, atau `reject` (dikunci 30 hari). |
| `GET /v1/admin/service-sanctions`, `POST /v1/admin/mitras/{id}/services/{kode}/decision` | Keberatan atas sanksi jasa: `lift`, `keep`, atau `remove`. |
| `GET /v1/admin/offer-penalties`, `POST …/{id}/decision` | Keberatan atas jeda tawaran. |

- Syarat tiap jasa ada di `crates/modules/partner/data/skills.json`, sama dengan `krayo-api`. Ubah di
  kedua tempat.
- Video tanpa pernyataan sah dihapus worker setelah `VIDEO_RETENTION_DAYS` (bawaan 90 hari). Video pernyataan disimpan sampai 365 hari setelah akun mitra ditutup.
- **Skor mutu** dihitung ulang dari 30 pekerjaan terakhir dalam 60 hari. Di bawah 60, mitra mengulang
  materi singkat sebelum bisa online.
- **Sanksi jasa** naik satu tingkat setiap ada masalah baru: peringatan, video ulang, jeda 72 jam,
  keputusan admin. Penilaian 1–2 bintang di tiga pesanan pertama langsung menjeda jasanya.
- **Jeda tawaran** (1, 12, 48, lalu 168 jam) dijatuhkan karena diam saat siaga atau sering melepas
  pekerjaan. Menolak tawaran tidak pernah dihukum.
