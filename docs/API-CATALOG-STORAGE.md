# Dokumentasi Modul `catalog_pricing`, R2 Storage & Remote Config (`E1-3`)

Modul `catalog_pricing` (`crates/modules/catalog_pricing/`) dan fitur media/config di `trust_ops` (`crates/modules/trust_ops/`) menyediakan fondasi katalog, kalkulator harga *server-authoritative*, guardrail promo *zero-loss*, konfigurasi fitur V1, dan upload foto langsung ke Cloudflare R2.

---

## 1. Endpoint `catalog_pricing` (`/v1`)

| Endpoint | Auth | Fungsi Utama |
|---|---|---|
| `GET /v1/catalog/services` | Publik | Daftar layanan V1 beserta varian tarif (`variants_json`), `intake_schema_json`, `checklist_schema_json`, dan masa garansi (`warranty_days`). |
| `GET /v1/catalog/categories` | Publik | Daftar kategori layanan V1 beserta status `open` (terbuka jika punya layanan aktif). |
| `GET /v1/catalog/wilayah?q=...` | Publik | Pencarian kecamatan `wilayah_districts` (menormalisasi awalan `Kec.` / `Kecamatan` ke `normalized_aliases`). |
| `GET` / `POST /v1/customer/quote` | Publik | Menghitung rincian harga terkunci di server (`subtotal_rp`, `app_fee_rp`, `partner_commission_rp`, `mitra_share_rp`, `promo_discount_rp`, `locked_total_rp`), mendukung *multi-item* 1 kategori dan validasi promo *Zero-Loss*. |
| `POST /v1/promos/claim` | Bearer JWT | Menyimpan klaim promo ke `catalog_pricing.promo_claims`. |
| `POST /v1/customer/service-demands` | Bearer JWT | Mencatat tombol *"Kabari saya"* (`service_demands`) untuk layanan yang belum buka di kecamatan pelanggan. |

### Alamat untuk aplikasi (`/app`)
Bentuknya sama dengan `krayo-api`; sumbernya tabel `services` dan `service_categories`.

| Alamat | Isi |
|---|---|
| `GET /app/catalog/customer-services`, `GET /app/customer/services` | Layanan yang dijual: harga, isi pekerjaan, pertanyaan sebelum pesan, garansi. |
| `GET /app/catalog/services` | Pilihan layanan untuk mitra. |
| `GET /app/catalog/categories` | Semua kategori; `open` bila ada jasa yang dijual **dan** mitra aktifnya. |
| `GET /app/catalog/payout-channels` | Bank dan dompet untuk rekening mitra. |

Membuka atau menutup layanan cukup mengubah `services.is_active`; harga ada di `variants_json`.

### Rumus Kalkulator Harga (`calculator.rs`)
Angkanya mengikuti `krayo-api` (`src/pricing/app-fee.ts`, `src/promos/promo-rules.ts`). Ubah keduanya bersamaan.

- **Pesanan minimal:** harga jasa `Rp50.000` per kunjungan; jumlah per jasa `1..20`.
- **App Fee Pelanggan:** `10%` untuk subtotal s/d `Rp1.000.000`, `5%` untuk kelebihan di atas `Rp1.000.000`, dibulatkan ke `Rp1.000` terdekat, minimal `Rp5.000`. Contoh: jasa `Rp75.000` → biaya layanan `Rp8.000`, pelanggan bayar `Rp83.000`, mitra terima `Rp69.000`.
- **Komisi Mitra:** `8%` dari subtotal jasa awal (`mitra_share_rp = subtotal_rp - partner_commission_rp`).
- **Zero-Loss Promo Guardrail:** potongan hanya memakan biaya layanan, tidak pernah upah mitra. Potongan dikecilkan supaya `app_fee + partner_commission - promo_discount - biaya DOKU (Rp4.995)` tersisa paling sedikit `Rp3.000` (atau `min_net_margin_rp` bila lebih besar), dan tidak melebihi sisa `monthly_budget_rp`. Bila tidak ada ruang sama sekali: `409 Conflict`.

---

## 2. Endpoint `trust_ops` — Upload Cloudflare R2 & Config (`/v1`)

| Endpoint | Auth | Fungsi Utama |
|---|---|---|
| `GET /v1/config` | Publik | Mengembalikan `v1_feature_flags` dan `app_min_version` dari `trust_ops.remote_configs`. |
| `POST /v1/uploads/presign` | Bearer JWT | Menghasilkan pre-signed `PUT` URL AWS SigV4 ke Cloudflare R2 (`TTL 300 detik`), membatasi MIME (`jpeg`/`png`/`webp`) dan ukuran maks `5 MB`, memisahkan bucket `KTP`/`SELFIE`/`SKCK` ke bucket privat KYC. |
| `POST /v1/uploads/{id}/confirm` | Bearer JWT | Mengubah status objek media menjadi `READY` (wajib pemilik `owner_account_id`, Anti-IDOR). |
| `GET /v1/uploads/{id}/url` | Bearer JWT | Menghasilkan pre-signed `GET` URL sementara (`TTL 120 detik`). **Anti-IDOR:** ditolak (`403`) jika pemohon bukan pemilik media atau admin (`SUPERADMIN`, `OPS_MITRA`, `CS`). |

- **Mode Lokal (Rp0):** Jika `R2_ENDPOINT` kosong di `.env`, `mintol-api` memakai `LocalMockObjectStorage`; saat kredensial R2 diisi, otomatis memakai `R2ObjectStorage` (AWS SigV4).

---

## 3. Endpoint Proxy Google Maps, Redis Cache & Normalizer Kecamatan (`E1-4`)

| Endpoint | Auth | Fungsi Utama |
|---|---|---|
| `GET /v1/maps/search?q=...&session_token=...` | Publik | Proxy Google Places Autocomplete (mendukung *session token* hemat biaya) + **Redis Cache (TTL 1 jam)**. |
| `GET /v1/maps/reverse?lat=...&lng=...` | Publik | Reverse Geocoding + **Redis Cache (TTL 24 jam)** + normalisasi nama kecamatan (`"Kec."` / `"Kecamatan"`) ke `code` (Kemendagri) di `wilayah_districts` (fallback spasial PostGIS radius `25 km` jika nama tidak cocok). |
| `GET /v1/maps/route?origin_lat=...&origin_lng=...&dest_lat=...&dest_lng=...` | Publik | Proxy Google Routes (`FieldMask Essentials`: `routes.duration,routes.distanceMeters`) + **Redis Cache (TTL 15 menit)**. |

- Seluruh panggilan eksternal ke Google Maps Platform memakai **hard timeout 5 detik**; apabila `GMAPS_API_KEY` kosong di `.env`, server memakai `LocalMockMapsProvider` (biaya Rp0).

---

## 4. Asisten keluhan (`/app/customer/diagnosis`)

Pertanyaan dengan aturan tetap (`catalog_pricing::diagnosis`), tanpa AI: cerita pelanggan tidak dikirim
ke pihak lain. Paling banyak 6 jawaban, lalu diarahkan ke jasa cek.

| Path | Fungsi |
|---|---|
| `POST diagnosis`, `POST diagnosis/{id}/answer` | Mulai dan jawab |
| `GET diagnosis/last`, `/history`, `/{id}` | Buka lagi; disimpan 90 hari |
| `POST diagnosis/{id}/notify`, `POST demands` | "Kabari saya" untuk kategori yang belum dibuka |
| `GET /v1/admin/demands` | Kategori yang paling dicari (SUPERADMIN, OPS_MITRA, CS) |

---

## 5. Promo, voucher, dan poin

Satu pesanan memakai satu potongan: promo, poin, atau pesan bareng. Potongan hanya memakan biaya
layanan, tidak pernah upah mitra, dan menyisakan Rp3.000 bersih setelah perkiraan biaya DOKU.

| Path `/app/customer/...` | Fungsi |
|---|---|
| `GET promos`, `POST promos/claim` | Promo yang berlaku beserta potongan atau alasan tidak berlaku |
| `GET rewards`, `POST rewards/checkin`, `GET rewards/history` | Poin, level, dan riwayat |
| `POST rewards/exchange` | 10.000 poin menjadi voucher Rp10.000, sekali sebulan |
| `GET/POST rewards/referral` | Kode ajak teman |
| `GET plus` | Selalu `enabled: false`; Mintol Plus belum dijual |

Batas per bulan WIB: Rp2.000.000 untuk semua promo dan Rp30.000 per nomor HP; potongan dikecilkan
sesuai sisanya. Bawaan: "Pesanan pertama" 40% maksimal Rp15.000 untuk jasa mulai Rp100.000 (menyala) dan
"Hemat jam sepi" (mati). Pesanan pertama yang lunas memberi voucher untuk pelanggan dan pengajaknya.

Admin (SUPERADMIN, FINANCE): `GET /v1/admin/promos` melihat pemakaian, `PATCH /v1/admin/promos/{id}`
menyalakan atau mematikan. Promo baru masih dibuat lewat database.
