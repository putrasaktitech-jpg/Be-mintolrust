# Mintol Backend (`Be-mintol-rust`)

Backend produksi **Mintol** (*Modular Monolith* 7 domain) menggunakan Rust (`Axum` + `Tokio` + `SQLx` + `PostgreSQL 16/PostGIS` + `Redis 7`).

## Struktur Workspace
- `bins/mintol-api` — HTTP REST API & WebSocket Gateway (`utoipa` OpenAPI + `/health`, `/health/ready`)
- `bins/mintol-worker` — Background worker (`outbox_events`, *priority queue* 4 kelas, sweeper & cron)
- `crates/shared` — `AppError`, newtype `Rupiah(i64)`, `AppConfig`, `IdempotencyKey`, dan setup `tracing`
- `crates/adapters` — Integrasi vendor eksternal (DOKU, `api.co.id`, Meta WA, Citcall, Google Maps, Gemini, Cloudflare R2)
- `crates/modules/*` — 7 modul domain terisolasi (`identity`, `partner`, `catalog_pricing`, `orders_dispatch`, `realtime_comms`, `ledger_payments`, `trust_ops`)
- `migrations/` — Skema SQLx PostgreSQL + PostGIS (dikerjakan di `E0-3`)

## Menjalankan Lokal (Biaya Rp0)
1. Salin environment:
   ```powershell
   Copy-Item .env.example .env
   ```
2. Nyalakan PostgreSQL (+ PostGIS) & Redis lokal:
   ```powershell
   docker compose up -d
   ```
3. Jalankan server API:
   ```powershell
   cargo run -p mintol-api
   ```
4. Cek health endpoint:
   - `GET http://localhost:3100/health`
   - `GET http://localhost:3100/health/ready`

## Quality Checks
```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
```
