# Kesiapan melayani aplikasi Mintol

Aplikasi (`Krayo-app`) belum bisa memakai server ini. Untuk mencoba aplikasi, pakai `krayo-api`.
Dihitung dari kode kedua repo pada 31 Desember 2026.

- Aplikasi memanggil **161** alamat di bawah `/app/...`; server ini melayani `/v1/...`.
- **49** alamat sudah punya pasangan dengan nama yang sama, tetapi bentuk datanya belum disamakan
  (aplikasi memakai `camelCase`, server ini `snake_case`).
- **112** alamat belum punya pasangan yang sama. Sebagian ada dengan bentuk lain (`/mitra/work`
  memuat daftar pekerjaan, `/uploads/presign` menggantikan `/uploads`), selebihnya belum dibuat.

## Belum dibuat, urut dari yang menghalangi pesanan

1. **Data akun dan pesanan:** profil, alamat tersimpan, wilayah bertingkat, pilihan jadwal, layanan
   untuk pelanggan, bukti bayar, konfirmasi selesai, berbagi pesanan, reset PIN.
2. **Mitra:** daftar dan detail pekerjaan, ringkasan, profil, pencairan atas permintaan, penalti dan
   banding, mutu, sertifikat, QRIS di tempat.
3. **Setelah pekerjaan:** laporan kerusakan, alur garansi lengkap, bantuan, laporan penipu.
4. **Pertumbuhan:** Plus, poin dan rujukan, promo, langganan rutin, grup keluarga, favorit, beranda,
   barang di rumah, lanjutan diagnosis, kabar mitra.

Kartu, transfer, QRIS, dan isi saldo di bawah `/app/customer/doku-wallet` adalah simulasi lama dan
tidak perlu dipindahkan: Embedded Wallet DOKU tidak dipakai lewat jalur itu.

## Syarat pindah ke produksi

1. Alamat di atas selesai, atau aplikasinya diubah ke `/v1`, dan diuji dengan aplikasi sungguhan.
2. Alur DOKU (QRIS/VA, Kirim DOKU, DOKU Wallet) lulus di sandbox DOKU.
3. Langkah di [GO-LIVE.md](GO-LIVE.md) selesai.
