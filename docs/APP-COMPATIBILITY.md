# Kesiapan melayani aplikasi Mintol

Aplikasi (`Krayo-app`) memanggil **161** alamat di bawah `/app/...`. Server ini melayani **113** di
antaranya: pelanggan bisa memesan dan memantau; mitra bisa mendaftar, membuktikan keahlian, menerima
dan mengerjakan pesanan, serta menarik saldo. Untuk mencoba aplikasi seutuhnya, pakai `krayo-api`. Dihitung dari kode kedua repo pada 2 Januari 2027.

## Sudah dilayani

Masuk dengan OTP atau PIN, persetujuan, profil, PIN, alamat tersimpan, wilayah, daftar layanan dan
harga, pengaturan aplikasi, dan hapus akun. Daftarnya di [API-IDENTITY.md](API-IDENTITY.md). Dicoba dengan aplikasi pelanggan
versi web: masuk, setuju ketentuan, buat PIN, simpan alamat, keluar, masuk dengan PIN, hapus akun.

Pesanan pelanggan: beranda, perkiraan harga, pilihan jadwal, buat, pantau, ganti jadwal, batal, jawab
biaya tambahan, tagihan, konfirmasi selesai, penilaian, bukti bayar, bagikan kunjungan, chat,
notifikasi, unggah foto, serta cari alamat dan rute. Bentuknya di [API-ORDERS.md](API-ORDERS.md).
Dicoba dengan aplikasi pelanggan versi web sampai pesanan mencari mitra; langkah sesudahnya baru diuji
lewat tes integrasi.

Pekerjaan mitra: online, selfie, posisi, tawaran, daftar dan detail pekerjaan, tahap kerja, foto
bukti, biaya tambahan, QRIS di HP mitra, pengingat bayar, lepas pekerjaan, pelanggan tidak ada,
batal demi keamanan, tandai pelanggan, ringkasan, saldo, dan tarik saldo. Baru diuji lewat tes integrasi, belum dengan aplikasi mitra.

Data mitra: berkas pendaftaran, SKCK, S&K, wilayah dan jadwal, layanan, rekening, kabar dari tim,
profil yang dilihat pelanggan, dan mitra favorit. Baru diuji lewat tes integrasi. Petunjuk harga suku
cadang (`/mitra/prices/hint`) selalu kosong karena belum ada tempat melaporkannya.

Keahlian mitra: video pembuktian, izin, saklar jasa, sertifikat, skor mutu, materi ulang, sanksi jasa,
dan jeda tawaran beserta keberatannya. Baru diuji lewat tes integrasi. Tiga hal berbeda dari `krayo-api`:

- **Semua video diperiksa manusia.** Belum ada penilai otomatis, jadi tim harus membuka antreannya
  setiap hari lewat `/v1/admin/skill-videos`.
- **Lama video memakai angka dari aplikasi.** Pemeriksa perlu memastikan videonya utuh.
- **Materi dan kuis tidak dibuat.** Layarnya ada di aplikasi, tetapi tidak bisa dibuka dari mana pun.

Setelah pekerjaan: klaim garansi dari laporan sampai konfirmasi, laporan kerusakan dengan ganti rugi
maksimal Rp1.000.000, bantuan dengan balasan, dan laporan "yang datang orang lain". Baru diuji lewat
tes integrasi. Tim perlu membuka antreannya setiap hari lewat `/v1/admin/...`, lihat
[API-ORDERS.md](API-ORDERS.md). Ganti rugi masuk antrean refund dan ditransfer oleh tim, bukan otomatis.

Yang ditolak dengan pesan jelas karena fiturnya belum ada: poin, pesan bareng, dan tip.

## Belum dibuat, urut dari yang menghalangi pesanan

1. **Mitra:** hapus akun sendiri beserta foto KTP. Sekarang diarahkan ke Bantuan.
2. **Pertumbuhan:** Plus, poin dan rujukan, promo, langganan rutin, grup keluarga,
   barang di rumah, lanjutan diagnosis.

Pengingat terjadwal (kunjungan besok, waktunya berangkat, tagihan belum dibayar) juga belum dikirim.

Aplikasi juga membuka halaman `/legal/privasi`, `/legal/ketentuan`, dan `/legal/mitra` dari server
yang sama; halaman itu belum ada di sini.

Kartu, transfer, QRIS, dan isi saldo di bawah `/app/customer/doku-wallet` adalah simulasi lama dan
tidak perlu dipindahkan: Embedded Wallet DOKU tidak dipakai lewat jalur itu.

## Aturan uang mengikuti krayo-api

Diputuskan pemilik 31 Desember 2026: `krayo-api` menjadi acuan angka, server ini tetap Rust.
Harga jasa, biaya layanan, komisi, pesanan minimal, biaya tambahan, biaya batal, dan batas promo sudah sama.

Yang masih beda, dikerjakan bersama bagiannya:

- **Promo:** `krayo-api` juga mengecilkan potongan sesuai sisa jatah nomor HP; di sini ditolak.
- **Tip:** `krayo-api` memakai pilihan Rp5.000, Rp10.000, Rp20.000; di sini bebas mulai Rp5.000.
- **Pesanan kembar:** `krayo-api` menolak pesanan yang sama persis dua kali; di sini belum.

## Syarat pindah ke produksi

1. Alamat di atas selesai, atau aplikasinya diubah ke `/v1`, dan diuji dengan aplikasi sungguhan.
2. Alur DOKU (QRIS/VA, Kirim DOKU, DOKU Wallet) lulus di sandbox DOKU.
3. Langkah di [GO-LIVE.md](GO-LIVE.md) selesai.
