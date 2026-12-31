-- Kode kecamatan contoh diganti dari BPS ke Kemendagri, sama dengan kode yang dikirim aplikasi.
ALTER TABLE catalog_pricing.wilayah_districts RENAME COLUMN bps_code TO code;

UPDATE catalog_pricing.wilayah_districts AS w
SET code = m.new_code
FROM (VALUES
    ('3171010', '31.74.07'),
    ('3171070', '31.74.01'),
    ('3173020', '31.71.06'),
    ('3275021', '32.75.04'),
    ('3276030', '32.76.01'),
    ('3674040', '36.74.01')
) AS m(old_code, new_code)
WHERE w.code = m.old_code;
