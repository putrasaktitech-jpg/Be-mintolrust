# Kesiapan melayani aplikasi Mintol

Aplikasi (`Krayo-app`) memanggil **161** alamat di bawah `/app/...`. Server ini melayani **21** di
antaranya, jadi pelanggan sudah bisa masuk dan mengatur akun tetapi **belum bisa memesan**. Untuk
mencoba aplikasi seutuhnya, pakai `krayo-api`. Dihitung dari kode kedua repo pada 31 Desember 2026.

## Sudah dilayani

Masuk dengan OTP atau PIN, persetujuan, profil, PIN, alamat tersimpan, wilayah, pengaturan aplikasi,
dan hapus akun. Daftarnya di [API-IDENTITY.md](API-IDENTITY.md). Dicoba dengan aplikasi pelanggan
versi web: masuk, setuju ketentuan, buat PIN, simpan alamat, keluar, masuk dengan PIN, hapus akun.

## Belum dibuat, urut dari yang menghalangi pesanan

1. **Pesanan:** layanan untuk pelanggan, beranda, pilihan jadwal, buat dan pantau pesanan, bayar,
   bukti bayar, konfirmasi selesai, berbagi pesanan, notifikasi, chat. Modul `orders_dispatch` dan
   `ledger_payments` sudah punya aturannya di `/v1`; bentuk data untuk aplikasi belum ada.
2. **Mitra:** pendaftaran, daftar dan detail pekerjaan, ringkasan, profil, pencairan atas permintaan,
   penalti dan banding, mutu, sertifikat, QRIS di tempat, dan hapus akun mitra beserta foto KTP.
3. **Setelah pekerjaan:** laporan kerusakan, alur garansi lengkap, bantuan, laporan penipu.
4. **Pertumbuhan:** Plus, poin dan rujukan, promo, langganan rutin, grup keluarga, favorit,
   barang di rumah, lanjutan diagnosis, kabar mitra.

Aplikasi juga membuka halaman `/legal/privasi`, `/legal/ketentuan`, dan `/legal/mitra` dari server
yang sama; halaman itu belum ada di sini.

Kartu, transfer, QRIS, dan isi saldo di bawah `/app/customer/doku-wallet` adalah simulasi lama dan
tidak perlu dipindahkan: Embedded Wallet DOKU tidak dipakai lewat jalur itu.

## Beda yang harus diputuskan sebelum pindah

- **Biaya layanan:** `krayo-api` membulatkan ke ribuan, server ini tidak. Jasa Rp75.000 menjadi
  Rp8.000 di sana dan Rp7.500 di sini. Aplikasi mengikuti angka server lewat `/app/catalog/app-fee`.
- **Kode kecamatan:** alamat pelanggan memakai kode Kemendagri (`31.74.01`), sedangkan enam contoh di
  `catalog_pricing.wilayah_districts` memakai kode BPS (`3171070`). Samakan ke Kemendagri bersama
  bagian pesanan, karena mitra dicocokkan dari kode ini.

## Syarat pindah ke produksi

1. Alamat di atas selesai, atau aplikasinya diubah ke `/v1`, dan diuji dengan aplikasi sungguhan.
2. Alur DOKU (QRIS/VA, Kirim DOKU, DOKU Wallet) lulus di sandbox DOKU.
3. Langkah di [GO-LIVE.md](GO-LIVE.md) selesai.
