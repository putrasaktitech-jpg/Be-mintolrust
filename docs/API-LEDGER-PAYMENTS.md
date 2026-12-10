# API Pembayaran DOKU SNAP, Double-Entry Ledger & Payout (`ledger_payments` — `E2-3`)

Modul `ledger_payments` menangani pembayaran pelanggan via DOKU SNAP (`QRIS`, `VA`, atau `SIMULATOR` Rp0 untuk dev), buku besar berganda (*Double-Entry Ledger*) yang bersifat *append-only*, pencairan saldo mitra mingguan via BI-Fast dengan pengamanan cooldown rekening 24 jam, serta rekonsiliasi harian.

## Aturan Integritas Keuangan

1. **Zero-Sum Double-Entry (`post_balanced_journal_tx`)**:
   - Setiap mutasi uang diverifikasi `SUM(debit_rp) == SUM(credit_rp)` sebelum ditulis dan dikunci dengan `idempotency_key` unik pada `ledger_payments.ledger_journals`.
   - Tabel `ledger_payments.ledger_entries` dilindungi trigger PostgreSQL `trg_ledger_entries_append_only` yang menolak segala `UPDATE` maupun `DELETE`.
2. **Alokasi Jurnal Pelunasan Order (`ORDER_PAYMENT`)**:
   - **Debit**: `ASSET:DOKU_CLEARING` (`locked_total_rp`) + `EXPENSE:PROMO_SUBSIDY` (bila `promo_discount_rp > 0`).
   - **Kredit**: `LIABILITY:MITRA_PAYABLE:{mitra_id}` (`mitra_share_rp`), `REVENUE:PARTNER_COMMISSION`, `REVENUE:EXTRAS_COMMISSION`, `RESERVE:WARRANTY_POOL` (Rp1.000), dan `REVENUE:PLATFORM_APP_FEE`.
3. **Webhook Idempoten + Re-Inquiry**:
   - `POST /v1/webhooks/doku` memverifikasi signature `X-SIGNATURE` (`RSA-SHA256` / `HMAC-SHA512` SNAP), melakukan **Re-Inquiry** ke API DOKU, lalu mengunci invoice `FOR UPDATE` sehingga kiriman duplikat berulang tetap hanya menghasilkan 1 jurnal ledger.
4. **Cooldown Rekening 24 Jam pada BI-Fast Payout**:
   - Pembuatan maupun eksekusi batch pencairan memanggil `partner::get_verified_payout_bank` sehingga mitra yang baru mengganti nomor rekening dalam 24 jam terakhir otomatis ditahan.

---

## Daftar Endpoint

| Method | Path | Role | Deskripsi |
|---|---|---|---|
| `POST` | `/v1/customer/orders/{id}/pay` | Customer | Membuat invoice DOKU (`QRIS` default, `VA`, atau `SIMULATOR`) untuk order/denda batal. |
| `POST` | `/v1/customer/orders/{id}/tip` | Customer | Membuat invoice tip sukarela minimal Rp5.000 (100% hak mitra). |
| `POST` | `/v1/webhooks/doku` | Publik (Signed) | Callback pelunasan DOKU SNAP (wajib `X-TIMESTAMP` & `X-SIGNATURE` valid). |
| `GET` | `/v1/mitra/wallet` | Mitra | Saldo dompet aktual dari mutasi ledger serta riwayat payout mitra. |
| `POST` | `/v1/admin/payout-batches` | Admin | Menyusun draft batch pencairan BI-Fast untuk mitra layak payout. |
| `POST` | `/v1/admin/payout-batches/{id}/process` | Admin | Menyalurkan BI-Fast dan mencatat jurnal debit dompet mitra + biaya BI-Fast. |
| `GET` | `/v1/admin/reconciliation` | Admin | Audit saldo harian (`unbalanced_journals == 0`, `clearing_discrepancy_rp == 0`). |
