use axum::{
    Json,
    extract::{Path, State},
};
use catalog_pricing::{
    calculator::{
        APP_FEE_MIN_RP, APP_FEE_ROUND_TO_RP, APP_FEE_TIER_THRESHOLD_RP, APP_FEE_TIER1_BPS,
        APP_FEE_TIER2_BPS,
    },
    wilayah::{self, Place},
};
use serde::Serialize;
use shared::AppResult;

use super::{AppApi, PublicConfig};

pub async fn config(State(state): State<AppApi>) -> Json<PublicConfig> {
    Json((*state.config).clone())
}

pub async fn provinces() -> AppResult<Json<Vec<Place>>> {
    wilayah::list_provinces().map(Json)
}

pub async fn regencies(Path(code): Path<String>) -> AppResult<Json<Vec<Place>>> {
    wilayah::list_regencies(&code).map(Json)
}

pub async fn districts(Path(code): Path<String>) -> AppResult<Json<Vec<Place>>> {
    wilayah::list_districts(&code).map(Json)
}

#[derive(Serialize)]
pub struct AcType {
    code: &'static str,
    label: &'static str,
}

const AC_TYPES: [AcType; 9] = [
    AcType {
        code: "SPLIT_WALL_0_5PK",
        label: "Split Wall ½–¾ PK",
    },
    AcType {
        code: "SPLIT_WALL_1PK",
        label: "Split Wall 1 PK",
    },
    AcType {
        code: "SPLIT_WALL_2PK",
        label: "Split Wall 1½–2 PK",
    },
    AcType {
        code: "AC_CASSETTE",
        label: "Cassette",
    },
    AcType {
        code: "FLOOR_STANDING",
        label: "Floor Standing",
    },
    AcType {
        code: "CEILING_SUSPENDED",
        label: "Ceiling",
    },
    AcType {
        code: "DUCT_SPLIT",
        label: "Duct Split",
    },
    AcType {
        code: "WINDOW",
        label: "Window",
    },
    AcType {
        code: "PORTABLE",
        label: "Portable",
    },
];

pub(super) fn is_ac_type(code: &str) -> bool {
    AC_TYPES.iter().any(|t| t.code == code)
}

pub(super) fn ac_type_label(code: &str) -> &str {
    AC_TYPES
        .iter()
        .find(|t| t.code == code)
        .map_or(code, |t| t.label)
}

pub async fn ac_types() -> Json<&'static [AcType]> {
    Json(&AC_TYPES)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppFee {
    percent_bps: i64,
    large_from: i64,
    large_percent_bps: i64,
    min_amount: i64,
    round_to: i64,
}

/// Dipakai aplikasi untuk memperkirakan total sebelum pesan, jadi harus sama dengan `calculate_app_fee`.
pub async fn app_fee() -> Json<AppFee> {
    Json(AppFee {
        percent_bps: APP_FEE_TIER1_BPS,
        large_from: APP_FEE_TIER_THRESHOLD_RP,
        large_percent_bps: APP_FEE_TIER2_BPS,
        min_amount: APP_FEE_MIN_RP,
        round_to: APP_FEE_ROUND_TO_RP,
    })
}
