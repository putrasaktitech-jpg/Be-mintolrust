# Mintol Backend (`Be-mintol-rust`)

Backend produksi **Mintol** (*Modular Monolith* 7 domain) menggunakan Rust (`Axum` + `Tokio` + `SQLx` + `PostgreSQL 16/PostGIS` + `Redis 7`).

## Status Progres Saat Ini
- [x] **`E0-2`** — Cargo Workspace, `crates/shared`, kerangka 7 modul DOMA, `AGENTS.md`, Docker lokal & CI Quality Gates
- [x] **`E0-3`** — Migrasi database inti (`migrations/0001..0010`) per 7 schema domain + PostGIS + seed awal + auto-migrator `sqlx::migrate!()`
- [x] **`E1-1`** — Modul `identity` (OTP + `LogOtpSender`, Redis rate limit 3 lapis, JWT `EdDSA` + Refresh Rotation, PIN `Argon2id`, Device, Consent & Hapus Akun UU PDP)
- [x] **`E1-3`** — Storage Cloudflare R2 (`SigV4` pre-signed upload + Anti-IDOR signed URL), `GET /v1/config`, & modul `catalog_pricing` (layanan, wilayah, quote berjenjang, *Zero-Loss* promo guardrail)
- [x] **`E1-2`** — Modul `partner` (impor idempoten 535 mitra Krayo, onboarding & e-KYC `api.co.id` + pre-check NIK + AES-256-GCM, SKCK, jadwal, rekening bank cooldown 24 jam via PIN, swafoto segar `<12 jam`)
- [x] **`E1-4`** — Proxy Google Maps (`Places Autocomplete`, `Geocoding`, `Compute Routes` FieldMask + timeout 5 detik) + Redis Cache + Normalizer Kecamatan PostGIS
- [ ] **`E1-5`** — **Seluruh BE Sprint 1 (`E1-1`..`E1-4`) selesai! Sekarang siap 100% bikin & sambungkan repo FE (`mintol-app` dari `Krayo-app`)!**
- [x] **`E2-1`** — Modul `orders_dispatch` (State Machine, Geo-Matching 4 tahap, Atomic Accept Lock, PIN 4 digit + Foto Before/After, Extras, Reschedule/Cancel/Tunggakan, Rating & Garansi)
- [x] **`E2-2`** — Modul `realtime_comms` (WebSocket `/v1/ws` + Redis Pub/Sub lintas-node, Filter Sensor Chat Anti-Bypass, Push FCM/APNs & Inbox Notifikasi)
- [x] **`E2-3`** — Modul `ledger_payments` (DOKU Checkout + Kirim DOKU + Simulator, Double-Entry Ledger *append-only* idempoten, Payout BI-Fast Cooldown 24j & Rekonsiliasi Harian)
- [x] **`E2-4`** — Worker latar `mintol-worker` (`trust_ops.outbox_events` priority queue 4 kelas, AI Gemini Flash-Lite Proof/Diagnosa + fallback aturan, sweeper & retensi UU PDP) — **Seluruh BE Sprint 1 & Sprint 2 selesai dan siap penuh untuk integrasi FE!**

## Struktur Workspace
- `bins/mintol-api` — HTTP REST API & WebSocket Gateway (`utoipa` OpenAPI `/openapi.json`, `/health`, `/health/ready`)
- `bins/mintol-worker` — Background worker (`trust_ops.outbox_events`, *priority queue* 4 kelas, sweeper & cron)
- `crates/shared` — `AppError`, newtype `Rupiah(i64)`, `IdempotencyKey`, `AppConfig`, dan setup `tracing`
- `crates/adapters` — Kontrak trait & client vendor eksternal (DOKU, `api.co.id`, Meta WA, Citcall, Google Maps, Gemini, Cloudflare R2)
- `crates/modules/*` — 7 modul domain terisolasi (`identity`, `partner`, `catalog_pricing`, `orders_dispatch`, `realtime_comms`, `ledger_payments`, `trust_ops`)
- `migrations/` — 10 file migrasi SQLx PostgreSQL 16 + PostGIS (lihat [docs/DATABASE-SCHEMA.md](docs/DATABASE-SCHEMA.md))
- `docs/` — Dokumentasi teknis hidup (*Docs-as-Code*)

## Menjalankan Lokal (Biaya Rp0)
> Port lokal memakai **PostgreSQL `5435`**, **Redis `6379`**, dan **API `3100`** agar tidak bentrok dengan service lain di host.

1. Salin environment (hanya sekali):
   ```powershell
   Copy-Item .env.example .env
   ```
2. Nyalakan PostgreSQL 16 (+ PostGIS) & Redis 7 lokal via Docker Desktop:
   ```powershell
   docker compose up -d
   ```
3. Jalankan server API (migrasi di `migrations/` otomatis dijalankan & diverifikasi saat startup):
   ```powershell
   cargo run -p mintol-api
   ```
4. Cek endpoint dasar:
   - `GET http://localhost:3100/health` → status proses API
   - `GET http://localhost:3100/health/ready` → kesiapan koneksi PostgreSQL & Redis
   - `GET http://localhost:3100/openapi.json` → spesifikasi OpenAPI 3.1

## Quality Gates & Pengujian
```powershell
# Format, Linter & Unit Tests (berjalan di CI pada setiap push/PR)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Integration Test Database Nyata (pastikan Docker Postgres menyala)
cargo test --workspace -- --ignored

# Security Advisory Check
cargo audit --file Cargo.lock
```

## Referensi Arsitektur
- **Panduan Go-Live & Kredensial Production**: [docs/GO-LIVE.md](docs/GO-LIVE.md)
- Blueprint Sistem & WBS: `Krayo-app/docs/ARSITEKTUR-SYSTEM-DESIGN-MINTOL.md`
- Blueprint Tim, Budaya & SOP: `Krayo-app/docs/FONDASI-TIM-HIRING-BUDAYA-MINTOL.md`
- Peta Skema Database (`E0-3`): [docs/DATABASE-SCHEMA.md](docs/DATABASE-SCHEMA.md)
- Dokumentasi Auth & Identitas (`E1-1`): [docs/API-IDENTITY.md](docs/API-IDENTITY.md)
- Dokumentasi Katalog, Harga, Promo & R2 Storage (`E1-3`): [docs/API-CATALOG-STORAGE.md](docs/API-CATALOG-STORAGE.md)
- Dokumentasi Mitra, 535 Impor, e-KYC & Rekening (`E1-2`): [docs/API-PARTNER.md](docs/API-PARTNER.md)
- Dokumentasi Order & Dispatch (`E2-1`): [docs/API-ORDERS.md](docs/API-ORDERS.md)
- Dokumentasi Realtime WebSocket, Chat & Push (`E2-2`): [docs/API-REALTIME.md](docs/API-REALTIME.md)
- Dokumentasi Pembayaran DOKU & Double-Entry Ledger (`E2-3`): [docs/API-LEDGER-PAYMENTS.md](docs/API-LEDGER-PAYMENTS.md)
- Kesiapan melayani aplikasi: [docs/APP-COMPATIBILITY.md](docs/APP-COMPATIBILITY.md)
- Dokumentasi Background Worker & AI Gemini (`E2-4`): [docs/API-WORKER-AI.md](docs/API-WORKER-AI.md)
