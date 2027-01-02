-- Masa simpan data pribadi dan penghapusan akun mitra.

-- DELETING: isinya sudah tidak boleh dibuka, menunggu dihapus dari penyimpanan oleh mintol-worker.
ALTER TABLE trust_ops.media_objects DROP CONSTRAINT media_objects_status_check;
ALTER TABLE trust_ops.media_objects ADD CONSTRAINT media_objects_status_check
    CHECK (status IN ('PENDING_UPLOAD', 'READY', 'REJECTED', 'DELETING'));
CREATE INDEX idx_media_objects_deleting ON trust_ops.media_objects(created_at) WHERE status = 'DELETING';

ALTER TABLE partner.mitras ADD COLUMN closed_at TIMESTAMPTZ;

CREATE INDEX idx_order_messages_created ON realtime_comms.order_messages(created_at);
