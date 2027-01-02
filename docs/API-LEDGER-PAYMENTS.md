# API Pembayaran DOKU, Double-Entry Ledger & Payout (`ledger_payments`)

Pembayaran pelanggan memakai **DOKU Checkout (non-SNAP)** dan pencairan mitra memakai **Kirim DOKU
(SNAP, BI-FAST)**. Buku besar bersifat *append-only*. Cara mengisi kredensial: [GO-LIVE.md](GO-LIVE.md).

## Aturan Integritas Keuangan

1. **Jurnal seimbang.** Setiap mutasi diverifikasi `SUM(debit_rp) == SUM(credit_rp)` dan dikunci
   `idempotency_key` unik. Trigger database menolak `UPDATE`/`DELETE` pada `ledger_entries`.
2. **Jurnal pelunasan order.** Debit `ASSET:DOKU_CLEARING` + `EXPENSE:PROMO_SUBSIDY`; kredit
   `LIABILITY:MITRA_PAYABLE:{mitra_id}`, `REVENUE:PARTNER_COMMISSION`, `REVENUE:EXTRAS_COMMISSION`,
   `RESERVE:WARRANTY_POOL` (Rp1.000), dan `REVENUE:PLATFORM_APP_FEE`.
3. **Notifikasi DOKU.** Header `Client-Id`, `Request-Id`, `Request-Timestamp`, `Signature` diverifikasi,
   status ditanyakan ulang ke DOKU, lalu dibukukan sekali. Status selain `SUCCESS` diabaikan.
   Bila DOKU belum menyatakan lunas, balasannya `502` agar DOKU mengirim ulang.
4. **Notifikasi hilang.** `mintol-worker` menanyakan status tagihan terbuka tiap menit, dan tagihan
   yang sudah ditutup sampai 24 jam setelah jatuh tempo.
5. **Satu tagihan aktif.** Meminta tagihan lagi dengan metode sama mengembalikan tagihan yang sama;
   ganti metode menutup tagihan lama.
6. **Uang tak terpakai menjadi utang refund.** Bayar dobel, nominal beda, atau order sudah selesai:
   dibukukan ke `LIABILITY:CUSTOMER_REFUND_PAYABLE` dan masuk antrean refund, tidak ke mitra.
7. **Pencairan dikirim sekali.** Item diklaim `PENDING -> SENT` sebelum uang dikirim. Timeout atau
   jawaban tidak jelas tetap `SENT` sampai cek status DOKU atau admin memastikannya.
   Nama pemilik rekening dicocokkan dengan data bank sebelum transfer.
8. **Rekening baru** ditahan 24 jam; mitra `SUSPENDED`/`BANNED` tidak bisa dicairkan.

## Bayar dari DOKU Wallet (Embedded Wallet)

Mati secara bawaan; dinyalakan lewat `DOKU_EMBEDDED_WALLET=true`. Uang tetap di akun DOKU milik
pelanggan sampai pekerjaan selesai. Belum pernah diuji ke DOKU sungguhan, hanya ke DOKU tiruan.

**Menghubungkan:** `link/start` → OTP → halaman PIN DOKU → halaman persetujuan DOKU → kembali ke
aplikasi (`krayo://saldo?status=setuju&code=...`) → `link/confirm`. Kode itu harus dikirim oleh akun
Mintol yang sama, dan satu DOKU Wallet hanya untuk satu akun. Token disimpan terenkripsi.

**Uang per order** (`orders.wallet_status`), diurus `mintol-worker` tiap 10 detik:

| Status | Arti |
|---|---|
| `NONE` | Tidak memakai DOKU Wallet; bayar QRIS/VA seperti biasa. |
| `WAITING` | Dipilih, uang belum ditahan. Penahanan dimulai 3 jam sebelum jadwal, setelah ada mitra. |
| `HELD` | Uang tertahan; mitra boleh berangkat. |
| `SHORT` | Saldo kurang; pelanggan dikabari, mitra belum bisa berangkat, dicoba lagi tiap 5 menit. |
| `FAILED` | DOKU menolak atau sambungan habis; order kembali ke QRIS/VA. |
| `DONE` | Sudah diambil, atau tahanannya sudah dilepas. |

1. **Dicatat sebelum dikirim.** Setiap tahan (`DWH-`), ambil (`DWC-`), dan lepas (`DWV-`) disimpan di
   `wallet_holds` lebih dulu. Jawaban yang tidak jelas ditanyakan lewat cek status, tidak ditebak.
2. **Tidak pernah dobel.** Satu tahanan hidup per order (indeks unik). Perintah yang tidak dikenal
   DOKU baru diulang setelah 5 menit dengan nomor yang sama.
3. **Pembukuan sama dengan QRIS.** Uang yang diambil dibukukan sebagai tagihan metode `WALLET` lewat
   jalur yang sama, termasuk bila proses mati di tengah jalan.
4. **Refund** masih manual lewat antrean refund yang sama; Refund Service DOKU belum disambungkan.

| Method | Path | Deskripsi |
|---|---|---|
| `GET` | `/v1/customer/doku-wallet` | Sambungan, saldo, yang ditahan, dan riwayat. |
| `POST` | `/v1/customer/doku-wallet/link/start` | `{ name?, email? }`, atau `{ doku_id }` bila sudah punya akun. |
| `POST` | `/v1/customer/doku-wallet/link/otp` | `{ otp }`; dipakai juga untuk memutus sambungan. |
| `POST` | `/v1/customer/doku-wallet/link/confirm` | `{ code }` dari tautan kembali. |
| `POST` | `/v1/customer/doku-wallet/unlink` | `{ pin }`; ditolak selama ada uang tertahan. |
| `POST` | `/v1/customer/orders/{id}/doku-wallet` | `{ enabled }`; `409` dengan kode `DOKU_BELUM_TERHUBUNG` atau `SALDO_KURANG`. |
| `GET` | `/v1/webhooks/doku/wallet-return` | Tujuan kembali browser dari halaman DOKU. |

## Endpoint

Semua endpoint admin mewajibkan sesi `audience=admin` dengan role `SUPERADMIN` atau `FINANCE`.

| Method | Path | Akses | Deskripsi |
|---|---|---|---|
| `POST` | `/v1/customer/orders/{id}/pay` | Customer | Tagihan order/denda (`QRIS` default, atau `VA`). Buka `checkout_url` untuk membayar. |
| `POST` | `/v1/customer/orders/{id}/tip` | Customer | Tip Rp5.000 sampai Rp1.000.000, seluruhnya hak mitra. |
| `POST` | `/v1/webhooks/doku` | DOKU | Notifikasi pembayaran bertanda tangan. |
| `GET` | `/v1/mitra/wallet` | Mitra | Saldo, saldo dalam proses (`pending_payout_rp`), dan riwayat pencairan. |
| `POST` | `/v1/admin/payout-batches` | Admin | Membuat batch; tanggal periode memakai WIB. |
| `GET` | `/v1/admin/payout-batches/{id}` | Admin | Status batch dan alasan item gagal. |
| `POST` | `/v1/admin/payout-batches/{id}/process` | Admin | Mengirim item `PENDING`; aman diulang. |
| `POST` | `/v1/admin/payout-items/{id}/resolve` | Admin | Keputusan manual untuk item `SENT`. |
| `GET` | `/v1/admin/refunds?status=OPEN` | Admin | Antrean uang yang harus dikembalikan. |
| `POST` | `/v1/admin/orders/{id}/refunds` | Admin | Refund order; hak mitra tidak dipotong. |
| `POST` | `/v1/admin/refunds/{id}/complete` | Admin | Menandai refund sudah ditransfer. |
| `GET` | `/v1/admin/safety-compensations` | Admin | Kompensasi keselamatan yang menunggu tinjauan. |
| `POST` | `/v1/admin/safety-compensations/{id}/review` | Admin | Setujui atau tolak kompensasi. |
| `POST` | `/v1/admin/settlements` | Admin | Mencatat dana DOKU yang masuk rekening beserta potongannya. |
| `GET` | `/v1/admin/reconciliation` | Admin | Laporan kesehatan pembukuan; juga dijalankan worker tiap hari. |

### Saldo di aplikasi mitra (`/app/mitra/...`)
| Method | Path | Deskripsi |
|---|---|---|
| `GET` | `/app/mitra/summary` | Upah hari ini, rating, tingkat terima dan selesai 30 hari, jam ramai, tantangan pekanan. |
| `GET` | `/app/mitra/wallet` | Saldo, yang sedang diproses, upah 7 hari (WIB), dan 50 pekerjaan lunas terakhir. |
| `GET`, `POST` | `/app/mitra/payouts` | Daftar dan permintaan tarik saldo. Wajib header `x-pin`, minimal Rp50.000, satu permintaan dalam satu waktu. |
| `POST` | `/app/mitra/payouts/{id}/cancel` | Hanya selama belum diserahkan ke DOKU. |

Biaya tarik Rp2.500 dipotong dari nominal yang ditarik dan dicatat ke `REVENUE:PAYOUT_FEE`. Gratis tiga kali
sepekan bila mitra menyelesaikan 5 pekerjaan dari minimal 3 pelanggan dengan rating minimal 4,7.
Permintaan langsung dikirim; bila bank sedang terganggu, `mintol-worker` mencoba lagi.
Pencairan pekanan oleh admin tetap ada dan tidak memotong biaya.
