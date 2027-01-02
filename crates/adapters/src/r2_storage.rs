//! Adapter S3-compatible untuk Cloudflare R2 pre-signed URL (`E1-3`) memakai AWS SigV4.

use std::{path::PathBuf, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use shared::{AppError, AppResult};

use crate::ObjectStorage;

type HmacSha256 = Hmac<Sha256>;

pub const PROVIDER: &str = "cloudflare_r2";

/// Adapter lokal untuk development / staging tanpa kredensial Cloudflare R2 (Rp0).
#[derive(Debug, Default, Clone)]
pub struct LocalMockObjectStorage;

impl LocalMockObjectStorage {
    fn path(bucket: &str, key: &str) -> PathBuf {
        std::env::temp_dir()
            .join("mintol-objects")
            .join(bucket)
            .join(key.replace('/', "_"))
    }
}

#[async_trait]
impl ObjectStorage for LocalMockObjectStorage {
    fn provider_name(&self) -> &'static str {
        "local_mock_r2"
    }

    fn presign_put(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        expires_secs: u64,
    ) -> AppResult<String> {
        Ok(format!(
            "https://mock-r2.mintol.local/{bucket}/{key}?op=put&content_type={}&expires={expires_secs}",
            percent_encode(content_type)
        ))
    }

    fn presign_get(&self, bucket: &str, key: &str, expires_secs: u64) -> AppResult<String> {
        Ok(format!(
            "https://mock-r2.mintol.local/{bucket}/{key}?op=get&expires={expires_secs}"
        ))
    }

    async fn put(
        &self,
        bucket: &str,
        key: &str,
        _content_type: &str,
        data: Vec<u8>,
    ) -> AppResult<()> {
        let path = Self::path(bucket, key);
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(storage_failed)?;
        }
        tokio::fs::write(path, data).await.map_err(storage_failed)
    }

    async fn get(&self, bucket: &str, key: &str) -> AppResult<Vec<u8>> {
        tokio::fs::read(Self::path(bucket, key))
            .await
            .map_err(storage_failed)
    }

    async fn delete(&self, bucket: &str, key: &str) -> AppResult<()> {
        match tokio::fs::remove_file(Self::path(bucket, key)).await {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(storage_failed(err)),
            _ => Ok(()),
        }
    }
}

fn storage_failed(err: impl std::fmt::Display) -> AppError {
    AppError::ExternalService(format!("Penyimpanan berkas gagal: {err}"))
}

/// Lama tautan internal untuk satu unggahan atau unduhan dari server.
const TRANSFER_EXPIRES_SECS: u64 = 60;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);

/// Adapter Cloudflare R2 resmi berbasis AWS Signature Version 4 (`AWS4-HMAC-SHA256`).
#[derive(Debug, Clone)]
pub struct R2ObjectStorage {
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub region: String,
    http: reqwest::Client,
}

impl R2ObjectStorage {
    pub fn new(
        endpoint: impl Into<String>,
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_owned(),
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            region: "auto".to_owned(),
            http: reqwest::Client::new(),
        }
    }

    fn presign_at(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        content_type: Option<&str>,
        expires_secs: u64,
        now: DateTime<Utc>,
    ) -> AppResult<String> {
        let host = self
            .endpoint
            .strip_prefix("https://")
            .or_else(|| self.endpoint.strip_prefix("http://"))
            .ok_or_else(|| {
                AppError::Internal("R2_ENDPOINT harus diawali https:// atau http://".to_owned())
            })?;

        let scheme = if self.endpoint.starts_with("http://") {
            "http"
        } else {
            "https"
        };

        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let credential = format!("{}/{scope}", self.access_key_id);

        let clean_key = key.trim_start_matches('/');
        let canonical_uri = format!(
            "/{}/{}",
            percent_encode_path_segment(bucket),
            clean_key
                .split('/')
                .map(percent_encode_path_segment)
                .collect::<Vec<_>>()
                .join("/")
        );

        let (signed_headers, canonical_headers) = match content_type {
            Some(ct) => (
                "content-type;host",
                format!("content-type:{ct}\nhost:{host}\n"),
            ),
            None => ("host", format!("host:{host}\n")),
        };

        let mut query_params = [
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
            ("X-Amz-Credential", percent_encode(&credential)),
            ("X-Amz-Date", amz_date.clone()),
            ("X-Amz-Expires", expires_secs.to_string()),
            ("X-Amz-SignedHeaders", percent_encode(signed_headers)),
        ];
        query_params.sort_by(|a, b| a.0.cmp(b.0));

        let canonical_query = query_params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\nUNSIGNED-PAYLOAD"
        );

        let hashed_request = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{hashed_request}");

        let signing_key = derive_signing_key(&self.secret_access_key, &date_stamp, &self.region)?;
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);

        Ok(format!(
            "{scheme}://{host}{canonical_uri}?{canonical_query}&X-Amz-Signature={signature}"
        ))
    }
}

#[async_trait]
impl ObjectStorage for R2ObjectStorage {
    fn provider_name(&self) -> &'static str {
        PROVIDER
    }

    fn presign_put(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        expires_secs: u64,
    ) -> AppResult<String> {
        self.presign_at(
            "PUT",
            bucket,
            key,
            Some(content_type),
            expires_secs,
            Utc::now(),
        )
    }

    fn presign_get(&self, bucket: &str, key: &str, expires_secs: u64) -> AppResult<String> {
        self.presign_at("GET", bucket, key, None, expires_secs, Utc::now())
    }

    async fn put(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        data: Vec<u8>,
    ) -> AppResult<()> {
        let url = self.presign_put(bucket, key, content_type, TRANSFER_EXPIRES_SECS)?;
        self.http
            .put(url)
            .header("content-type", content_type)
            .timeout(TRANSFER_TIMEOUT)
            .body(data)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| storage_failed(err.without_url()))?;
        Ok(())
    }

    async fn get(&self, bucket: &str, key: &str) -> AppResult<Vec<u8>> {
        let url = self.presign_get(bucket, key, TRANSFER_EXPIRES_SECS)?;
        let response = self
            .http
            .get(url)
            .timeout(TRANSFER_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| storage_failed(err.without_url()))?;
        let data = response
            .bytes()
            .await
            .map_err(|err| storage_failed(err.without_url()))?;
        Ok(data.to_vec())
    }

    async fn delete(&self, bucket: &str, key: &str) -> AppResult<()> {
        let url = self.presign_at(
            "DELETE",
            bucket,
            key,
            None,
            TRANSFER_EXPIRES_SECS,
            Utc::now(),
        )?;
        // S3 membalas 204 juga untuk berkas yang sudah tidak ada.
        self.http
            .delete(url)
            .timeout(TRANSFER_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| storage_failed(err.without_url()))?;
        Ok(())
    }
}

fn derive_signing_key(secret: &str, date_stamp: &str, region: &str) -> AppResult<Vec<u8>> {
    let k_secret = format!("AWS4{secret}");
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, b"s3")?;
    hmac_sha256(&k_service, b"aws4_request")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> AppResult<Vec<u8>> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|_| AppError::Internal("Kunci R2 SigV4 tidak valid.".to_owned()))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

fn percent_encode_path_segment(input: &str) -> String {
    percent_encode(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r2_presign_produces_valid_sigv4_query_params() {
        let storage = R2ObjectStorage::new(
            "https://acc123.r2.cloudflarestorage.com",
            "AKIA_TEST",
            "SECRET_TEST",
        );

        let put_url = storage
            .presign_put(
                "mintol-private-kyc",
                "ktp/user1/foto.jpg",
                "image/jpeg",
                300,
            )
            .unwrap();
        assert!(put_url.starts_with(
            "https://acc123.r2.cloudflarestorage.com/mintol-private-kyc/ktp/user1/foto.jpg?"
        ));
        assert!(put_url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(put_url.contains("X-Amz-Expires=300"));
        assert!(put_url.contains("X-Amz-Signature="));

        let get_url = storage
            .presign_get("mintol-private-kyc", "ktp/user1/foto.jpg", 120)
            .unwrap();
        assert!(get_url.contains("X-Amz-Expires=120"));
        assert!(get_url.contains("X-Amz-SignedHeaders=host"));
    }
}
