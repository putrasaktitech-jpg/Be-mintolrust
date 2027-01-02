# Kesiapan melayani aplikasi Mintol

Aplikasi (`Krayo-app`) memanggil **161** alamat di bawah `/app/...`. Server ini melayani **138** di
antaranya: pelanggan bisa memesan dan memantau; mitra bisa mendaftar, membuktikan keahlian, menerima
dan mengerjakan pesanan, serta menarik saldo. Untuk mencoba aplikasi seutuhnya, pakai `krayo-api`. Dihitung dari kode kedua repo pada 2 Januari 2027.

## Sudah dilayani

Masuk dengan OTP atau PIN, persetujuan, profil, PIN, alamat tersimpan, wilayah, daftar layanan dan
harga, pengaturan aplikasi, dan hapus akun. Daftarnya di [API-IDENTITY.md](API-IDENTITY.md). Dicoba dengan aplikasi pelanggan
versi web: masuk, setuju ketentuan, buat PIN, simpan alamat, keluar, masuk dengan PIN, hapus akun.

Pesanan pelanggan: beranda, perkiraan harga, pilihan jadwal, buat, pantau, ganti jadwal, batal, jawab
biaya tambahan, tagihan, konfirmasi selesai, penilaian, bukti bayar, bagikan kunjungan, chat,
notifikasi, unggah foto, serta cari alamat dan rute. Bentuknya di [API-ORDERS.md](API-ORDERS.md).
Dicoba dengan aplikasi pelanggan versi web pada 2 Januari 2027: satu pesanan segera dengan promo, dari
pesan sampai lunas dan penilaian. Pembayarannya notifikasi tiruan, bukan DOKU. Jadwal, batal, chat, dan
biaya tambahan baru diuji lewat tes integrasi.

Pekerjaan mitra: online, selfie, posisi, tawaran, daftar dan detail pekerjaan, tahap kerja, foto
bukti, biaya tambahan, QRIS di HP mitra, pengingat bayar, lepas pekerjaan, pelanggan tidak ada,
batal demi keamanan, tandai pelanggan, ringkasan, saldo, dan tarik saldo. Dicoba dengan aplikasi mitra versi web: terima tawaran,
berangkat, kode mulai, foto sebelum dan sesudah, selesai, lalu upah masuk dompet. Sisanya baru diuji
lewat tes integrasi.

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

Langganan rutin, catatan rumah, asisten, promo, poin, ajak teman, dan pesan bareng juga baru diuji lewat
tes integrasi.

## Yang tidak dilayani

- **Tip** ditolak dengan pesan jelas, sama seperti `krayo-api` saat memakai DOKU sungguhan.
- **Mintol Plus** dijawab "belum dijual".
- **Saldo Mintol** (`/customer/wallet` dan isi saldonya): tidak dipanggil selama `walletEnabled` mati.

Halaman `/legal/privasi`, `/legal/ketentuan`, `/legal/mitra`, dan `/legal/hapus-akun` dilayani server
ini. Isinya disesuaikan dengan yang benar-benar dilakukan di sini (tanpa Saldo Mintol dan kartu), jadi
berbeda dari `krayo-api`. Belum diperiksa ahli hukum.

Kartu, transfer, QRIS, dan isi saldo di bawah `/app/customer/doku-wallet` adalah simulasi lama dan
tidak perlu dipindahkan: Embedded Wallet DOKU tidak dipakai lewat jalur itu.

## Aturan uang mengikuti krayo-api

Diputuskan pemilik 31 Desember 2026: `krayo-api` menjadi acuan angka, server ini tetap Rust.
Harga jasa, biaya layanan, komisi, pesanan minimal, biaya tambahan, biaya batal, dan batas promo sudah sama.

Yang masih beda:

- **Promo:** biaya DOKU selalu diperkirakan seperti VA (Rp4.995); `krayo-api` memakai tarif cara bayar yang
  dipilih, jadi potongan di jasa kecil bisa berbeda beberapa ribu rupiah.
- **Tip:** `krayo-api` memakai pilihan Rp5.000, Rp10.000, Rp20.000; di sini bebas mulai Rp5.000.
- **Pesan bareng:** di sini mitra hanya otomatis memegang rumah yang jasanya memang bisa ia kerjakan;
  `krayo-api` memberinya semua rumah di grup.

## Syarat pindah ke produksi

1. Alamat di atas selesai, atau aplikasinya diubah ke `/v1`, dan diuji dengan aplikasi sungguhan.
2. Alur DOKU (QRIS/VA, Kirim DOKU, DOKU Wallet) lulus di sandbox DOKU.
3. Langkah di [GO-LIVE.md](GO-LIVE.md) selesai.
