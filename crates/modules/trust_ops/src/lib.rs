//! Domain `trust_ops`: Media R2, AI Gemini Proof/Diagnosa, `outbox_events`, `remote_configs`, Tiket CS & Audit Log.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `trust_ops`.

pub mod outbox;
pub mod repo;
pub mod retention;
pub mod routes;
pub mod service;
pub mod support;
pub mod uploads;

pub use outbox::{EventNotifier, WorkerDeps, process_next_outbox_event};
pub use repo::{
    ACCOUNT_NOTICE, AccountNotice, MediaObjectRow, insert_account_notice_tx,
    insert_admin_audit_log_tx, insert_outbox_event_tx, open_support_ticket_tx,
    requeue_stuck_outbox_events,
};
pub use routes::{TrustOpsApiDoc, router};
pub use service::{StorageBuckets, TrustOpsService};
pub use uploads::{
    MAX_APP_UPLOAD_BYTES, UploadPurpose, delete_upload, file_link_ttl, require_owned_upload,
};

pub const DOMAIN: &str = "trust_ops";
