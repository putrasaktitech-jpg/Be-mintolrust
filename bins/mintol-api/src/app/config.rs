use serde::Serialize;

/// Pengaturan yang boleh dibaca siapa pun; dipakai aplikasi sebelum masuk.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicConfig {
    min_version: PerAudience<String>,
    store_url: PerAudience<StoreUrl>,
    support_email: String,
    support_whatsapp: Option<String>,
    /// Saldo Mintol. Selalu mati: server ini tidak menyimpan uang pelanggan.
    wallet_enabled: bool,
    wallet_auto_pay: bool,
    doku_wallet: bool,
    plus_enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
struct PerAudience<T> {
    customer: T,
    mitra: T,
}

#[derive(Debug, Clone, Serialize)]
struct StoreUrl {
    android: Option<String>,
    ios: Option<String>,
}

impl PublicConfig {
    pub fn from_env(doku_wallet: bool) -> Self {
        let read = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let min_version = |key: &str| read(key).unwrap_or_else(|| "0.0.0".to_owned());
        Self {
            min_version: PerAudience {
                customer: min_version("APP_MIN_VERSION_CUSTOMER"),
                mitra: min_version("APP_MIN_VERSION_MITRA"),
            },
            store_url: PerAudience {
                customer: StoreUrl {
                    android: read("STORE_URL_CUSTOMER_ANDROID"),
                    ios: read("STORE_URL_CUSTOMER_IOS"),
                },
                mitra: StoreUrl {
                    android: read("STORE_URL_MITRA_ANDROID"),
                    ios: read("STORE_URL_MITRA_IOS"),
                },
            },
            support_email: read("LEGAL_CONTACT").unwrap_or_else(|| "support@criova.id".to_owned()),
            support_whatsapp: read("SUPPORT_WHATSAPP"),
            wallet_enabled: false,
            wallet_auto_pay: doku_wallet,
            doku_wallet,
            plus_enabled: false,
        }
    }
}
