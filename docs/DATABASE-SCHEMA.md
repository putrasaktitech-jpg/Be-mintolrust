# Dokumentasi Skema Database Mintol V1 (`E0-3`)

Seluruh tabel PostgreSQL 16 + PostGIS di `migrations/` dipisahkan ke dalam **7 schema domain** mengikuti aturan **DOMA** (`AGENTS.md`):
- **Foreign key (`REFERENCES`) hanya diizinkan di dalam schema yang sama.**
- **Referensi lintas domain** disimpan sebagai kolom `UUID` atau `TEXT` tanpa *constraint* FK lintas schema agar modul mudah diekstrak menjadi service & database terpisah di masa depan.

---

## Daftar File Migrasi (`migrations/`)

| File | Schema / Fokus | Tabel & Fitur Utama |
|---|---|---|
| `0001_extensions_and_schemas.sql` | Ekstensi & 7 Schema | Mengaktifkan `uuid-ossp`, `pgcrypto`, `postgis`, serta membuat 7 schema domain. |
| `0002_identity.sql` | `identity` | `accounts`, `account_pins`, `refresh_tokens` (`family_id`), `devices`, `user_consents` (UU PDP), `otp_challenges`, `customer_addresses` (`GIST` PostGIS). |
| `0003_partner.sql` | `partner` | `mitras` (`GIST` + `criova_technician_id`), `mitra_kyc_checks` (`nik_hash` + `nik_encrypted`), `mitra_bank_accounts` (`payout_cooldown_until` 24 jam), `mitra_qualifications`, `mitra_invites`, `partner_blacklist`. |
| `0004_catalog_pricing.sql` | `catalog_pricing` | `wilayah_districts` (`GIN` alias + `GIST` titik tengah), `services`, `promos` (*Zero-Loss Guardrail* `budget_used_rp <= monthly_budget_rp`), `promo_redemptions`, `promo_claims`, `service_demands`. |
| `0005_orders_dispatch.sql` | `orders_dispatch` | `orders` (`GIST` asal & tujuan, state machine 9 status, kolom `*_rp` non-negatif), `order_offers`, `order_photos`, `order_extras` (min Rp10.000), `order_ratings`, `warranty_claims`, `job_releases`, `customer_flags`. |
| `0006_realtime_comms.sql` | `realtime_comms` | `order_messages` (`body_masked` + `contact_flagged`), `notifications`. |
| `0007_ledger_payments.sql` | `ledger_payments` | `payment_invoices`, `ledger_accounts`, `ledger_journals` (`UNIQUE(idempotency_key)`), `ledger_entries` (*append-only trigger* + `CHECK` debit/kredit), `payout_batches`, `payout_items`. |
| `0008_trust_ops.sql` | `trust_ops` | `media_objects` (referensi Cloudflare R2, bukan biner DB), `diagnosis_sessions`, `outbox_events` (partial index `PENDING/PROCESSING`), `remote_configs`, `support_tickets`, `support_messages`, `damage_reports`, `admin_audit_logs`. |
| `0009_seed_v1_core.sql` | Seed Idempoten | 9 akun ledger sistem, 6 sampel kecamatan Jabodetabek, 2 layanan awal (`cuci-ac-split`, `inspeksi-ac`), dan `remote_configs` flag V1. |
| `0010_production_money_safety.sql` | `ledger_payments`, `orders_dispatch` | Tabel `refunds`, satu tagihan aktif per order, satu pencairan aktif per mitra, status kompensasi keselamatan, penguncian kode mulai. |
| `0011_doku_embedded_wallet.sql` | `ledger_payments`, `orders_dispatch` | Tabel `wallet_links` (sambungan akun DOKU, token terenkripsi) dan `wallet_holds` (satu tahanan hidup per order), kolom `orders.wallet_status`, metode tagihan `WALLET`. |
| `0012_app_account_addresses.sql` | `identity` | `customer_addresses` mendapat patokan, alamat utama, dan titik peta opsional; tabel `trusted_devices` (HP yang boleh masuk dengan PIN). |
| `0013_app_catalog.sql` | `catalog_pricing` | Tabel `service_categories`, kolom `services.details_json` (standar kerja) dan `sort_order`, 239 layanan beserta harganya dari `krayo-api` (34 dijual). Dua layanan contoh dari `0009` tidak lagi dijual. |
| `0014_kemendagri_district_codes.sql` | `catalog_pricing` | `wilayah_districts.bps_code` menjadi `code` berisi kode Kemendagri, sama dengan alamat pelanggan. |
| `0015_app_orders.sql` | `orders_dispatch`, `partner`, `trust_ops` | `orders` mendapat kontak, alamat lengkap, catatan, posisi mitra, dan `needs_slot_at`; titik peta boleh kosong. `mitras` mendapat tipe AC dan umur posisi. Tabel `capture_tokens` membuktikan foto diambil langsung dari kamera. |
| `0016_app_aftercare.sql` | `orders_dispatch` | `warranty_claims.mitra_note`: jawaban mitra atas klaim garansi. |
| `0017_mitra_jobs.sql` | `orders_dispatch`, `ledger_payments`, `partner` | `orders` mendapat bukti kedatangan, foto pelanggan tidak ada, dan status kompensasi `HOLD`; tagihan boleh bertujuan `SAFETY_COMPENSATION`; mitra menandai pelanggan sekali per pesanan; `mitras.suspend_reason` dan `retrained_at`. |
| `0018_partner_payout_requests.sql` | `ledger_payments` | `payout_items` mendapat biaya tarik mitra dan tanda jatah gratis; akun `REVENUE:PAYOUT_FEE`. |
| `0019_partner_onboarding.sql` | `partner` | Status `REGISTERING` dan `PENDING_SKCK`, berkas pendaftaran di `mitra_kyc_checks`; tabel `mitra_services`, `mitra_posts`, `mitra_post_reads`, `customer_favorites`. |
| `0020_partner_skills.sql` | `partner` | Tabel `skill_videos` dan `offer_penalties`; izin di `mitra_qualifications`; tingkat sanksi di `mitra_services`; jeda tawaran di `mitras`. |
| `0021_aftercare.sql` | `orders_dispatch`, `partner`, `trust_ops`, `ledger_payments` | Foto klaim garansi; `damage_reports` pindah ke `orders_dispatch` dengan tanggapan dan keputusannya; laporan identitas di `orders` dan `offer_penalties`; pembekuan pencairan di `mitras`; `audience` dan `resolved_at` tiket bantuan; `refunds.damage_report_id`. |
| `0022_order_watch.sql` | `orders_dispatch` | Penanda pengingat bayar dan kunjungan, pesanan macet, tagihan menunggak, jumlah ganti mitra otomatis, dan kapan uang DOKU Wallet tertahan. |
| `0023_retention.sql` | `trust_ops`, `partner` | Status berkas `DELETING` (menunggu dihapus dari penyimpanan) dan `mitras.closed_at`. |
| `0024_home_care.sql` | `orders_dispatch`, `catalog_pricing` | `service_plans` (langganan rutin, satu aktif per jasa dan alamat), `home_items`, `customer_reminders`, `diagnosis_chats`, dan `service_demands` per kategori. |
| `0025_promos_rewards.sql` | `catalog_pricing`, `orders_dispatch` | Syarat promo dan voucher pribadi di `promos`, `reward_accounts`, `reward_events`, `reward_phone_claims`; asal potongan pesanan di `orders.discount_kind`. |
| `0026_service_groups.sql` | `orders_dispatch` | `service_groups` (pesan bareng) dan `group_pending_invites`; `orders.group_id`, `stop_sequence`, `delegate_code_to_host`. |

---

## Constraint Kritis Keuangan & Keamanan
1. **Double-Entry Ledger *Append-Only* (`0007_ledger_payments.sql`):**
   - `ledger_payments.ledger_journals.idempotency_key` bersifat `UNIQUE` untuk mencegah webhook/payout ganda.
   - `ledger_payments.ledger_entries` mewajibkan `debit_rp >= 0`, `credit_rp >= 0`, dan tepat salah satu sisi bernilai positif pada tiap baris.
   - Trigger `trg_ledger_entries_append_only` menolak `UPDATE` dan `DELETE` langsung pada `ledger_entries`; koreksi wajib menggunakan jurnal pembalik.
2. **Zero-Loss Promo (`0004_catalog_pricing.sql`):**
   - `CHECK (budget_used_rp <= monthly_budget_rp)` mengunci anggaran promo bulanan di level database.
3. **Cooldown Rekening Mitra (`0003_partner.sql`):**
   - `mitra_bank_accounts.payout_cooldown_until` otomatis diset `NOW() + INTERVAL '24 hours'` setiap baris rekening baru dibuat.

---

## Cara Menjalankan & Memverifikasi
1. Pastikan Docker Postgres menyala (`docker compose up -d`).
2. Migrasi berjalan otomatis saat `mintol-api` menyala (`sqlx::migrate!("../../migrations")`).
3. Jalankan tes integrasi verifikasi migrasi & PostGIS:
   ```powershell
   cargo test --workspace -- --ignored
   ```
