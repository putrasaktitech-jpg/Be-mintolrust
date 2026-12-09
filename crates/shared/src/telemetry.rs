use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use crate::config::AppEnv;

/// Menginisialisasi logger terstruktur (`tracing`).
/// Mode `staging` dan `production` memakai JSON; mode `development` memakai format teks ringkas.
pub fn init_tracing(app_env: AppEnv) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,mintol_api=debug,mintol_worker=debug"));

    let registry = tracing_subscriber::registry().with(filter);

    match app_env {
        AppEnv::Development => {
            let _ = registry.with(fmt::layer().compact()).try_init();
        }
        AppEnv::Staging | AppEnv::Production => {
            let _ = registry.with(fmt::layer().json()).try_init();
        }
    }
}
