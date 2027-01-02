# API Order & Dispatch (`orders_dispatch` — `E2-1`)

Modul `orders_dispatch` mengelola siklus penuh pesanan layanan Mintol: pembuatan order dengan kalkulasi harga terkunci (`locked_total_rp`), penawaran ke mitra yang benar-benar bisa datang, *atomic accept lock* anti-race-condition, progres pekerjaan mitra dengan verifikasi PIN 4 digit (`start_code_4digit`) serta wajib foto `BEFORE` & `AFTER`, biaya tambahan (`extras`), pembatalan/reschedule, rating, dan klaim garansi.

## State Machine Order

```text
SEARCHING ──(accept_offer_atomic)──▶ ASSIGNED ──▶ ON_THE_WAY ──▶ ARRIVED ──▶ IN_PROGRESS ──▶ AWAITING_PAYMENT ──▶ COMPLETED
   │                                    │             │            │
   └──(cancel / timeout sweeper)───────┴─────────────┴────────────┴──▶ CANCELLED / EXPIRED
```

- **Atomic Accept Lock (`accept_offer_atomic`)**:
  Mengunci baris parent `orders_dispatch.orders` (`WHERE id = $1 AND status = 'SEARCHING'`) terlebih dahulu sebelum memperbarui `order_offers` (`ACCEPTED` + `SUPERSEDED` untuk penawaran mitra lain) guna mencegah deadlock. Menjamin tepat **1 mitra** menang saat 10+ thread paralel menekan terima bersamaan.
- **Anti-IDOR**: Setiap endpoint `/customer/orders/*` memverifikasi `orders.customer_id == auth.account_id`, sedangkan `/mitra/offers/*` & `/mitra/jobs/*` memverifikasi kepemilikan `mitra_id` milik `auth.account_id`.
- **Siapa ditawari (`pool.rs`, `dispatch.rs`)**, sama dengan `krayo-api`:
  - Mitra aktif yang menguasai jasanya di kota yang sama, atau yang posisinya kurang dari 10 km dari alamat.
    Terdekat dulu (kelipatan 2 km), lalu yang harinya lebih kosong, lalu yang skor mutunya lebih tinggi.
  - `ASAP`: online, selfie kurang dari 12 jam, dan tidak sedang bekerja. Jadwal lain: jam kerjanya cocok dan
    jam itu belum terisi; tidak harus sedang online.
  - Mitra yang belum pernah menyelesaikan pesanan hanya memegang satu. Mitra yang pernah melaporkan seorang
    pelanggan tidak ditawari pesanannya lagi.
  - Sampai 5 mitra sekaligus selama 5 menit; jadwal lebih dari 6 jam lagi satu per satu selama 60 menit.
    Mitra pilihan pelanggan ditawari sendirian 3 menit. Tidak ada mitra yang ditawari pesanan sama dua kali.
  - Bila semua menolak atau waktunya habis, pesanan tidak langsung hangus: `needs_slot_at` terisi dan
    pelanggan diminta memilih jam lain. Tanpa jawaban, pesanan menjadi `EXPIRED`.
- **Gate Progres & Foto**:
  - `ON_THE_WAY -> ARRIVED`: wajib mengirim `lat` dan `lng`, paling jauh 500 m dari alamat; `mocked: true` ditolak.
  - `ARRIVED -> IN_PROGRESS`: wajib cocok `start_code_4digit`. Aplikasi juga boleh langsung dari `ON_THE_WAY`, karena kode pelanggan sudah membuktikan mitra ada di lokasi.
  - `IN_PROGRESS -> AWAITING_PAYMENT`: wajib minimal 1 foto `BEFORE` dan 1 foto `AFTER`, kecuali jasa yang menyangkut orang.
- **Extras & Pengecekan Awal**:
  - Pekerjaan tidak bisa diselesaikan selama masih ada `extras` berstatus `PENDING`.
  - Nominal `extras` `Rp10.000` sampai `Rp20.000.000`, maksimal 10 pengajuan per pesanan (yang ditarik tidak dihitung); potongan `5%` dihitung dari jumlah semua `extras` yang disetujui; nominal `>= Rp100.000` wajib melampirkan `photo_r2_key`.
  - Jasa tipe inspeksi/diagnosa membebaskan biaya pengecekan awal saat customer menyetujui `extras` perbaikan lanjutan; komisi `8%` atas biaya cek tetap dipotong dari upah mitra.
- **Reschedule & Tunggakan**:
  - Maksimal **1x reschedule** sebelum mitra berstatus `ON_THE_WAY`. Mitra yang tidak bisa di jam baru dilepas
    tanpa penalti dan dicarikan penggantinya.
  - Customer tidak bisa membuat order baru bila ada order `AWAITING_PAYMENT`, denda belum lunas, atau sudah punya 5 order berjalan.
  - `safety-cancel`: berlaku dari `ASSIGNED` sampai `IN_PROGRESS`. Bila mitra sudah berangkat dan uang pelanggan tertahan di DOKU Wallet, kompensasi maksimal `Rp30.000` diambil dari tahanan itu: sekali dalam 30 hari otomatis, berikutnya dana pelanggan dikembalikan dan admin memutuskan. Tanpa dana tertahan tidak ada kompensasi.
  - Mitra baru memegang satu pesanan sampai yang pertama selesai, dan jadwalnya tidak boleh bentrok.
  - Kode mulai yang salah 5 kali mengunci percobaan selama 5 menit.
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
| `POST` | `/v1/mitra/jobs/{id}/safety-cancel` | Pembatalan demi keselamatan; `reason` opsional: `UNSAFE_LOCATION` (bawaan), `GENDER_MISMATCH`, `HARASSMENT`. |
| `POST` | `/v1/mitra/jobs/{id}/photos` | Mengunggah metadata foto kerja (`BEFORE`, `AFTER`, `EXTRA`, `WARRANTY`). |
| `POST` | `/v1/mitra/jobs/{id}/extras` | Mengajukan biaya tambahan perbaikan/material ke customer. |
| `POST` | `/v1/mitra/jobs/{id}/extras/{extra_id}/withdraw` | Menarik kembali biaya tambahan yang belum dijawab customer. |

## Alamat untuk aplikasi pelanggan (`/app/customer/...`)

Bentuk datanya sama dengan `krayo-api`. Pesanan orang lain dijawab `404`, sama dengan yang tidak ada.

| Alamat | Isi |
|---|---|
| `GET home-feed` | Pesanan terakhir, layanan yang sedang ramai, dan tips |
| `GET quote` | Harga dari server; `extra=jasa:varian:jumlah` boleh berulang untuk jasa tambahan |
| `GET visit-options`, `slot-hints` | Hari dan jam yang ada mitranya |
| `GET, POST orders`, `GET orders/{id}` | `group=aktif\|selesai\|batal`; alamat dan nama diingat dari pesanan |
| `GET orders/{id}/visit-options`, `POST reschedule`, `cancel` | Ganti jadwal dan batal |
| `POST orders/{id}/extras/{extra}/approve\|decline` | Jawaban biaya tambahan |
| `GET, POST orders/{id}/payment`, `POST pay-wallet` | Tagihan QRIS/VA dan DOKU Wallet |
| `POST orders/{id}/confirm-done`, `result-check`, `rating` | Setelah pekerjaan |
| `GET orders/{id}/receipt`, `share` | Tautan bertanda tangan ke `/receipts/{id}` dan `/kunjungan/{id}` |
| `GET, POST orders/{id}/messages`, `GET chats` | Chat selama pesanan berjalan |

`POST orders/{id}/pay` selalu ditolak: pelunasan hanya berasal dari penyedia pembayaran.
Halaman `/kunjungan/{id}` tidak memuat alamat, nomor telepon, maupun harga.

### Aplikasi mitra (`/app/mitra/...`)
Aturannya sama dengan `/v1/mitra/...` karena memakai fungsi yang sama (`orders_dispatch::partner_jobs`); hanya bentuk datanya mengikuti aplikasi.

| Method | Path | Deskripsi |
|---|---|---|
| `POST` | `/app/mitra/online`, `/selfie`, `/location` | Mulai atau berhenti menerima pesanan, selfie 12 jam, posisi terakhir. |
| `GET` | `/app/mitra/offers` | Tawaran dengan upah bersih, jarak, dan titik perkiraan; alamat persis baru dibuka setelah diterima. |
| `POST` | `/app/mitra/offers/{id}/accept`, `/decline` | Menjawab tawaran. |
| `GET` | `/app/mitra/jobs`, `/app/mitra/jobs/{id}` | Daftar (`before` untuk halaman berikutnya) dan detail beserta status bayar. |
| `POST` | `/app/mitra/jobs/{id}/advance` | `to`, `code`, `lat`, `lng`, `mocked`. Selesai kerja dengan pilihan QRIS langsung menyiapkan kodenya. |
| `POST` | `/app/mitra/jobs/{id}/location`, `/photos`, `/extras`, `/extras/{extra_id}/withdraw` | Selama pekerjaan berjalan. |
| `POST` | `/app/mitra/jobs/{id}/qris`, `/remind-payment` | Menunggu bayar; pengingat paling sering tiap 10 menit. |
| `POST` | `/app/mitra/jobs/{id}/release`, `/customer-absent`, `/safety-cancel`, `/customer-flag` | Pekerjaan tidak bisa dilanjutkan, atau pelanggan bermasalah. |

### Setelah pekerjaan

| Path `/app/...` | Siapa | Fungsi |
|---|---|---|
| `POST customer/orders/{id}/warranty` | Pelanggan | Klaim selama `warranty_until`, satu klaim berjalan, maksimal 3 foto |
| `POST customer/warranty/{id}/confirm`, `/escalate` | Pelanggan | Sudah beres, atau minta tim Mintol memutuskan |
| `GET mitra/warranty`, `POST mitra/warranty/{id}/schedule`, `/resolve`, `/escalate` | Mitra | Jadwalkan, selesaikan dengan foto pada hari kunjungan, atau serahkan ke tim |
| `POST customer/orders/{id}/damage`, `customer/damage/{id}/resolve`, `/escalate` | Pelanggan | Sejak mitra mulai kerja sampai 3 hari setelah lunas |
| `POST mitra/damage/{id}/respond` | Mitra | Menerima atau menolak, paling lambat 48 jam |
| `POST orders/{id}/report-impostor` | Pelanggan | Sejak mitra tiba sampai 10 menit setelah mulai kerja |
| `GET, POST support`, `POST support/{id}/messages` | Keduanya | Laporan ke tim; balasan baru setelah tim menjawab |

- Yang didiamkan 48 jam diteruskan `mintol-worker`: klaim belum dijadwalkan dan laporan kerusakan naik
  ke tim Mintol, hasil garansi yang tidak dijawab pelanggan dianggap beres.
- Laporan kerusakan menjeda jasa itu 72 jam. Selama diperiksa tim, upah pesanannya ditahan.
- Laporan "orang lain" membatalkan pesanan tanpa biaya serta menahan tawaran dan pencairan mitra.
  Mencabut jedanya lewat `/v1/admin/offer-penalties/{id}/decision` juga membuka pencairan.

| Path `/v1/admin/...` | Peran | Fungsi |
|---|---|---|
| `GET warranty`, `POST warranty/{id}/resolve` | SUPERADMIN, OPS_MITRA, CS | Keputusan klaim garansi |
| `GET damage-reports`, `POST damage-reports/{id}/reject` | SUPERADMIN, OPS_MITRA, CS | Laporan tidak terbukti |
| `POST damage-reports/{id}/compensate` | SUPERADMIN, FINANCE | Ganti rugi, maksimal Rp1.000.000, masuk antrean `refunds` |
| `GET support-tickets`, `POST support-tickets/{id}/reply` | SUPERADMIN, OPS_MITRA, CS | Keamanan selalu paling atas |

### Penjaga pesanan berjalan

`mintol-worker` memeriksa semua pesanan berjalan tiap menit (`orders_dispatch::watch`):

| Keadaan | Tindakan |
|---|---|
| Malam sebelum kunjungan, 19.00–22.00 setempat | Mitra diingatkan |
| Sudah boleh berangkat | Mitra diingatkan |
| Belum berangkat 30 menit setelah jam kunjungan, menerima, atau uangnya tertahan | Diganti mitra lain dan dimatikan dari online; setelah dua kali, pelanggan memilih jam baru |
| Saat yang sama, tetapi saldo DOKU Wallet kurang | Dibatalkan tanpa biaya |
| 3 jam di jalan | Diganti mitra lain |
| 6 jam tiba tanpa mulai kerja | Dibatalkan tanpa biaya |
| Dikerjakan lebih lama dari 6 jam atau dua kali perkiraan | Keduanya dikabari; mitra tidak mendapat pesanan baru |
| Dikerjakan lebih dari 24 jam | Tarik saldo mitra ditahan sampai selesai |
| Belum dibayar 1, 6, dan 24 jam | Pelanggan diingatkan, tidak pada 21.00–07.00 |
| Belum dibayar 72 jam | Ditandai menunggak |

Yang macet dan menunggak tampil di `GET /v1/admin/stuck-orders` (SUPERADMIN, OPS_MITRA, CS).

### Langganan rutin dan catatan rumah

| Path `/app/customer/...` | Fungsi |
|---|---|
| `GET plans`, `POST orders/{id}/plan` | Jadwal berkala dari pesanan yang sudah selesai; satu aktif per jasa dan alamat |
| `PATCH plans/{id}`, `DELETE plans/{id}`, `POST plans/{id}/skip` | Ganti jarak, berhenti, lewati satu kali |
| `GET home-items`, `PUT home-items/{service}` | Jumlah unit di rumah dan kapan terakhir dikerjakan |

`mintol-worker` memeriksa sejam sekali: pesanan langganan dibuat 3 hari sebelum jadwal, pengingat
servis dan sapaan 45 hari dikirim jam 09.00–19.00 WIB. Jasa yang sama diingatkan paling sering 30 hari
sekali, semua jasa 7 hari sekali, dan tidak dikirim selama ada pesanan berjalan atau langganan aktif.

### Pesan bareng

Tetangga memesan sendiri-sendiri dengan `groupCode` yang sama: satu jadwal, satu mitra, bayar
masing-masing. Maksimal 4 rumah atau 6 unit, satu kecamatan dan kategori, dalam 100 m (gedung) atau
300 m (cluster) dari titik grup, dan bergabung paling lambat 2 jam sebelum kunjungan.

| Path | Fungsi |
|---|---|
| `POST /app/customer/groups`, `GET /app/customer/groups/{code}` | Buat dan lihat lobi grup |
| `PATCH /app/customer/groups/orders/{id}/delegate-code` | Izinkan pembuat grup melihat kode mulai |
| `GET /app/customer/groups/pending-invite` | Undangan yang menunggu nomor ini, sekali buka |
| `GET /bareng/{code}`, `POST /bareng/{code}/claim` | Halaman undangan di peramban |

Potongan biaya layanan 25%, 35%, dan 45% untuk 2, 3, dan 4 rumah, dihitung ulang setiap ada yang
bergabung untuk pesanan yang belum ditagih. Hanya menggantikan promo atau poin bila lebih besar. Mitra
yang menerima satu rumah langsung memegang rumah lain yang masih mencari dan bisa ia kerjakan. Jadwal
grup tidak bisa diubah sendiri; bila mitranya tidak ada dan pelanggan memilih jam lain, pesanannya
keluar dari grup.
