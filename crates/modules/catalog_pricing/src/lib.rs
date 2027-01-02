//! Domain `catalog_pricing`: Layanan V1, tarif terkunci, kalkulator App Fee/Mitra, Promo Guardrails & Proxy Maps.
//! Aturan DOMA: hanya modul ini yang boleh mengakses tabel milik domain `catalog_pricing`.

pub mod calculator;
pub mod diagnosis;
pub mod maps_service;
pub mod menu;
pub mod promos;
pub mod repo;
pub mod rewards;
pub mod routes;
pub mod service;
pub mod wilayah;

pub use calculator::{
    PromoKind, PromoRule, QuoteBreakdown, calculate_app_fee, calculate_partner_commission,
    calculate_quote_breakdown, evaluate_promo_with_guardrail,
};
pub use maps_service::MapsProxyService;
pub use menu::{
    CartLine, CartQuote, CategoryInfo, FeePart, IntakeField, PricedLine, ServiceDetails,
    ServiceInfo, fee_breakdown, find_services, list_open_services, list_service_categories,
    quote_cart,
};
pub use repo::{
    PromoReservationInput, mark_promo_redemption_used_tx, release_discounts_tx, reserve_promo_tx,
};
pub use routes::{CatalogApiDoc, MapsApiDoc, maps_router, router};
pub use service::{
    CatalogService, QuoteDto, QuoteItemInput, QuoteRequestInput, ServiceMeta,
    get_active_service_meta,
};

pub const DOMAIN: &str = "catalog_pricing";
