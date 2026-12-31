# Kesiapan melayani aplikasi Mintol

Aplikasi (`Krayo-app`) memanggil **161** alamat di bawah `/app/...`. Server ini melayani **26** di
antaranya, jadi pelanggan sudah bisa masuk dan mengatur akun tetapi **belum bisa memesan**. Untuk
mencoba aplikasi seutuhnya, pakai `krayo-api`. Dihitung dari kode kedua repo pada 31 Desember 2026.

## Sudah dilayani

Masuk dengan OTP atau PIN, persetujuan, profil, PIN, alamat tersimpan, wilayah, daftar layanan dan
harga, pengaturan aplikasi, dan hapus akun. Daftarnya di [API-IDENTITY.md](API-IDENTITY.md). Dicoba dengan aplikasi pelanggan
versi web: masuk, setuju ketentuan, buat PIN, simpan alamat, keluar, masuk dengan PIN, hapus akun.

## Belum dibuat, urut dari yang menghalangi pesanan

1. **Pesanan:** beranda, pilihan jadwal, buat dan pantau pesanan, bayar,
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

## Aturan uang mengikuti krayo-api

Diputuskan pemilik 31 Desember 2026: `krayo-api` menjadi acuan angka, server ini tetap Rust.
Harga jasa, biaya layanan, komisi, pesanan minimal, biaya tambahan, biaya batal, dan batas promo sudah sama.

Yang masih beda, dikerjakan bersama bagiannya:

- **Kompensasi keselamatan:** nominalnya sama Rp30.000. `krayo-api` mengambilnya dari uang pelanggan
  yang ditahan dan juga berlaku saat pekerjaan berjalan; di sini ditanggung Mintol dan hanya
  berlaku saat menuju lokasi atau sudah tiba.
- **Promo:** `krayo-api` juga mengecilkan potongan sesuai sisa jatah nomor HP; di sini ditolak.
- **Tip:** `krayo-api` memakai pilihan Rp5.000, Rp10.000, Rp20.000; di sini bebas mulai Rp5.000.
- **Pesanan kembar:** `krayo-api` menolak pesanan yang sama persis dua kali; di sini belum.

## Syarat pindah ke produksi

1. Alamat di atas selesai, atau aplikasinya diubah ke `/v1`, dan diuji dengan aplikasi sungguhan.
2. Alur DOKU (QRIS/VA, Kirim DOKU, DOKU Wallet) lulus di sandbox DOKU.
3. Langkah di [GO-LIVE.md](GO-LIVE.md) selesai.
