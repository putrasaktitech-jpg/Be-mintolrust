# Dokumentasi Modul `identity` (`E1-1`)

Modul `identity` (`crates/modules/identity/`) mengelola seluruh siklus autentikasi, keamanan akun, sesi perangkat, dan kepatuhan UU PDP di atas schema PostgreSQL `identity.*` dan Redis 7.

---

## Ringkasan Endpoint (`/v1`)

| Endpoint | Auth | Fungsi Utama |
|---|---|---|
| `POST /v1/auth/otp/request` | Publik | Normalisasi HP Indonesia (`+628...`), cek *device integrity*, cek Redis rate-limit per 10 menit (3× per nomor, 3× per `DeviceId`, 60× per `IP` karena operator seluler membagi satu IP ke banyak HP) + jeda resend progresif per nomor dan aplikasi (`60s -> 5m -> 30m`, hilang setelah kode dipakai atau gagal terkirim), simpan hash HMAC-SHA256 OTP (`TTL 5 menit`), dan kirim lewat `OtpSender`. |
| `POST /v1/auth/otp/verify` | Publik | Verifikasi OTP (maks **5× salah** lalu challenge hangus; jatah dipakai sebelum kode dibandingkan, jadi tebakan bersamaan tidak bisa melewatinya), upsert `identity.accounts`, terbitkan **JWT `EdDSA` (15 menit)** + **Refresh Token opaque 256-bit (30 hari)** dengan `family_id`. |
| `POST /v1/auth/refresh` | Publik | Rotasi refresh token atomik; jika token yang sudah dipakai (*revoked*) dikirim ulang (*reuse attack*), **seluruh sesi dalam `family_id` langsung dicabut (`401`)**. Pengecualian: dalam 10 menit, bila token penggantinya belum pernah dipakai, dianggap balasan hilang karena sinyal dan sesi berlanjut. |
| `POST /v1/auth/logout` | Bearer JWT | Mencabut seluruh sesi dalam `family_id` milik refresh token yang dikirim. |
| `GET /v1/me` | Bearer JWT | Mengambil profil akun (`id`, `phone_e164`, `name`, `role`, `has_pin`). |
| `PATCH /v1/me` | Bearer JWT | Memperbarui nama tampilan pengguna (`1..=80` karakter). |
| `DELETE /v1/me` | Bearer JWT | **Hapus / Anonimkan Akun (UU PDP):** mengubah `phone_e164` menjadi `deleted:<uuid>`, menghapus nama, mencabut semua refresh token, serta menghapus perangkat, PIN, alamat, OTP, chat, notifikasi, tiket bantuan, dan berkas unggahan. Pesanan lama dikosongkan dari nama dan alamat; nominalnya tetap. Untuk mitra, KTP, SKCK, rekening, dan keahliannya ikut dihapus, kecuali video pernyataan (365 hari). Ditolak `409` bila masih ada pesanan atau pekerjaan aktif, garansi atau laporan kerusakan, saldo upah, uang yang belum selesai, atau DOKU Wallet terhubung. Dirangkai di `bins/mintol-api/src/app`. |
| `GET /v1/pin`, `POST /v1/pin` | Bearer JWT | Mengecek status atau mengatur PIN 6 digit dengan hashing **Argon2id**. Mengganti PIN wajib menyertakan `current_pin`; angka sama semua atau berurutan ditolak. |
| `POST /v1/pin/login` | Bearer JWT | Memverifikasi PIN 6 digit; **5× salah berturut-turut** mengunci PIN selama **15 menit**. Kode: `403 PIN_SETUP_REQUIRED` / `PIN_REQUIRED` / `PIN_WRONG`, `423 PIN_LOCKED`. |
| `GET /v1/consents`, `POST /v1/consents`, `DELETE /v1/consents/{kind}` | Bearer JWT | Mencatat, melihat, dan menarik persetujuan UU PDP (`user_consents`). |
| `POST /v1/devices`, `DELETE /v1/devices/{push_token}` | Bearer JWT | Mendaftarkan atau menghapus push token perangkat (`android` / `ios` / `web`). |

---

## Catatan Penting untuk Pengembangan & Integrasi Lintas Modul
- **Fungsi Publik DOMA (`verify_account_pin`):** Modul lain (`partner` saat ubah rekening, `ledger_payments`, dll.) wajib memanggil `identity::verify_account_pin(&pool, account_id, pin)` dan dilarang membaca tabel `identity.account_pins` secara langsung.
- **Mode Lokal & Akun Demo Toko:** Set `OTP_SENDER=log` agar kode OTP dicetak ke terminal (`Rp0` biaya WA). Nomor yang terdaftar di `DEMO_LOGIN_PHONES` otomatis menggunakan OTP statis `123456`.
- **Pengujian:** Unit test di `crates/modules/identity/src/*` dan **14 integration test** terhadap Postgres + Redis nyata di `crates/modules/identity/tests/identity_integration.rs` (`cargo test --workspace -- --ignored`).

## Login Admin
`audience: "admin"` hanya berlaku untuk nomor ber-role `SUPERADMIN`, `FINANCE`, `OPS_MITRA`, atau `CS`.
Nomor lain mendapat balasan yang sama tetapi tidak dikirimi OTP. SUPERADMIN pertama dibuat dari `SUPERADMIN_PHONE`.

## Alamat `/app/...` untuk Aplikasi Mintol
Kode di `bins/mintol-api/src/app/`; bentuk data `camelCase` sama dengan `krayo-api`.

| Endpoint | Auth | Catatan |
|---|---|---|
| `GET /app/config` | Publik | Versi minimum, tautan toko, kontak, dan fitur yang menyala. |
| `GET /app/catalog/provinces`, `/provinces/{code}/regencies`, `/regencies/{code}/districts` | Publik | Seluruh Indonesia, kode Kemendagri (`31.74.01`). |
| `GET /app/catalog/ac-types`, `GET /app/catalog/app-fee` | Publik | `app-fee` memakai angka yang sama dengan `calculate_app_fee`. |
| `POST /app/auth/otp/request`, `/otp/verify`, `/refresh`, `/logout` | Publik | Meminta kode lagi selama jeda membalas sisa detiknya, bukan galat. Aplikasi tidak mengirim `device_id`, jadi pemeriksaan perangkat tidak berlaku di sini. |
| `GET/PATCH/DELETE /app/me` | Bearer JWT | `role` mengikuti aplikasi yang dipakai masuk. |
| `GET/POST /app/pin`, `POST /app/pin/reset` | Bearer JWT | `reset` memakai kode OTP ke nomor akun sendiri. |
| `POST /app/pin/available`, `POST /app/pin/login` | Publik | Hanya untuk HP yang pernah masuk dengan OTP (`identity.trusted_devices`, 180 hari). |
| `GET/POST /app/consents`, `DELETE /app/consents/{kind}` | Bearer JWT | Versi perjanjian di `identity::legal`; naikkan bersamaan dengan dokumen di aplikasi. |
| `POST/DELETE /app/devices` | Bearer JWT | Token notifikasi. |
| `/app/customer/addresses` (`GET/POST`, `PATCH/DELETE /{id}`, `POST /{id}/default`) | Bearer JWT | Maksimal 10 alamat, selalu ada satu alamat utama. |

Alamat `/app/...` lain membalas `404` dengan pesan "Fitur ini belum tersedia."
