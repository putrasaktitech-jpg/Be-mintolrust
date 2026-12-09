-- E0-3: Seed awal idempoten (akun buku besar sistem, sampel wilayah Jabodetabek, layanan V1 awal & feature flags).

-- 1. Akun Buku Besar Sistem (Double-Entry Ledger)
INSERT INTO ledger_payments.ledger_accounts (code, owner_id, account_type) VALUES
    ('ASSET:DOKU_CLEARING', NULL, 'ASSET'),
    ('ASSET:BANK_DISBURSEMENT', NULL, 'ASSET'),
    ('REVENUE:PLATFORM_APP_FEE', NULL, 'REVENUE'),
    ('REVENUE:PARTNER_COMMISSION', NULL, 'REVENUE'),
    ('REVENUE:EXTRAS_COMMISSION', NULL, 'REVENUE'),
    ('RESERVE:WARRANTY_POOL', NULL, 'RESERVE'),
    ('EXPENSE:BIFAST_FEE', NULL, 'EXPENSE'),
    ('EXPENSE:REFUND_FEE', NULL, 'EXPENSE'),
    ('LIABILITY:CUSTOMER_REFUND_PAYABLE', NULL, 'LIABILITY')
ON CONFLICT (code) DO NOTHING;

-- 2. Sampel Wilayah Kecamatan Jabodetabek (untuk pengujian Geo-Matching & Normalizer)
INSERT INTO catalog_pricing.wilayah_districts (bps_code, province, regency, district, normalized_aliases, center_point) VALUES
    ('3171010', 'DKI Jakarta', 'Jakarta Selatan', 'Kebayoran Baru', ARRAY['kebayoran baru', 'kec kebayoran baru', 'kecamatan kebayoran baru'], ST_SetSRID(ST_MakePoint(106.7989, -6.2442), 4326)::geography),
    ('3171070', 'DKI Jakarta', 'Jakarta Selatan', 'Tebet', ARRAY['tebet', 'kec tebet', 'kecamatan tebet'], ST_SetSRID(ST_MakePoint(106.8510, -6.2261), 4326)::geography),
    ('3173020', 'DKI Jakarta', 'Jakarta Pusat', 'Menteng', ARRAY['menteng', 'kec menteng', 'kecamatan menteng'], ST_SetSRID(ST_MakePoint(106.8342, -6.1950), 4326)::geography),
    ('3275021', 'Jawa Barat', 'Kota Bekasi', 'Bekasi Selatan', ARRAY['bekasi selatan', 'kec bekasi selatan', 'kecamatan bekasi selatan'], ST_SetSRID(ST_MakePoint(106.9896, -6.2564), 4326)::geography),
    ('3276030', 'Jawa Barat', 'Kota Depok', 'Pancoran Mas', ARRAY['pancoran mas', 'kec pancoran mas', 'kecamatan pancoran mas'], ST_SetSRID(ST_MakePoint(106.8147, -6.3948), 4326)::geography),
    ('3674040', 'Banten', 'Kota Tangerang Selatan', 'Serpong', ARRAY['serpong', 'kec serpong', 'kecamatan serpong'], ST_SetSRID(ST_MakePoint(106.6694, -6.3007), 4326)::geography)
ON CONFLICT (bps_code) DO NOTHING;

-- 3. Layanan Awal V1 (Cuci AC sebagai tulang punggung V1 + Inspeksi AC)
INSERT INTO catalog_pricing.services (
    code, pillar, category, name, per_unit, is_inspection, supports_destination, requires_same_gender_safety,
    variants_json, intake_schema_json, checklist_schema_json, warranty_days, is_active
) VALUES
(
    'cuci-ac-split',
    'MintolRumah',
    'servis-ac',
    'Cuci AC Split',
    TRUE,
    FALSE,
    FALSE,
    FALSE,
    '[
        {"code": "0.5-1pk", "label": "AC Split 0,5 - 1 PK", "price_rp": 100000},
        {"code": "1.5-2pk", "label": "AC Split 1,5 - 2 PK", "price_rp": 125000}
    ]'::jsonb,
    '[{"key": "keluhan", "label": "Keluhan atau kondisi unit", "type": "text"}]'::jsonb,
    '["Cek suhu awal", "Pasang plastik pelindung", "Cuci evaporator & filter", "Cuci unit outdoor", "Cek kebocoran & suhu akhir"]'::jsonb,
    14,
    TRUE
),
(
    'inspeksi-ac',
    'MintolRumah',
    'servis-ac',
    'Pengecekan & Diagnosa AC',
    FALSE,
    TRUE,
    FALSE,
    FALSE,
    '[{"code": "standard", "label": "Kunjungan Pengecekan AC", "price_rp": 50000}]'::jsonb,
    '[{"key": "gejala", "label": "Gejala kerusakan", "type": "text"}]'::jsonb,
    '["Cek tekanan freon", "Cek arus kompresor", "Cek modul & kebocoran"]'::jsonb,
    7,
    TRUE
)
ON CONFLICT (code) DO NOTHING;

-- 4. Remote Config / Feature Flags Awal V1
INSERT INTO trust_ops.remote_configs (key, value_json) VALUES
    ('v1_feature_flags', '{"v2_wallet_enabled": false, "v2_plus_enabled": false, "v2_rewards_enabled": false, "maintenance_mode": false}'::jsonb),
    ('app_min_version', '{"customer": "1.0.0", "mitra": "1.0.0"}'::jsonb)
ON CONFLICT (key) DO NOTHING;
