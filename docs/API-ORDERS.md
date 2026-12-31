# API Order & Dispatch (`orders_dispatch` — `E2-1`)

Modul `orders_dispatch` mengelola siklus penuh pesanan layanan Mintol: pembuatan order dengan kalkulasi harga terkunci (`locked_total_rp`), *geo-matching* kandidat mitra berbasis PostGIS (radius 15 km + filter gender), *atomic accept lock* anti-race-condition, progres pekerjaan mitra dengan verifikasi PIN 4 digit (`start_code_4digit`) serta wajib foto `BEFORE` & `AFTER`, biaya tambahan (`extras`), pembatalan/reschedule, rating, dan klaim garansi.

## State Machine Order

```text
SEARCHING ──(accept_offer_atomic)──▶ ASSIGNED ──▶ ON_THE_WAY ──▶ ARRIVED ──▶ IN_PROGRESS ──▶ AWAITING_PAYMENT ──▶ COMPLETED
   │                                    │             │            │
   └──(cancel / timeout sweeper)───────┴─────────────┴────────────┴──▶ CANCELLED / EXPIRED
```

- **Atomic Accept Lock (`accept_offer_atomic`)**:
  Mengunci baris parent `orders_dispatch.orders` (`WHERE id = $1 AND status = 'SEARCHING'`) terlebih dahulu sebelum memperbarui `order_offers` (`ACCEPTED` + `SUPERSEDED` untuk penawaran mitra lain) guna mencegah deadlock. Menjamin tepat **1 mitra** menang saat 10+ thread paralel menekan terima bersamaan.
- **Anti-IDOR**: Setiap endpoint `/customer/orders/*` memverifikasi `orders.customer_id == auth.account_id`, sedangkan `/mitra/offers/*` & `/mitra/jobs/*` memverifikasi kepemilikan `mitra_id` milik `auth.account_id`.
- **Gate Progres & Foto**:
  - `ARRIVED -> IN_PROGRESS`: wajib cocok `start_code_4digit` dan minimal 1 foto `BEFORE`.
  - `IN_PROGRESS -> AWAITING_PAYMENT`: wajib minimal 1 foto `AFTER`.
- **Extras & Pengecekan Awal**:
  - Pekerjaan tidak bisa diselesaikan selama masih ada `extras` berstatus `PENDING`.
  - Nominal `extras` `Rp10.000` sampai `Rp20.000.000`, maksimal 10 pengajuan per pesanan; potongan `5%` dihitung dari jumlah semua `extras` yang disetujui; nominal `>= Rp100.000` wajib melampirkan `photo_r2_key`.
  - Jasa tipe inspeksi/diagnosa membebaskan biaya pengecekan awal saat customer menyetujui `extras` perbaikan lanjutan; komisi `8%` atas biaya cek tetap dipotong dari upah mitra.
- **Reschedule & Tunggakan**:
  - Maksimal **1x reschedule** sebelum mitra berstatus `ON_THE_WAY`.
  - Customer tidak bisa membuat order baru bila ada order `AWAITING_PAYMENT`, denda belum lunas, atau sudah punya 3 order berjalan.
  - `safety-cancel`: kompensasi `Rp30.000` ditanggung Mintol; yang pertama dalam 30 hari otomatis, berikutnya ditinjau admin.
  - Kode mulai yang salah 5 kali mengunci percobaan selama 10 menit.
  - Order yang dilepas atau tidak diterima mitra otomatis ditawarkan ke mitra lain.
  - Pembatalan saat `ON_THE_WAY` (> grace period 7 menit) atau `ARRIVED` mengenakan `cancellation_fee_rp` (`Rp10.000` / `Rp25.000`) dan memblokir pembuatan order baru hingga lunas. Seluruhnya untuk mitra.
  - Biaya batal pertama dibebaskan sekali, termasuk lewat `no-show`. Pembatalan yang memang gratis tidak memakai jatah itu.
  - Gratis bila mitra terlambat: jendela kunjungan sudah lewat (jam setempat), atau order `ASAP` belum tiba 60 menit setelah diterima.

---

## Daftar Endpoint (`Authorization: Bearer <access_token>`)

### Customer (`role = CUSTOMER`)
| Method | Path | Deskripsi |
|---|---|---|
| `POST` | `/v1/customer/orders` | Membuat order baru, mengunci tarif dari `catalog_pricing`, mengirim `ORDER_CREATED` ke `trust_ops.outbox_events`, dan membuat batch `order_offers`. |
| `GET` | `/v1/customer/orders` | Daftar 50 order terakhir milik customer. |
| `GET` | `/v1/customer/orders/{id}` | Detail lengkap order beserta daftar `photos` dan `extras`. |
| `POST` | `/v1/customer/orders/{id}/cancel` | Membatalkan order (menghitung denda bila mitra sudah dalam perjalanan / tiba). |
| `POST` | `/v1/customer/orders/{id}/reschedule` | Jadwal ulang kunjungan (maksimal 1 kali). |
| `POST` | `/v1/customer/orders/{id}/extras/{extra_id}/approve` | Menyetujui biaya tambahan & meng-update `locked_total_rp`. |
| `POST` | `/v1/customer/orders/{id}/extras/{extra_id}/decline` | Menolak biaya tambahan yang diajukan mitra. |
| `POST` | `/v1/customer/orders/{id}/rating` | Memberi rating 1–5 bintang beserta sub-skor kebersihan, ketepatan, komunikasi, harga. |
| `POST` | `/v1/customer/orders/{id}/warranty` | Mengajukan klaim garansi selama masih dalam masa `warranty_until`. |

### Mitra (`role = MITRA`)
| Method | Path | Deskripsi |
|---|---|---|
| `GET` | `/v1/mitra/offers` | Daftar penawaran order aktif (`PENDING`, belum kedaluwarsa). |
| `POST` | `/v1/mitra/offers/{id}/accept` | Mengambil order secara atomik (`ASSIGNED`). |
| `POST` | `/v1/mitra/offers/{id}/decline` | Menolak penawaran order. |
| `POST` | `/v1/mitra/jobs/{id}/advance` | Memajukan status pekerjaan (`ASSIGNED -> ON_THE_WAY -> ARRIVED -> IN_PROGRESS -> AWAITING_PAYMENT`). |
| `POST` | `/v1/mitra/jobs/{id}/release` | Melepas order kembali ke status `SEARCHING` sebelum pekerjaan dimulai (disertai penalti skor mutu). |
| `POST` | `/v1/mitra/jobs/{id}/no-show` | Melaporkan customer tidak hadir setelah waktu tunggu minimal 10 menit sejak `ARRIVED`. |
| `POST` | `/v1/mitra/jobs/{id}/safety-cancel` | Pembatalan darurat alasan keselamatan kerja. |
| `POST` | `/v1/mitra/jobs/{id}/photos` | Mengunggah metadata foto kerja (`BEFORE`, `AFTER`, `EXTRA`, `WARRANTY`). |
| `POST` | `/v1/mitra/jobs/{id}/extras` | Mengajukan biaya tambahan perbaikan/material ke customer. |
| `POST` | `/v1/mitra/jobs/{id}/extras/{extra_id}/withdraw` | Menarik kembali biaya tambahan yang belum dijawab customer. |
