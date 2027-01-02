//! Pesan bareng: lobi grup di aplikasi dan halaman undangan yang dibagikan lewat WhatsApp.

use std::collections::HashMap;

use axum::{
    Form, Json,
    extract::{Path, State},
    http::header,
    response::{Html, IntoResponse},
};
use catalog_pricing::{ServiceInfo, list_service_categories};
use chrono::{DateTime, NaiveDate, Utc};
use orders_dispatch::{
    VisitSlot,
    groups::{
        self, DISCOUNT_TIERS, Group, MAX_HOUSES, MAX_UNITS, NewGroup, find_group_by_code,
        load_group, order_units,
    },
    repo::OrderRow,
    schedule::{local_clock, visit_text, zone_label},
};
use serde::{Deserialize, Serialize};
use shared::{AppError, AppResult, LatLng};
use uuid::Uuid;

use super::{
    AppApi, AppJson, Customer,
    addresses::text,
    documents::escape,
    order_view::{GroupNames, VisitView, is_before_start, visit_view},
};

#[derive(Serialize)]
struct TierView {
    houses: usize,
    pct: i64,
    reached: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MemberView {
    order_id: Option<Uuid>,
    stop_sequence: i32,
    name: String,
    summary: String,
    units: i32,
    unit_label: String,
    status: String,
    is_host: bool,
    is_me: bool,
    delegate_code_to_host: bool,
    delegated_start_code: Option<String>,
    group_discount: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupView {
    code: String,
    place_label: String,
    area_label: String,
    district_code: String,
    category: String,
    category_label: String,
    location_mode: String,
    max_radius_m: i64,
    max_houses: usize,
    max_units: i32,
    anchor: Option<LatLng>,
    host_name: Option<String>,
    is_host: bool,
    my_order_id: Option<Uuid>,
    my_delegate_code_to_host: bool,
    visit: Option<VisitView>,
    join_until: DateTime<Utc>,
    join_until_clock: String,
    orders: usize,
    total_units: i32,
    remaining_houses: usize,
    remaining_units: i32,
    full: bool,
    open: bool,
    discount_active: bool,
    active_discount_pct: i64,
    next_houses: Option<usize>,
    next_discount_pct: Option<i64>,
    max_discount_pct: i64,
    tiers: Vec<TierView>,
    members: Vec<MemberView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StopView {
    order_id: Uuid,
    code: String,
    stop_sequence: i32,
    customer_name: String,
    address_line: Option<String>,
    address_note: Option<String>,
    summary: String,
    units: i32,
    unit_label: String,
    status: String,
    wage: i64,
    assigned_to_me: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartnerGroupView {
    #[serde(flatten)]
    group: GroupView,
    total_wage: i64,
    stops: Vec<StopView>,
}

fn first_name(name: &str) -> String {
    name.split_whitespace()
        .next()
        .unwrap_or("Tetangga")
        .to_owned()
}

fn summary_of(names: &GroupNames, order: &OrderRow) -> (String, String) {
    match names.services.get(&order.service_code) {
        Some(service) => (
            service.summary(&order.variant_code, order.units),
            service.unit_label().to_owned(),
        ),
        None => (order.service_code.clone(), "unit".to_owned()),
    }
}

/// Anggota lain hanya melihat nama depan dan jasanya. Kode mulai tetangga hanya terlihat oleh
/// pembuat grup, dan hanya bila tetangganya mengizinkan.
pub fn group_view(names: &GroupNames, group: &Group, viewer: Option<Uuid>) -> AppResult<GroupView> {
    let now = Utc::now();
    let row = &group.row;
    let houses = group.orders.len();
    let units = group.total_units();
    let is_host = viewer == Some(row.host_id);
    let mine = group.orders.iter().find(|o| viewer == Some(o.customer_id));
    let active = DISCOUNT_TIERS.iter().rev().find(|(n, _)| houses >= *n);
    let next = DISCOUNT_TIERS.iter().find(|(n, _)| houses < *n);
    let members = group
        .orders
        .iter()
        .enumerate()
        .map(|(index, order)| {
            let (summary, unit_label) = summary_of(names, order);
            let is_me = viewer == Some(order.customer_id);
            let shows_code = is_host
                && !is_me
                && order.delegate_code_to_host
                && order.status != "SEARCHING"
                && is_before_start(&order.status);
            MemberView {
                order_id: (is_me || is_host).then_some(order.id),
                stop_sequence: order.stop_sequence.unwrap_or(index as i32 + 1),
                name: first_name(&order.contact_name),
                summary,
                units: order_units(order),
                unit_label,
                status: order.status.clone(),
                is_host: order.customer_id == row.host_id,
                is_me,
                delegate_code_to_host: order.delegate_code_to_host,
                delegated_start_code: shows_code.then(|| order.start_code_4digit.clone()),
                group_discount: match order.discount_kind.as_deref() {
                    Some("GROUP") => order.promo_discount_rp,
                    _ => 0,
                },
            }
        })
        .collect();
    let join_until = group.join_until()?;
    Ok(GroupView {
        code: row.code.clone(),
        place_label: row.place_label.clone(),
        area_label: row.area_label.clone(),
        district_code: row.district_code.clone(),
        category_label: names
            .categories
            .get(&row.category)
            .unwrap_or(&row.category)
            .clone(),
        category: row.category.clone(),
        location_mode: row.location_mode.clone(),
        max_radius_m: row.max_radius_m(),
        max_houses: MAX_HOUSES,
        max_units: MAX_UNITS,
        anchor: row.anchor(),
        host_name: group.host_name.as_deref().map(first_name),
        is_host,
        my_order_id: mine.map(|o| o.id),
        my_delegate_code_to_host: mine.is_some_and(|o| o.delegate_code_to_host),
        visit: visit_view(
            Some(row.visit_date),
            Some(&row.visit_slot),
            &row.district_code,
        ),
        join_until,
        join_until_clock: local_clock(join_until, &row.district_code)?,
        orders: houses,
        total_units: units,
        remaining_houses: MAX_HOUSES.saturating_sub(houses),
        remaining_units: (MAX_UNITS - units).max(0),
        full: group.is_full(),
        open: group.is_open(now)?,
        discount_active: active.is_some(),
        active_discount_pct: active.map_or(0, |(_, pct)| *pct),
        next_houses: next.map(|(n, _)| *n),
        next_discount_pct: next.map(|(_, pct)| *pct),
        max_discount_pct: DISCOUNT_TIERS
            .iter()
            .map(|(_, pct)| *pct)
            .max()
            .unwrap_or(0),
        tiers: DISCOUNT_TIERS
            .iter()
            .map(|(n, pct)| TierView {
                houses: *n,
                pct: *pct,
                reached: houses >= *n,
            })
            .collect(),
        members,
    })
}

/// Rumah yang dipegang mitra ini, ditambah `offered` yang ikut diterima bersama tawarannya.
/// Alamat baru terlihat setelah pesanannya dipegang.
pub fn partner_group_view(
    names: &GroupNames,
    group: &Group,
    mitra_id: Option<Uuid>,
    offered: &[Uuid],
) -> AppResult<PartnerGroupView> {
    let stops: Vec<StopView> = group
        .orders
        .iter()
        .enumerate()
        .filter_map(|(index, order)| {
            let is_mine = order.mitra_id.is_some() && order.mitra_id == mitra_id;
            if !is_mine && !offered.contains(&order.id) {
                return None;
            }
            let (summary, unit_label) = summary_of(names, order);
            Some(StopView {
                order_id: order.id,
                code: order.code.clone(),
                stop_sequence: order.stop_sequence.unwrap_or(index as i32 + 1),
                customer_name: if is_mine {
                    order.contact_name.clone()
                } else {
                    first_name(&order.contact_name)
                },
                address_line: is_mine.then(|| order.address_line.clone()),
                address_note: order.address_note.clone().filter(|_| is_mine),
                summary,
                units: order_units(order),
                unit_label,
                status: order.status.clone(),
                wage: order.mitra_share_rp,
                assigned_to_me: is_mine,
            })
        })
        .collect();
    Ok(PartnerGroupView {
        group: group_view(names, group, None)?,
        total_wage: stops.iter().map(|s| s.wage).sum(),
        stops,
    })
}

async fn names_for(state: &AppApi, group: &Group) -> AppResult<GroupNames> {
    let codes: Vec<String> = group
        .orders
        .iter()
        .map(|o| o.service_code.clone())
        .collect();
    let services: HashMap<String, ServiceInfo> =
        catalog_pricing::find_services(state.pool(), &codes).await?;
    Ok(GroupNames {
        services,
        categories: category_names(state).await?,
    })
}

pub async fn category_names(state: &AppApi) -> AppResult<HashMap<String, String>> {
    Ok(list_service_categories(state.pool())
        .await?
        .into_iter()
        .map(|c| (c.id, c.name))
        .collect())
}

async fn show(state: &AppApi, group_id: Uuid, viewer: Uuid) -> AppResult<GroupView> {
    let group = load_group(state.pool(), group_id).await?;
    group_view(&names_for(state, &group).await?, &group, Some(viewer))
}

#[derive(Deserialize)]
struct GroupVisit {
    date: NaiveDate,
    slot: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewGroupBody {
    place_label: String,
    district_code: String,
    visit: GroupVisit,
    category: Option<String>,
    location_mode: Option<String>,
    location: Option<LatLng>,
}

pub async fn create(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    AppJson(body): AppJson<NewGroupBody>,
) -> AppResult<Json<GroupView>> {
    let wrong_name = "Nama gedung/cluster 3–80 karakter.";
    let place_label = text(Some(body.place_label), 3, 80, wrong_name)?
        .ok_or_else(|| AppError::Validation(wrong_name.to_owned()))?;
    let is_cluster = match body.location_mode.as_deref() {
        None | Some("GEDUNG") => false,
        Some("CLUSTER") => true,
        Some(_) => {
            return Err(AppError::Validation(
                "Jenis lokasi grup tidak dikenal.".to_owned(),
            ));
        }
    };
    let input = NewGroup {
        place_label,
        district_code: body.district_code,
        date: body.visit.date,
        slot: VisitSlot::parse(&body.visit.slot)?,
        category: body
            .category
            .map_or_else(|| "ac".to_owned(), |c| c.trim().to_lowercase()),
        is_cluster,
        location: body.location,
    };
    let id = groups::create_group(state.pool(), account_id, &input, Utc::now()).await?;
    Ok(Json(show(&state, id, account_id).await?))
}

pub async fn get(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(code): Path<String>,
) -> AppResult<Json<GroupView>> {
    let group = find_group_by_code(state.pool(), &code).await?;
    Ok(Json(show(&state, group.id, account_id).await?))
}

#[derive(Serialize)]
pub struct InvitedView {
    group: Option<GroupView>,
}

pub async fn pending_invite(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
) -> AppResult<Json<InvitedView>> {
    let group = match groups::take_invite(state.pool(), account_id, Utc::now()).await? {
        Some(id) => Some(show(&state, id, account_id).await?),
        None => None,
    };
    Ok(Json(InvitedView { group }))
}

#[derive(Deserialize)]
pub struct DelegateBody {
    delegate: bool,
}

pub async fn delegate_code(
    State(state): State<AppApi>,
    Customer(account_id): Customer,
    Path(order_id): Path<Uuid>,
    AppJson(body): AppJson<DelegateBody>,
) -> AppResult<Json<GroupView>> {
    let pool = state.pool();
    let group_id = groups::set_delegate_code(pool, account_id, order_id, body.delegate).await?;
    Ok(Json(show(&state, group_id, account_id).await?))
}

pub async fn invite_page(
    State(state): State<AppApi>,
    Path(code): Path<String>,
) -> AppResult<impl IntoResponse> {
    let row = find_group_by_code(state.pool(), &code).await?;
    let group = load_group(state.pool(), row.id).await?;
    invite_html(&state, &group, String::new()).await
}

#[derive(Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    phone: String,
}

pub async fn claim_invite(
    State(state): State<AppApi>,
    Path(code): Path<String>,
    Form(form): Form<InviteForm>,
) -> AppResult<impl IntoResponse> {
    let row = find_group_by_code(state.pool(), &code).await?;
    let group = load_group(state.pool(), row.id).await?;
    let notice = match groups::save_invite(state.pool(), &group, &form.phone, Utc::now()).await {
        Ok(saved) => format!(
            r#"<div class="notice ok"><strong>Undangan disimpan untuk {}</strong><br>Berlaku sampai pukul {}. Masuk ke aplikasi Mintol dengan nomor ini, grupnya langsung terbuka. Tempatmu baru pasti setelah kamu memesan.</div>"#,
            escape(&saved.masked_phone),
            escape(&saved.until)
        ),
        Err(AppError::Validation(message) | AppError::Conflict(message)) => format!(
            r#"<div class="notice err"><strong>Nomor belum tersimpan</strong><br>{}</div>"#,
            escape(&message)
        ),
        Err(err) => return Err(err),
    };
    invite_html(&state, &group, notice).await
}

const PLAY_STORE: &str = "https://play.google.com/store/apps/details?id=id.criova.krayo";

async fn invite_html(
    state: &AppApi,
    group: &Group,
    notice: String,
) -> AppResult<impl IntoResponse + use<>> {
    let view = group_view(&names_for(state, group).await?, group, None)?;
    let code = escape(&view.code);
    let visit = visit_text(group.row.visit_date, &group.row.visit_slot)?.unwrap_or_default();
    let tiers: String = view
        .tiers
        .iter()
        .map(|t| {
            let class = if t.reached { r#" class="on""# } else { "" };
            format!(
                "<div{class}>{} rumah<strong>−{}%</strong></div>",
                t.houses, t.pct
            )
        })
        .collect();
    let mut members: String = view
        .members
        .iter()
        .map(|m| {
            format!(
                r#"<div class="row"><span>{}</span><strong>{}</strong></div>"#,
                escape(&m.name),
                escape(&m.summary)
            )
        })
        .collect();
    if members.is_empty() {
        members = r#"<p class="muted">Belum ada. Jadilah rumah pertama.</p>"#.to_owned();
    }
    let join = if view.open {
        format!(
            r#"<section><h2>Gabung lewat aplikasi Mintol</h2><form method="post" action="/bareng/{code}/claim"><input type="tel" name="phone" placeholder="Nomor WhatsApp kamu (08xx)" required autocomplete="tel"><button type="submit" class="btn">Simpan undangan</button></form><a class="btn second" href="{PLAY_STORE}">Unduh di Google Play</a><a class="btn second" href="krayo://bareng/{code}">Sudah pasang Mintol? Buka grup</a></section>"#
        )
    } else {
        let reason = if view.full {
            "Grup ini sudah penuh"
        } else {
            "Waktu gabung sudah lewat"
        };
        format!(
            r#"<section><h2>{reason}</h2><p class="muted">Buka aplikasi Mintol untuk membuat grup baru.</p></section>"#
        )
    };
    let until = if view.open {
        format!("Hingga pukul {}", view.join_until_clock)
    } else {
        "Sudah ditutup".to_owned()
    };
    let quota = format!(
        "{}/{MAX_HOUSES} rumah · {}/{MAX_UNITS} unit",
        view.orders, view.total_units
    );
    let fill = [
        ("{{notice}}", notice),
        ("{{tiers}}", tiers),
        ("{{members}}", members),
        ("{{join}}", join),
        ("{{code}}", code),
        ("{{until}}", escape(&until)),
        ("{{quota}}", quota),
        ("{{radius}}", view.max_radius_m.to_string()),
        (
            "{{visit}}",
            escape(&format!("{visit} {}", zone_label(&view.district_code))),
        ),
        ("{{category}}", escape(&view.category_label)),
        ("{{area}}", escape(&view.area_label)),
        (
            "{{host}}",
            escape(view.host_name.as_deref().unwrap_or("Tetanggamu")),
        ),
        ("{{place}}", escape(&view.place_label)),
    ];
    let html = fill.iter().fold(
        include_str!("groups.html").to_owned(),
        |page, (key, value)| page.replace(key, value),
    );
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Html(html)))
}
