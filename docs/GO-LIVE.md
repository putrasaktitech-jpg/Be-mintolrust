# Panduan Go-Live Production

Kode sudah siap; yang dibutuhkan tinggal akun dan kredensial. Isi variabel di bawah pada server,
lalu jalankan `mintol-api` dan `mintol-worker`. Bila ada yang kurang, aplikasi menolak menyala dan
menyebutkan persis variabel mana yang harus diisi.

## 1. Pembayaran pelanggan (DOKU Checkout) — wajib

| Variabel | Dari mana |
|---|---|
| `APP_ENV=production` | diketik apa adanya |
| `DOKU_ENV=production` | diketik apa adanya |
| `DOKU_CLIENT_ID` | Dashboard DOKU production, menu API Keys |
| `DOKU_SECRET_KEY` | Dashboard DOKU production, menu API Keys |

Di dashboard DOKU, untuk setiap kanal yang aktif (QRIS dan Virtual Account), isi Notification URL:
`https://DOMAIN-API/v1/webhooks/doku`. Bila reverse proxy mengubah path-nya, isi
`DOKU_NOTIFICATION_PATH` dengan path yang terdaftar di DOKU, karena path ikut ditandatangani.

## 2. Pencairan saldo mitra (Kirim DOKU) — boleh menyusul

Butuh layanan Kirim DOKU yang sudah disetujui DOKU. Tanpa data ini pembayaran pelanggan tetap jalan
dan tombol pencairan menolak dengan pesan yang jelas.

| Variabel | Isi |
|---|---|
| `DOKU_PRIVATE_KEY_PEM` | Kunci privat RSA merchant; baris baru boleh ditulis `\n` |
| `DOKU_SENDER_NAME` | Nama pengirim (perusahaan atau pemilik) |
| `DOKU_SENDER_PHONE` | Nomor akun Kirim DOKU, format `628...` |
| `DOKU_SENDER_ID_NUMBER` | Nomor identitas pengirim |
| `DOKU_SENDER_ID_TYPE` | `KTP` (default) |

Membuat pasangan kunci, lalu unggah `doku-public.pem` ke dashboard DOKU:

```bash
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out doku-private.pem
openssl rsa -in doku-private.pem -pubout -out doku-public.pem
```

Isi saldo Kirim DOKU sebelum memproses batch pencairan.

### Bayar dari DOKU Wallet (Embedded Wallet) — boleh menyusul

Biarkan mati sampai alurnya lulus di sandbox DOKU. Aplikasi menolak menyala bila isinya setengah.

| Variabel | Isi |
|---|---|
| `DOKU_EMBEDDED_WALLET` | `true` untuk menyalakan |
| `DOKU_PRIVATE_KEY_PEM` | Kunci yang sama dengan di atas |
| `DOKU_PUBLIC_URL` | Alamat publik API ini, `https://...` |
| `DOKU_WALLET_APP_URL` | Tautan pembuka aplikasi (default `krayo://saldo`) |
| `DOKU_WALLET_AES_KEY` | Hanya bila DOKU memberi kunci selain Secret Key |
| `DOKU_WALLET_AMOUNT_OBJECT` | `true` hanya bila DOKU menolak nominal berbentuk teks |

Mematikannya lagi mengembalikan order yang berjalan ke QRIS/VA. Pastikan dulu tidak ada baris
`ledger_payments.wallet_holds` dengan `op` terisi, karena hasilnya tidak diperiksa selama fitur mati.

## 3. Kredensial lain yang wajib

| Variabel | Kegunaan |
|---|---|
| `DATABASE_URL`, `REDIS_URL` | PostgreSQL 16 + PostGIS, Redis 7 |
| `JWT_PRIVATE_KEY_PEM`, `JWT_PUBLIC_KEY_PEM` | Kunci Ed25519 untuk sesi login |
| `OTP_PEPPER`, `NIK_ENCRYPTION_SECRET` | Teks acak panjang; `NIK_ENCRYPTION_SECRET` tidak boleh hilang/berubah |
| `OTP_SENDER=wa_meta`, `WA_PHONE_NUMBER_ID`, `WA_CLOUD_TOKEN` | OTP lewat WhatsApp |
| `R2_ENDPOINT`, `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY` | Foto dan dokumen |
| `API_CO_ID_KEY` | e-KYC mitra |
| `GMAPS_API_KEY` | Peta dan alamat |
| `LEGAL_ENTITY`, `LEGAL_ADDRESS`, `LEGAL_CONTACT` | Nama badan usaha, alamat kantor, dan kontak di dokumen hukum dan kwitansi |
| `LEGAL_DPO_EMAIL` | Email pelindungan data; opsional, bawaan `LEGAL_CONTACT` |
| `SUPERADMIN_PHONE` | Nomor pemilik; otomatis menjadi SUPERADMIN |

`DEMO_LOGIN_PHONES` wajib kosong. Opsional: `CITCALL_API_KEY` (cadangan OTP), `GEMINI_API_KEY`,
notifikasi push (`PUSH_SENDER=expo`, boleh ditambah `EXPO_ACCESS_TOKEN`; atau `FCM_ENDPOINT` +
`FCM_AUTH_TOKEN`), dan `LEGAL_ENTITY` + `LEGAL_CONTACT` yang tercetak di bukti bayar.

`mintol-worker` memerlukan `DATABASE_URL` dan `REDIS_URL` yang sama dengan `mintol-api`, karena
notifikasi dikirim dari sana. Pencarian alamat dan rute memakai layanan umum Photon dan OSRM yang
gratis tetapi tanpa jaminan; untuk lalu lintas ramai, pasang sendiri lalu isi `PHOTON_BASE_URL` dan
`OSRM_BASE_URL`.

```bash
openssl genpkey -algorithm ed25519 -out jwt-private.pem
openssl pkey -in jwt-private.pem -pubout -out jwt-public.pem
openssl rand -hex 32   # untuk OTP_PEPPER dan NIK_ENCRYPTION_SECRET
```

## 4. Akun staf keuangan

SUPERADMIN login memakai `audience: "admin"`. Menambah staf keuangan:

```sql
INSERT INTO identity.accounts (phone_e164, role) VALUES ('+628...', 'FINANCE')
ON CONFLICT (phone_e164) DO UPDATE SET role = 'FINANCE';
```

## 5. Uji pertama dengan uang asli

1. `GET /health/ready` menjawab `ready`; log API tidak menyebut simulator.
2. Buat satu order kecil, bayar lewat QRIS, pastikan status menjadi `COMPLETED`.
3. Matikan Notification URL sebentar dan bayar satu order lagi: worker harus membukukannya sendiri
   dalam beberapa menit.
4. Cairkan saldo satu mitra, cocokkan dengan dashboard DOKU.
5. `GET /v1/admin/reconciliation` harus `healthy: true`.

## 6. Rutinitas keuangan

- **Harian:** cek rekonsiliasi. Bila `open_refunds_count > 0`, transfer balik uangnya lalu tandai
  selesai lewat `/v1/admin/refunds/{id}/complete`.
- **Setelah dana DOKU masuk rekening:** catat lewat `/v1/admin/settlements`.
- **Pencairan berstatus `SENT` lebih dari sehari:** cek dashboard DOKU, putuskan lewat
  `/v1/admin/payout-items/{id}/resolve`. Jangan pernah transfer manual sebelum statusnya pasti.
