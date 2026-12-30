# Dokumentasi Modul `identity` (`E1-1`)

Modul `identity` (`crates/modules/identity/`) mengelola seluruh siklus autentikasi, keamanan akun, sesi perangkat, dan kepatuhan UU PDP di atas schema PostgreSQL `identity.*` dan Redis 7.

---

## Ringkasan Endpoint (`/v1`)

| Endpoint | Auth | Fungsi Utama |
|---|---|---|
| `POST /v1/auth/otp/request` | Publik | Normalisasi HP Indonesia (`+628...`), cek *device integrity*, cek Redis rate-limit 3 lapis (`IP`, `Phone`, `DeviceId`) + jeda resend progresif (`60s -> 5m -> 30m`), simpan hash HMAC-SHA256 OTP (`TTL 5 menit`), dan kirim lewat `OtpSender`. |
| `POST /v1/auth/otp/verify` | Publik | Verifikasi OTP (maks **5× salah** lalu challenge hangus), upsert `identity.accounts`, terbitkan **JWT `EdDSA` (15 menit)** + **Refresh Token opaque 256-bit (30 hari)** dengan `family_id`. |
| `POST /v1/auth/refresh` | Publik | Rotasi refresh token atomik; jika token yang sudah dipakai (*revoked*) dikirim ulang (*reuse attack*), **seluruh sesi dalam `family_id` langsung dicabut (`401`)**. |
| `POST /v1/auth/logout` | Bearer JWT | Mencabut seluruh sesi dalam `family_id` milik refresh token yang dikirim. |
| `GET /v1/me` | Bearer JWT | Mengambil profil akun (`id`, `phone_e164`, `name`, `role`, `has_pin`). |
| `PATCH /v1/me` | Bearer JWT | Memperbarui nama tampilan pengguna (`1..=80` karakter). |
| `DELETE /v1/me` | Bearer JWT | **Hapus / Anonimkan Akun (UU PDP):** mengubah `phone_e164` menjadi `deleted:<uuid>`, menghapus nama, mencabut semua refresh token, serta menghapus perangkat & PIN dalam 1 transaksi. |
| `GET /v1/pin`, `POST /v1/pin` | Bearer JWT | Mengecek status atau mengatur PIN 6 digit dengan hashing **Argon2id**. |
| `POST /v1/pin/login` | Bearer JWT | Memverifikasi PIN 6 digit; **5× salah berturut-turut** mengunci akun selama **15 menit** (`429 RATE_LIMITED`). |
| `GET /v1/consents`, `POST /v1/consents`, `DELETE /v1/consents/{kind}` | Bearer JWT | Mencatat, melihat, dan menarik persetujuan UU PDP (`user_consents`). |
| `POST /v1/devices`, `DELETE /v1/devices/{push_token}` | Bearer JWT | Mendaftarkan atau menghapus push token perangkat (`android` / `ios` / `web`). |

---

## Catatan Penting untuk Pengembangan & Integrasi Lintas Modul
- **Fungsi Publik DOMA (`verify_account_pin`):** Modul lain (`partner` saat ubah rekening, `ledger_payments`, dll.) wajib memanggil `identity::verify_account_pin(&pool, account_id, pin)` dan dilarang membaca tabel `identity.account_pins` secara langsung.
- **Mode Lokal & Akun Demo Toko:** Set `OTP_SENDER=log` agar kode OTP dicetak ke terminal (`Rp0` biaya WA). Nomor yang terdaftar di `DEMO_LOGIN_PHONES` otomatis menggunakan OTP statis `123456`.
- **Pengujian:** Unit test di `crates/modules/identity/src/*` dan **11 integration test** terhadap Postgres + Redis nyata di `crates/modules/identity/tests/identity_integration.rs` (`cargo test --workspace -- --ignored`).

## Login Admin
`audience: "admin"` hanya berlaku untuk nomor ber-role `SUPERADMIN`, `FINANCE`, `OPS_MITRA`, atau `CS`.
Nomor lain mendapat balasan yang sama tetapi tidak dikirimi OTP. SUPERADMIN pertama dibuat dari `SUPERADMIN_PHONE`.
