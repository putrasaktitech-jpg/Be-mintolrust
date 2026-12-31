-- Catatan mitra saat menjawab klaim garansi; tampil ke pelanggan.
ALTER TABLE orders_dispatch.warranty_claims
    ADD COLUMN mitra_note TEXT;
