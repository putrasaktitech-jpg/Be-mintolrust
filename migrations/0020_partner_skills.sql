-- Domain: partner. Uji keahlian lewat satu video yang diperiksa admin, mutu per jasa, dan jeda tawaran.

ALTER TABLE partner.mitra_qualifications
    ADD COLUMN license_media_id UUID,
    ADD COLUMN certificate_issued_at TIMESTAMPTZ;

CREATE TABLE partner.skill_videos (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    mitra_id            UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    menu_id             TEXT NOT NULL,
    mode                TEXT NOT NULL CHECK (mode IN ('initial', 'tool_addon_20s', 'demo_type_b')),
    target_service      TEXT,
    opening_phrase      TEXT NOT NULL,
    consent_version     TEXT NOT NULL,
    consent_text        TEXT NOT NULL,
    -- Terisi hanya bila mitra membaca pernyataannya di video ini.
    pledge_version      TEXT,
    pledge_text         TEXT,
    pledge_confirmed_at TIMESTAMPTZ,
    sim_media_id        UUID,
    stnk_media_id       UUID,
    vehicle_plate       TEXT,
    status              TEXT NOT NULL DEFAULT 'IN_PROGRESS'
                        CHECK (status IN ('IN_PROGRESS', 'NEEDS_REVIEW', 'PASSED', 'FAILED', 'EXPIRED')),
    expires_at          TIMESTAMPTZ NOT NULL,
    media_id            UUID,
    video_sha256        TEXT,
    duration_sec        INT,
    allows_ai_training  BOOLEAN NOT NULL DEFAULT FALSE,
    device_id           TEXT,
    lat                 DOUBLE PRECISION,
    lng                 DOUBLE PRECISION,
    is_location_mocked  BOOLEAN NOT NULL DEFAULT FALSE,
    submitted_at        TIMESTAMPTZ,
    approved_services   TEXT[] NOT NULL DEFAULT '{}',
    reason              TEXT,
    retry_after         TIMESTAMPTZ,
    reviewed_by         UUID,
    reviewed_at         TIMESTAMPTZ,
    purged_at           TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_skill_videos_mitra ON partner.skill_videos(mitra_id, menu_id, created_at DESC);
CREATE INDEX idx_skill_videos_review ON partner.skill_videos(submitted_at) WHERE status = 'NEEDS_REVIEW';

-- 0 = bersih, 1 = peringatan, 2 = perlu video ulang, 3 = jeda sementara, 4 = menunggu keputusan admin.
ALTER TABLE partner.mitra_services
    ADD COLUMN quality_level INT NOT NULL DEFAULT 0 CHECK (quality_level BETWEEN 0 AND 4),
    ADD COLUMN quality_reset_at TIMESTAMPTZ,
    ADD COLUMN last_retest_at TIMESTAMPTZ,
    ADD COLUMN last_pause_at TIMESTAMPTZ;

ALTER TABLE partner.mitras
    ADD COLUMN offer_pause_until TIMESTAMPTZ,
    ADD COLUMN offer_stats_since TIMESTAMPTZ;

CREATE TABLE partner.offer_penalties (
    id                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    mitra_id           UUID NOT NULL REFERENCES partner.mitras(id) ON DELETE CASCADE,
    level              INT NOT NULL CHECK (level BETWEEN 1 AND 4),
    reason             TEXT NOT NULL,
    paused_until       TIMESTAMPTZ NOT NULL,
    appeal_status      TEXT NOT NULL DEFAULT 'NONE'
                       CHECK (appeal_status IN ('NONE', 'PENDING', 'APPROVED', 'REJECTED')),
    appeal_note        TEXT,
    review_note        TEXT,
    reviewed_by        UUID,
    reviewed_at        TIMESTAMPTZ,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_offer_penalties_mitra ON partner.offer_penalties(mitra_id, created_at DESC);
