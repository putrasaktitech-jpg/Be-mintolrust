//! Berkas yang diunggah lewat aplikasi: diperiksa isinya, disimpan ke R2, dan dibuka lagi hanya
//! lewat tautan bertanda tangan.

use adapters::ObjectStorage;
use chrono::{DateTime, Duration, Utc};
use shared::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    repo::{self, MediaObjectRow},
    service::TrustOpsService,
};

const MB: usize = 1024 * 1024;
pub const MAX_APP_UPLOAD_BYTES: usize = 30 * MB;
/// Cukup longgar untuk sinyal lemah, cukup pendek supaya foto lama tidak bisa dipakai.
const CAPTURE_TOKEN_MINUTES: i64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadPurpose {
    Ktp,
    Selfie,
    Skck,
    VideoConsent,
    License,
    Practical,
    JobBefore,
    JobAfter,
    Warranty,
    OrderIntake,
    Damage,
}

impl UploadPurpose {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ktp => "KTP",
            Self::Selfie => "SELFIE",
            Self::Skck => "SKCK",
            Self::VideoConsent => "VIDEO_CONSENT",
            Self::License => "LICENSE",
            Self::Practical => "PRACTICAL",
            Self::JobBefore => "JOB_BEFORE",
            Self::JobAfter => "JOB_AFTER",
            Self::Warranty => "WARRANTY",
            Self::OrderIntake => "ORDER_INTAKE",
            Self::Damage => "DAMAGE",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        [
            Self::Ktp,
            Self::Selfie,
            Self::Skck,
            Self::VideoConsent,
            Self::License,
            Self::Practical,
            Self::JobBefore,
            Self::JobAfter,
            Self::Warranty,
            Self::OrderIntake,
            Self::Damage,
        ]
        .into_iter()
        .find(|p| p.as_str() == raw)
    }

    fn is_for(self, audience: &str) -> bool {
        match self {
            Self::Ktp | Self::Selfie | Self::Warranty => true,
            Self::OrderIntake | Self::Damage => audience == "customer",
            _ => audience == "mitra",
        }
    }

    /// Bukti yang harus diambil langsung dari kamera, bukan dari galeri.
    const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Selfie | Self::Practical | Self::VideoConsent | Self::JobBefore | Self::JobAfter
        )
    }

    const fn is_identity(self) -> bool {
        matches!(
            self,
            Self::Ktp
                | Self::Selfie
                | Self::Skck
                | Self::VideoConsent
                | Self::License
                | Self::Practical
        )
    }

    const fn max_bytes(self) -> usize {
        match self {
            Self::VideoConsent | Self::Practical => MAX_APP_UPLOAD_BYTES,
            Self::Skck | Self::License => 10 * MB,
            _ => 5 * MB,
        }
    }

    const fn wrong_type(self) -> &'static str {
        match self {
            Self::VideoConsent => "Berkas harus video MP4/MOV atau gambar JPEG/PNG/WebP.",
            Self::Skck | Self::License => "Berkas harus gambar JPEG/PNG/WebP atau PDF.",
            _ => "Berkas bukan gambar JPEG, PNG, atau WebP.",
        }
    }

    /// Jenis berkas dari isinya, bukan dari pengakuan pengirim.
    fn sniff(self, data: &[u8]) -> Option<&'static str> {
        let at = |from: usize, to: usize| data.get(from..to).unwrap_or_default();
        if data.starts_with(&[0xff, 0xd8, 0xff]) {
            return Some("image/jpeg");
        }
        if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some("image/png");
        }
        if data.starts_with(b"RIFF") && at(8, 12) == b"WEBP" {
            return Some("image/webp");
        }
        match self {
            Self::Skck | Self::License if data.starts_with(b"%PDF-") => Some("application/pdf"),
            Self::VideoConsent | Self::Practical if at(4, 8) == b"ftyp" => {
                Some(if at(8, 12) == b"qt  " {
                    "video/quicktime"
                } else {
                    "video/mp4"
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CaptureToken {
    pub id: Uuid,
    pub purpose: UploadPurpose,
    pub expires_at: DateTime<Utc>,
}

#[derive(FromRow)]
struct CaptureTokenRow {
    expires_at: DateTime<Utc>,
    used_at: Option<DateTime<Utc>>,
    order_id: Option<Uuid>,
}

impl TrustOpsService {
    /// Izin sekali pakai untuk satu bukti, diminta tepat sebelum kamera dibuka.
    pub async fn issue_capture_token(
        &self,
        account_id: Uuid,
        audience: &str,
        purpose: &str,
        order_id: Option<Uuid>,
    ) -> AppResult<CaptureToken> {
        let purpose =
            UploadPurpose::parse(purpose).ok_or_else(|| invalid("Jenis bukti tidak dikenal."))?;
        if !purpose.is_for(audience) {
            return Err(AppError::Forbidden);
        }
        let (id, expires_at) = sqlx::query_as(
            "INSERT INTO trust_ops.capture_tokens (account_id, purpose, order_id, expires_at)
             VALUES ($1, $2, $3, NOW() + make_interval(mins => $4))
             RETURNING id, expires_at",
        )
        .bind(account_id)
        .bind(purpose.as_str())
        .bind(order_id)
        .bind(CAPTURE_TOKEN_MINUTES as i32)
        .fetch_one(&self.pool)
        .await?;
        Ok(CaptureToken {
            id,
            purpose,
            expires_at,
        })
    }

    pub async fn upload_from_app(
        &self,
        account_id: Uuid,
        audience: &str,
        purpose: &str,
        data: Vec<u8>,
        capture_token: Option<&str>,
    ) -> AppResult<Uuid> {
        let purpose = UploadPurpose::parse(purpose)
            .ok_or_else(|| invalid("Jenis unggahan tidak dikenal."))?;
        if !purpose.is_for(audience) {
            return Err(AppError::Forbidden);
        }
        if data.is_empty() {
            return Err(invalid("Kirim berkas gambar (JPEG, PNG, atau WebP)."));
        }
        if data.len() > purpose.max_bytes() {
            return Err(AppError::Validation(format!(
                "Berkas maksimal {} MB.",
                purpose.max_bytes() / MB
            )));
        }
        let content_type = purpose
            .sniff(&data)
            .ok_or_else(|| invalid(purpose.wrong_type()))?;
        let capture_order_id = if purpose.is_live() {
            use_capture_token(&self.pool, account_id, purpose, capture_token).await?
        } else {
            None
        };

        let bucket = if purpose.is_identity() {
            &self.buckets.kyc_bucket
        } else {
            &self.buckets.media_bucket
        };
        let id = Uuid::new_v4();
        let key = format!(
            "{}/{account_id}/{id}",
            purpose.as_str().to_ascii_lowercase()
        );
        let size = i64::try_from(data.len()).map_err(|_| AppError::ArithmeticOverflow)?;
        self.storage.put(bucket, &key, content_type, data).await?;
        sqlx::query(
            "INSERT INTO trust_ops.media_objects
                 (id, owner_account_id, purpose, r2_bucket, r2_key, content_type, size_bytes,
                  status, live_capture, capture_order_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'READY', $8, $9)",
        )
        .bind(id)
        .bind(account_id)
        .bind(purpose.as_str())
        .bind(bucket)
        .bind(key)
        .bind(content_type)
        .bind(size)
        .bind(purpose.is_live())
        .bind(capture_order_id)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Isi berkas; pemanggil wajib sudah memeriksa tanda tangan tautannya.
    pub async fn read_upload(&self, media_id: Uuid) -> AppResult<(String, Vec<u8>)> {
        let media = repo::find_media_object(&self.pool, media_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Berkas tidak ditemukan.".to_owned()))?;
        let data = self.storage.get(&media.r2_bucket, &media.r2_key).await?;
        Ok((media.content_type, data))
    }
}

/// Menghapus berkas dari penyimpanan beserta catatannya.
pub async fn delete_upload(
    pool: &PgPool,
    storage: &dyn ObjectStorage,
    media_id: Uuid,
) -> AppResult<()> {
    let place: Option<(String, String)> =
        sqlx::query_as("SELECT r2_bucket, r2_key FROM trust_ops.media_objects WHERE id = $1")
            .bind(media_id)
            .fetch_optional(pool)
            .await?;
    let Some((bucket, key)) = place else {
        return Ok(());
    };
    storage.delete(&bucket, &key).await?;
    sqlx::query("DELETE FROM trust_ops.media_objects WHERE id = $1")
        .bind(media_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Mengembalikan pesanan yang disebut saat izin diminta.
async fn use_capture_token(
    pool: &PgPool,
    account_id: Uuid,
    purpose: UploadPurpose,
    token: Option<&str>,
) -> AppResult<Option<Uuid>> {
    let token = token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            invalid(
                "Token tangkap kamera wajib dikirim. Ambil bukti langsung dari kamera aplikasi.",
            )
        })?;
    let unknown =
        || invalid("Token tangkap tidak sah. Mulai ulang langkah ambil bukti dari kamera.");
    let id: Uuid = token.parse().map_err(|_| unknown())?;
    let row: CaptureTokenRow = sqlx::query_as(
        "SELECT expires_at, used_at, order_id FROM trust_ops.capture_tokens
         WHERE id = $1 AND account_id = $2 AND purpose = $3",
    )
    .bind(id)
    .bind(account_id)
    .bind(purpose.as_str())
    .fetch_optional(pool)
    .await?
    .ok_or_else(unknown)?;
    if row.expires_at <= Utc::now() {
        return Err(invalid(
            "Sesi ambil bukti sudah kedaluwarsa. Mulai ulang dan ambil bukti baru.",
        ));
    }
    let claimed = sqlx::query(
        "UPDATE trust_ops.capture_tokens SET used_at = NOW() WHERE id = $1 AND used_at IS NULL",
    )
    .bind(id)
    .execute(pool)
    .await?;
    if row.used_at.is_some() || claimed.rows_affected() == 0 {
        return Err(invalid(
            "Token tangkap sudah pernah dipakai. Ambil bukti baru langsung dari kamera.",
        ));
    }
    Ok(row.order_id)
}

/// Berkas milik akun ini dan untuk keperluan yang benar, sebelum ditautkan ke pesanan. Bukti
/// langsung untuk satu pesanan tidak bisa dipakai di pesanan lain.
pub async fn require_owned_upload(
    pool: &PgPool,
    account_id: Uuid,
    media_id: Uuid,
    purpose: UploadPurpose,
    order_id: Option<Uuid>,
) -> AppResult<MediaObjectRow> {
    let media = repo::find_media_object(pool, media_id)
        .await?
        .filter(|m| m.owner_account_id == account_id && m.purpose == purpose.as_str())
        .ok_or_else(|| invalid("Foto tidak ditemukan. Unggah ulang."))?;
    if purpose.is_live() && !media.live_capture {
        return Err(invalid(
            "Bukti lama tidak diterima. Ambil bukti baru langsung dari kamera aplikasi.",
        ));
    }
    if let (Some(taken_for), Some(order_id)) = (media.capture_order_id, order_id)
        && taken_for != order_id
    {
        return Err(invalid(
            "Bukti berasal dari pesanan lain. Ambil bukti baru langsung dari kamera.",
        ));
    }
    Ok(media)
}

/// Umur tautan berkas yang dikirim ke aplikasi.
#[must_use]
pub fn file_link_ttl() -> Duration {
    Duration::hours(1)
}

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_type_comes_from_its_content() {
        let pdf = b"%PDF-1.7";
        assert_eq!(UploadPurpose::Skck.sniff(pdf), Some("application/pdf"));
        assert_eq!(UploadPurpose::JobBefore.sniff(pdf), None);
        let video = b"\0\0\0\x18ftypmp42";
        assert_eq!(UploadPurpose::Practical.sniff(video), Some("video/mp4"));
        assert_eq!(UploadPurpose::Damage.sniff(video), None);
        assert_eq!(UploadPurpose::Damage.sniff(b"<html>"), None);
        assert_eq!(
            UploadPurpose::Damage.sniff(&[0xff, 0xd8, 0xff, 0xe0]),
            Some("image/jpeg")
        );
    }
}
