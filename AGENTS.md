# AGENTS.md — Aturan Engineering Backend Mintol (`Be-mintol-rust`)

Dokumen ini mengikat seluruh kontributor (manusia maupun AI coding agent) di repositori backend Rust Mintol. Seluruh desain merujuk pada `Krayo-app/docs/ARSITEKTUR-SYSTEM-DESIGN-MINTOL.md`.

---

## 1. Arsitektur: Modular Monolith 7 Domain (Aturan DOMA)
Workspace terdiri dari **2 binary** (`bins/mintol-api`, `bins/mintol-worker`), `crates/shared`, `crates/adapters`, dan **7 modul domain** di `crates/modules/`:
1. `identity` — OTP, JWT `EdDSA`, Refresh Token Rotation, PIN Argon2id, Device, UU PDP Consent.
2. `partner` — Impor 535 mitra basis Krayo, onboarding, e-KYC, SKCK, jadwal, skor mutu.
3. `catalog_pricing` — Layanan V1, tarif terkunci, kalkulator App Fee/Mitra, Promo Guardrails.
4. `orders_dispatch` — Order State Machine, Geo-Matching, Atomic Accept Lock, Garansi.
5. `realtime_comms` — WebSocket hub (GPS tracking & chat filter), Redis Pub/Sub, Push FCM/APNs.
6. `ledger_payments` — Double-Entry Ledger, DOKU Checkout/Webhook, Batch Payout, Daily Reconcile.
7. `trust_ops` — AI Gemini Proof/Diagnosa, Tiket CS, Sengketa, Kill Switch, Admin Audit Log.

**Aturan Keras Batas Modul (Dilarang Dilanggar):**
- **DILARANG `JOIN`, `INSERT`, `UPDATE`, atau `DELETE` lintas tabel milik modul lain.**
- Komunikasi sinkron lintas modul di dalam monolith wajib lewat **fungsi/service publik** modul pemilik tabel.
- Komunikasi asinkron lintas modul wajib lewat tabel **`outbox_events`** yang diproses oleh `mintol-worker`.
- Di migrasi SQL (`E0-3`), kelompokkan tabel per domain/schema dan hindari *foreign key* keras lintas domain agar modul mudah diekstrak menjadi microservice di masa depan.

---

## 2. Aturan Besi "Simple / Boring Rust"
1. **Satu Workspace, Dua Binary:** Jangan pecah menjadi repo atau binary tambahan di luar `mintol-api` dan `mintol-worker`.
2. **Tanpa Abstraksi Rumit:** Dilarang membuat *custom procedural macro*, *deep nested generics*, atau *lifetime `'a`* pada fungsi bisnis dan handler HTTP. Gunakan `.clone()` atau tipe *owned* (`String`, `Uuid`) secara wajar untuk DTO/string kecil.
3. **`Provider Trait` Hanya untuk Vendor Eksternal:** Buat trait hanya di `crates/adapters/` untuk vendor yang bisa diganti (`PaymentProvider`, `EkycProvider`, `OtpSender`, `AiVision`, `ObjectStorage`). Untuk akses database internal modul, panggil fungsi repository langsung.
4. **Error Handling Seragam (`AppError`):** Semua fungsi publik modul & handler wajib mengembalikan `Result<T, AppError>`. Pesan error ke client wajib ramah bahasa Indonesia dan **dilarang membocorkan error SQL/internal**.
5. **Dilarang `.unwrap()` dan `.expect()` di Kode Produksi:** Penanganan error wajib eksplisit menggunakan `?`, `ok_or`, atau `map_err`. (Diizinkan hanya di dalam `#[cfg(test)]`).
6. **Wajib Newtype untuk Uang (`Rupiah(i64)`):** Dilarang memakai `f64`/`f32` untuk nominal Rupiah. Seluruh perhitungan uang memakai integer `i64` dengan *checked arithmetic*.

---

## 3. Aturan Keamanan, Uang & AI-Native Quality Gates
- **Pekerjaan berisiko finansial/keamanan wajib tes integrasi nyata:**
  - *Race condition:* transaksi atomik (`UPDATE ... WHERE status = ...`) pada accept order.
  - *Idempotency:* `idempotency_key` unik pada webhook DOKU & mutasi ledger (`SUM(debit_rp) == SUM(credit_rp)`).
  - *Anti-IDOR:* setiap akses order/foto/KTP wajib memverifikasi kepemilikan `account_id` atau role admin.
  - *Zero Secrets in Git:* kunci privat, token vendor, dan `.env` tidak boleh pernah masuk ke commit.
- **Quality Gates Wajib Lulus Sebelum Commit / Merge:**
  - `cargo fmt --check`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo test --workspace`
  - (`sqlx prepare --check` & `cargo audit` di CI setelah skema database aktif di `E0-3`).
