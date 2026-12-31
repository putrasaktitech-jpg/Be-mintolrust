use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use ring::hmac;

/// Tanda tangan tautan berjangka untuk berkas, kwitansi, dan bagikan kunjungan. Kuncinya
/// diturunkan per keperluan, jadi tanda tangan satu jenis tautan tidak berlaku untuk jenis lain.
#[derive(Debug, Clone)]
pub struct UrlSigner {
    key: hmac::Key,
}

impl UrlSigner {
    #[must_use]
    pub fn new(secret: &str, purpose: &str) -> Self {
        let master = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let derived = hmac::sign(&master, purpose.as_bytes());
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref()),
        }
    }

    /// `exp=...&sig=...` untuk ditempel di belakang tautan.
    #[must_use]
    pub fn query(&self, id: &str, valid_for: Duration, now: DateTime<Utc>) -> String {
        let exp = (now + valid_for).timestamp();
        let sig = hmac::sign(&self.key, format!("{id}.{exp}").as_bytes());
        format!("exp={exp}&sig={}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    #[must_use]
    pub fn verify(&self, id: &str, exp: i64, sig: &str, now: DateTime<Utc>) -> bool {
        exp > now.timestamp()
            && URL_SAFE_NO_PAD.decode(sig).is_ok_and(|given| {
                hmac::verify(&self.key, format!("{id}.{exp}").as_bytes(), &given).is_ok()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_is_bound_to_id_purpose_and_time() {
        let now = Utc::now();
        let signer = UrlSigner::new("rahasia", "berkas");
        let query = signer.query("a", Duration::hours(1), now);
        let (exp, sig) = query
            .trim_start_matches("exp=")
            .split_once("&sig=")
            .unwrap();
        let exp: i64 = exp.parse().unwrap();
        assert!(signer.verify("a", exp, sig, now));
        assert!(!signer.verify("b", exp, sig, now));
        assert!(!signer.verify("a", exp + 60, sig, now));
        assert!(!signer.verify("a", exp, sig, now + Duration::hours(2)));
        assert!(!UrlSigner::new("rahasia", "kwitansi").verify("a", exp, sig, now));
    }
}
