//! Client dan kontrak trait untuk vendor eksternal Mintol.
//! Trait hanya dipakai pada batas vendor luar yang dapat berganti di masa depan.

pub mod citcall;
pub mod doku;
pub mod ekyc_apicoid;
pub mod gemini;
pub mod gmaps;
pub mod r2_storage;
pub mod wa_meta;

pub trait OtpSender: Send + Sync {
    fn provider_name(&self) -> &'static str;
}

pub trait PaymentProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
}

pub trait EkycProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
}

pub trait AiVisionProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
}

pub trait ObjectStorage: Send + Sync {
    fn provider_name(&self) -> &'static str;
}
