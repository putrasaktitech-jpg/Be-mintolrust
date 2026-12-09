# AGENTS.md — Aturan Engineering Backend Mintol (`Be-mintol-rust`)

Dokumen ini mengikat seluruh kontributor (manusia maupun AI coding agent) di repositori backend Rust Mintol. Seluruh desain merujuk pada `Krayo-app/docs/ARSITEKTUR-SYSTEM-DESIGN-MINTOL.md` dan `Krayo-app/docs/FONDASI-TIM-HIRING-BUDAYA-MINTOL.md`.

---

## 1. Arsitektur: Modular Monolith 7 Domain (Aturan DOMA)
Workspace terdiri dari **2 binary** (`bins/mintol-api`, `bins/mintol-worker`), `crates/shared`, `crates/adapters`, dan **7 modul domain** di `crates/modules/` yang masing-masing memiliki **PostgreSQL schema tersendiri**:

| Modul Crate (`crates/modules/*`) | PostgreSQL Schema (`migrations/`) | Tanggung Jawab Inti |
|---|---|---|
| `identity` | `identity` | OTP, JWT `EdDSA`, Refresh Token Rotation, PIN Argon2id, Device, UU PDP Consent, Alamat |
| `partner` | `partner` | Impor 535 mitra basis Krayo, onboarding, e-KYC, SKCK, jadwal, rekening (cooldown 24j), skor mutu |
| `catalog_pricing` | `catalog_pricing` | Wilayah kecamatan (`PostGIS`), layanan V1, tarif terkunci, kalkulator App Fee/Mitra, Promo Guardrails |
| `orders_dispatch` | `orders_dispatch` | Order State Machine, Geo-Matching, Atomic Accept Lock, Foto Kerja, Extras, Garansi |
| `realtime_comms` | `realtime_comms` | WebSocket hub (GPS tracking & chat filter tersensor), Redis Pub/Sub, Push FCM/APNs |
| `ledger_payments` | `ledger_payments` | Double-Entry Ledger (*append-only*), DOKU Checkout/Webhook, Batch Payout, Daily Reconcile |
| `trust_ops` | `trust_ops` | Media R2, AI Gemini Proof/Diagnosa, `outbox_events`, `remote_configs`, Tiket CS, Sengketa, Admin Audit Log |

**Aturan Keras Batas Modul (Dilarang Dilanggar):**
- **DILARANG `JOIN`, `INSERT`, `UPDATE`, atau `DELETE` lintas schema/tabel milik modul lain.**
- Komunikasi sinkron lintas modul di dalam monolith wajib lewat **fungsi/service publik** modul pemilik tabel.
- Komunikasi asinkron lintas modul wajib lewat tabel **`trust_ops.outbox_events`** yang diproses oleh `mintol-worker`.
- **Dilarang menambah *foreign key* lintas schema PostgreSQL.** Simpan ID domain lain sebagai `UUID` / `TEXT` referensi agar setiap modul dapat diekstrak menjadi microservice/database mandiri kapan saja.
- **Aturan Mutlak Ledger (`ledger_payments.ledger_entries`):** Wajib *append-only* (trigger DB memblokir `UPDATE`/`DELETE`); koreksi hanya boleh lewat jurnal pembalik dengan `idempotency_key` unik.

---

## 2. Aturan Besi "Simple / Boring Rust"
1. **Satu Workspace, Dua Binary:** Jangan pecah menjadi repo atau binary tambahan di luar `mintol-api` dan `mintol-worker`.
2. **Tanpa Abstraksi Rumit:** Dilarang membuat *custom procedural macro*, *deep nested generics*, atau *lifetime `'a`* pada fungsi bisnis dan handler HTTP. Gunakan `.clone()` atau tipe *owned* (`String`, `Uuid`) secara wajar untuk DTO/string kecil.
3. **`Provider Trait` Hanya untuk Vendor Eksternal:** Buat trait hanya di `crates/adapters/` untuk vendor yang bisa diganti (`PaymentProvider`, `EkycProvider`, `OtpSender`, `AiVisionProvider`, `ObjectStorage`). Untuk akses database internal modul, panggil fungsi repository langsung.
4. **Error Handling Seragam (`AppError`):** Semua fungsi publik modul & handler wajib mengembalikan `Result<T, AppError>`. Pesan error ke client wajib ramah bahasa Indonesia dan **dilarang membocorkan error SQL/internal**.
5. **Dilarang `.unwrap()`, `.expect()`, dan `panic!()` di Kode Produksi:** Penanganan error wajib eksplisit menggunakan `?`, `ok_or`, atau `map_err` (dikunci oleh `[workspace.lints.clippy]` + `clippy.toml`, hanya diizinkan di `#[cfg(test)]`).
6. **Wajib Newtype untuk Uang (`Rupiah(i64)`):** Dilarang memakai `f64`/`f32` untuk nominal Rupiah. Seluruh perhitungan uang memakai integer `i64` (`checked_add`, `checked_sub`, `checked_bps`).

---

## 3. Aturan Keamanan, Uang, Docs-as-Code & Quality Gates
- **Pekerjaan berisiko finansial/keamanan wajib tes integrasi nyata:**
  - *Race condition:* transaksi atomik (`UPDATE ... WHERE status = ...`) pada accept order.
  - *Idempotency:* `idempotency_key` unik pada webhook DOKU & mutasi ledger (`SUM(debit_rp) == SUM(credit_rp)`).
  - *Anti-IDOR:* setiap akses order/foto/KTP wajib memverifikasi kepemilikan `account_id` atau role admin.
  - *Zero Secrets in Git:* kunci privat, token vendor, dan `.env` tidak boleh pernah masuk ke commit (`gitleaks` aktif di CI).
- **Docs-as-Code & Tracking:** Setiap selesai mengerjakan satu kartu WBS/fitur, wajib perbarui dokumentasi terkait (`AGENTS.md`, `README.md`, `docs/`) dan commit dengan pesan konvensional yang jelas (`feat(...)`, `fix(...)`, `chore(...)`, `docs(...)`).
- **Quality Gates Wajib Lulus Sebelum Commit / Push:**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo test --workspace -- --ignored` *(saat Docker Postgres lokal menyala untuk verifikasi migrasi/DB)*
  - `cargo audit --file Cargo.lock` *(memakai `.cargo/audit.toml` hanya untuk driver opsional `sqlx` yang tidak ter-compile)*
