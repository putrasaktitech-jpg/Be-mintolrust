# Background Worker, Priority Outbox & AI Gemini (`mintol-worker` / `trust_ops` — `E2-4`)

Binary `mintol-worker` dan layanan AI `trust_ops` menangani eksekusi tugas latar berbasis *Transactional Outbox*, verifikasi foto bukti kerja (*AI Proof Judge*), konsultasi diagnosa keluhan pelanggan (Gemini Flash-Lite dengan fallback aturan), serta sweeper & pembersihan retensi UU PDP.

## Komponen Inti

1. **Antrean Prioritas 4 Kelas (`trust_ops.outbox_events`)**:
   - Worker mengklaim job memakai `FOR UPDATE SKIP LOCKED` dengan urutan mutlak:
     `CRITICAL` (`ORDER_ASSIGNED`, `PAYMENT_SETTLED`, `AI_PROOF_CHECK`) -> `HIGH` (`ORDER_CREATED`, `PAYOUT_SETTLED`) -> `NORMAL` -> `LOW`.
   - Kegagalan memicu exponential backoff (`attempts * 15 detik`) hingga maksimal 5 percobaan sebelum dipindah ke status `DEAD`.
2. **AI Vision Proof Judge & Customer Diagnosis (`ResilientAiProvider`)**:
   - Menggunakan Google **Gemini Flash-Lite** (timeout 5 detik, JSON mode).
   - Otomatis jatuh ke `RuleBasedAiFallback` (Rp0, deterministik) bila API key kosong, timeout, atau kuota habis.
   - `POST /v1/customer/diagnosis`: mencatat percakapan di `trust_ops.diagnosis_sessions` dengan batas **maksimal 2 giliran AI** (`remaining_turns`) sebelum mengembalikan `prefill_json` order.
3. **Sweeper & Retensi UU PDP (`mintol-worker` cron setiap 60 detik)**:
   - `expire_stale_searching_orders`: mengubah order `SEARCHING` yang melewati `search_expires_at` menjadi `EXPIRED` beserta penawaran `PENDING`-nya.
   - `purge_expired_otps_and_sessions`: menghapus tantangan OTP > 7 hari dan refresh token dicabut/kedaluwarsa > 30 hari.
   - `purge_old_personal_data`: chat 183 hari, percakapan diagnosa 90 hari, nama dan alamat pada pesanan 365 hari setelah selesai, posisi mitra yang offline, foto SKCK 7 hari setelah disetujui, dan berkas pendaftaran 30 hari setelah ditolak. Angkanya sama dengan Kebijakan Privasi; ubah keduanya bersamaan.
