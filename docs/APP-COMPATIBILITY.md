# Kesiapan melayani aplikasi Mintol

Aplikasi (`Krayo-app`) memanggil **159** alamat di bawah `/app/...`. Server ini melayani **55** di
antaranya: pelanggan sudah bisa memesan dan memantau pesanannya, tetapi **aplikasi mitra belum bisa
menerima pekerjaan**. Untuk mencoba aplikasi seutuhnya, pakai `krayo-api`. Dihitung dari kode kedua repo pada 31 Desember 2026.

## Sudah dilayani

Masuk dengan OTP atau PIN, persetujuan, profil, PIN, alamat tersimpan, wilayah, daftar layanan dan
harga, pengaturan aplikasi, dan hapus akun. Daftarnya di [API-IDENTITY.md](API-IDENTITY.md). Dicoba dengan aplikasi pelanggan
versi web: masuk, setuju ketentuan, buat PIN, simpan alamat, keluar, masuk dengan PIN, hapus akun.

Pesanan pelanggan: beranda, perkiraan harga, pilihan jadwal, buat, pantau, ganti jadwal, batal, jawab
biaya tambahan, tagihan, konfirmasi selesai, penilaian, bukti bayar, bagikan kunjungan, chat,
notifikasi, unggah foto, serta cari alamat dan rute. Bentuknya di [API-ORDERS.md](API-ORDERS.md).
Dicoba dengan aplikasi pelanggan versi web sampai pesanan mencari mitra; langkah sesudahnya baru diuji
lewat tes integrasi.

Yang ditolak dengan pesan jelas karena fiturnya belum ada: poin, pesan bareng, dan tip.

## Belum dibuat, urut dari yang menghalangi pesanan

1. **Mitra:** pendaftaran, daftar dan detail pekerjaan, ringkasan, profil, pencairan atas permintaan,
   penalti dan banding, mutu, sertifikat, QRIS di tempat, dan hapus akun mitra beserta foto KTP.
2. **Setelah pekerjaan:** laporan kerusakan, alur garansi lengkap, bantuan, laporan penipu.
3. **Pertumbuhan:** Plus, poin dan rujukan, promo, langganan rutin, grup keluarga, favorit,
   barang di rumah, lanjutan diagnosis, kabar mitra.

Pengingat terjadwal (kunjungan besok, waktunya berangkat, tagihan belum dibayar) juga belum dikirim.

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

## Rencana bagian mitra (belum dibuat)

Acuan: `krayo-api/src/orders/orders.service.ts`. Rute `/mitra/...` untuk alur kerja belum ada,
jadi aplikasi mitra belum bisa menerima dan mengerjakan pesanan lewat backend ini.

Aturan inti ditaruh di `orders_dispatch` dan dipakai bersama oleh `/v1` dan `/app`, supaya
`/v1` tidak bisa melewati pemeriksaan GPS dan foto. Beda dengan `/v1` sekarang:

| Bagian | Aturan krayo-api | `/v1` sekarang |
|---|---|---|
| Terima tawaran | Satu pekerjaan sampai pesanan pertama selesai; jadwal tidak boleh bentrok | Belum diperiksa |
| Tiba | GPS paling jauh 500 m, GPS palsu ditolak | Belum diperiksa |
| Mulai kerja | Boleh dari `ON_THE_WAY` atau `ARRIVED`; 5 kode salah dikunci 5 menit | Hanya dari `ARRIVED`; dikunci 10 menit |
| Selesai kerja | Foto sebelum dan sesudah wajib bila `needs_photos` | Perlu disamakan |
| Biaya tambahan | Maksimal 10, yang ditarik tidak dihitung | Yang ditarik ikut dihitung |
| Batal demi keamanan | Boleh sampai `IN_PROGRESS`; kompensasi maks. Rp30.000 dari dana tertahan pelanggan | Hanya `ON_THE_WAY`/`ARRIVED`; dibayar Mintol |

Urutan kerja: online, selfie, lokasi, tawaran, dan pekerjaan sampai lunas; lalu ringkasan dan
saldo; lalu pendaftaran, mutu, dan pencairan; terakhir garansi, kerusakan, dan bantuan.
