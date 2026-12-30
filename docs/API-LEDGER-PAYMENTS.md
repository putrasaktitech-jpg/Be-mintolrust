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
