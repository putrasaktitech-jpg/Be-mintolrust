//! Pesanan seperti dibaca aplikasi, dipakai bersama oleh layar pelanggan dan mitra.

use std::collections::{HashMap, HashSet};

use catalog_pricing::{
    FeePart, ServiceInfo, fee_breakdown, find_services,
    menu::{PartRange, ProofPhoto},
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use identity::find_account_phones;
use orders_dispatch::{
    VisitSlot,
    customer::{has_result_check, result_questions},
    damage::DamageRow,
    details::{OrderDetails, RatingRow, WarrantyClaimRow, load_details},
    groups::{Group, load_groups},
    intake::{IntakeRecord, OrderItem, items_subtotal, order_intake, order_items},
    partner_jobs::departs_from,
    pool::point,
    repo::{OrderExtraRow, OrderOfferRow, OrderPhotoRow, OrderRow},
    schedule::zone_label,
    state_machine::EXTRAS_COMMISSION_BPS,
};
use partner::{PartnerCard, list_partner_cards};
use serde::Serialize;
use shared::{AppResult, LatLng, eta_minutes};
use uuid::Uuid;

use super::{
    AppApi,
    groups::{GroupView, PartnerGroupView, category_names, group_view, partner_group_view},
};

/// Posisi mitra lebih tua dari ini dianggap basi (aplikasi tertutup atau tanpa sinyal).
const TRACKING_FRESH_MINUTES: i64 = 10;
/// Mitra menjadwalkan kunjungan garansi paling lambat sekian jam setelah klaim.
const CLAIM_SCHEDULE_HOURS: i64 = 48;

#[derive(Serialize)]
pub struct VisitView {
    date: NaiveDate,
    slot: String,
    window: String,
    zone: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemView {
    service: String,
    service_name: String,
    ac_type: String,
    ac_type_label: String,
    units: i32,
    unit_label: String,
    price_per_unit: i64,
    subtotal: i64,
}

#[derive(Serialize)]
pub struct FileView {
    id: Uuid,
    url: String,
}

#[derive(Serialize)]
struct JobPhotoView {
    #[serde(flatten)]
    file: FileView,
    slot: Option<String>,
}

#[derive(Serialize)]
pub struct JobPhotosView {
    before: Vec<JobPhotoView>,
    after: Vec<JobPhotoView>,
}

#[derive(Serialize)]
pub struct IntakeView {
    id: String,
    label: String,
    kind: String,
    value: Option<String>,
    photo: Option<FileView>,
}

#[derive(Serialize)]
struct Range {
    min: i64,
    max: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraView {
    id: Uuid,
    description: String,
    amount: i64,
    status: &'static str,
    created_at: DateTime<Utc>,
    photo: Option<FileView>,
    typical: Option<Range>,
}

/// Bagian yang sama di tawaran, layar pelanggan, dan layar mitra.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Basics {
    id: Uuid,
    code: String,
    status: String,
    service: String,
    service_name: String,
    summary: String,
    inspection: bool,
    category: String,
    ac_type: String,
    ac_type_label: String,
    units: i32,
    unit_label: String,
    needs_photos: bool,
    partner_gender: Option<&'static str>,
    estimated_minutes: Option<i64>,
    items: Vec<ItemView>,
    area_label: String,
    destination_area: Option<String>,
    visit: Option<VisitView>,
    notes: Option<String>,
    customer_confirmed_done_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Timeline {
    assigned_at: Option<DateTime<Utc>>,
    departed_at: Option<DateTime<Utc>>,
    arrived_at: Option<DateTime<Utc>>,
    started_at: Option<DateTime<Utc>>,
    work_done_at: Option<DateTime<Utc>>,
    paid_at: Option<DateTime<Utc>>,
    cancelled_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationView {
    address_line: String,
    address_note: Option<String>,
    area_label: String,
    location: Option<LatLng>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrackingView {
    lat: f64,
    lng: f64,
    updated_at: DateTime<Utc>,
    distance_km: Option<f64>,
    eta_minutes: Option<i64>,
}

#[derive(Serialize)]
struct Discount {
    label: String,
    amount: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimView {
    id: Uuid,
    status: String,
    description: String,
    visit: Option<VisitView>,
    preferred_slots: Vec<String>,
    mitra_note: Option<String>,
    escalation_reason: Option<String>,
    created_at: DateTime<Utc>,
    schedule_by: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
    customer_confirmed_at: Option<DateTime<Utc>>,
    awaiting_confirmation: bool,
}

#[derive(Serialize)]
struct WarrantyView {
    until: DateTime<Utc>,
    claim: Option<ClaimView>,
}

#[derive(Serialize)]
struct RatingView {
    stars: i32,
    kebersihan: i32,
    ketepatan: i32,
    komunikasi: i32,
    harga: i32,
    tags: Vec<String>,
    comment: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PartnerView {
    id: Uuid,
    name: String,
    first_name: Option<String>,
    phone_number: Option<String>,
    selfie_at: Option<DateTime<Utc>>,
    photo_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScopeView {
    includes: Vec<String>,
    excludes: Vec<String>,
    warranty_days: i64,
    warranty_covers: String,
}

#[derive(Serialize)]
struct QuestionView {
    id: &'static str,
    text: &'static str,
}

#[derive(Serialize)]
struct ResultCheckView {
    questions: Vec<QuestionView>,
    answered: bool,
}

/// Biaya bila dibatalkan sekarang.
#[derive(Serialize)]
pub struct CancellationView {
    pub amount: i64,
    pub reason: orders_dispatch::state_machine::CancelFeeReason,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerOrderView {
    #[serde(flatten)]
    basics: Basics,
    #[serde(flatten)]
    timeline: Timeline,
    location: Option<LatLng>,
    tracking: Option<TrackingView>,
    price_per_unit: i64,
    service_fee: i64,
    extras: Vec<ExtraView>,
    subtotal: i64,
    app_fee: i64,
    fee_breakdown: Vec<FeePart>,
    total: i64,
    contact_name: String,
    address_line: String,
    address_note: Option<String>,
    access_note: Option<String>,
    destination: Option<DestinationView>,
    search_expires_at: DateTime<Utc>,
    partners_contacted: i64,
    needs_new_slot: bool,
    cancel_reason: Option<String>,
    cancelled_by: Option<String>,
    replaced_mitra_at: Option<DateTime<Utc>>,
    can_reschedule: bool,
    pay_with_wallet: bool,
    wallet_hold_amount: Option<i64>,
    wallet_hold_status: Option<&'static str>,
    payment_method: Option<String>,
    promo: Option<Discount>,
    points_used: i64,
    level_discount: i64,
    group_discount: i64,
    group: Option<GroupView>,
    delegate_code_to_host: bool,
    start_code: Option<String>,
    tip_amount: i64,
    tips_enabled: bool,
    rating: Option<RatingView>,
    warranty: Option<WarrantyView>,
    mitra: Option<PartnerView>,
    photos: JobPhotosView,
    intake: Vec<IntakeView>,
    scope: ScopeView,
    result_check: ResultCheckView,
    damage: Option<DamageView>,
    pub cancellation: Option<CancellationView>,
    cancellation_fee: i64,
    cancellation_fee_paid: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardView {
    includes: Vec<String>,
    excludes: Vec<String>,
    /// Selalu kosong; versi aplikasi yang lama masih membacanya.
    check_start: [String; 0],
    check_finish: [String; 0],
    photos_before: Vec<ProofPhoto>,
    photos_after: Vec<ProofPhoto>,
    parts: Vec<PartRange>,
    tools: Vec<String>,
    stop_when: Vec<String>,
}

#[derive(Serialize)]
pub struct DistanceView {
    pub km: f64,
    pub minutes: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferView {
    offer_id: Uuid,
    expires_at: DateTime<Utc>,
    wage: i64,
    partner_commission: i64,
    app_cut_percent: i64,
    distance: Option<DistanceView>,
    /// Alamat persisnya baru dibuka setelah tawaran diterima.
    approx_location: Option<LatLng>,
    #[serde(flatten)]
    basics: Basics,
    intake: Vec<IntakeView>,
    standard: StandardView,
    group: Option<PartnerGroupView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MitraJobView {
    #[serde(flatten)]
    basics: Basics,
    #[serde(flatten)]
    timeline: Timeline,
    selfie_step: Option<()>,
    identity_hold: bool,
    stop_sequence: Option<i32>,
    wage: i64,
    partner_commission: i64,
    app_cut_percent: i64,
    extras_cut_percent: i64,
    service_fee: i64,
    extras: Vec<ExtraView>,
    depart_opens_at: Option<DateTime<Utc>>,
    tip: i64,
    rating_stars: Option<i32>,
    rating_comment: Option<String>,
    customer_name: String,
    customer_phone: Option<String>,
    cancel_reason: Option<String>,
    cancelled_by: Option<String>,
    address_line: String,
    location: Option<LatLng>,
    address_note: Option<String>,
    access_note: Option<String>,
    destination: Option<DestinationView>,
    photos: JobPhotosView,
    intake: Vec<IntakeView>,
    standard: StandardView,
    damage: Option<DamageView>,
    pub customer_flagged: bool,
    group: Option<PartnerGroupView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment: Option<JobPaymentView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobPaymentView {
    pub state: &'static str,
    pub bank_name: Option<&'static str>,
    pub total: i64,
    pub nudged_at: Option<DateTime<Utc>>,
    pub payment_method: Option<String>,
    pub simulated: bool,
    pub qris: Option<JobQrisView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobQrisView {
    pub qr_string: Option<String>,
    pub action_url: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub amount: i64,
}

/// Keterangan jasa dan nama kategori untuk menyusun lobi pesan bareng.
pub struct GroupNames {
    pub services: HashMap<String, ServiceInfo>,
    pub categories: HashMap<String, String>,
}

/// Pesanan beserta keterangan jasa dan mitranya, siap ditampilkan.
pub struct OrderBook {
    pub orders: Vec<OrderDetails>,
    names: GroupNames,
    groups: HashMap<Uuid, Group>,
    partners: HashMap<Uuid, PartnerCard>,
    customer_phones: HashMap<Uuid, String>,
}

impl OrderBook {
    pub async fn load(state: &AppApi, orders: Vec<OrderRow>) -> AppResult<Self> {
        let group_ids: HashSet<Uuid> = orders.iter().filter_map(|o| o.group_id).collect();
        let groups = load_groups(state.pool(), &Vec::from_iter(group_ids)).await?;
        let codes: HashSet<String> = orders
            .iter()
            .chain(groups.values().flat_map(|g| &g.orders))
            .flat_map(|o| {
                std::iter::once(o.service_code.clone())
                    .chain(order_items(o).into_iter().map(|i| i.line.service))
            })
            .collect();
        let services = find_services(state.pool(), &Vec::from_iter(codes)).await?;
        let mitra_ids: HashSet<Uuid> = orders.iter().filter_map(|o| o.mitra_id).collect();
        let partners = list_partner_cards(state.pool(), &Vec::from_iter(mitra_ids))
            .await?
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        let customer_ids: HashSet<Uuid> = orders.iter().map(|o| o.customer_id).collect();
        let customer_phones =
            find_account_phones(state.pool(), &Vec::from_iter(customer_ids)).await?;
        Ok(Self {
            customer_phones,
            orders: load_details(state.pool(), orders).await?,
            names: GroupNames {
                services,
                categories: if groups.is_empty() {
                    HashMap::new()
                } else {
                    category_names(state).await?
                },
            },
            groups,
            partners,
        })
    }

    fn group_of(&self, order: &OrderRow) -> Option<&Group> {
        self.groups.get(&order.group_id?)
    }

    pub fn service(&self, code: &str) -> Option<&ServiceInfo> {
        self.names.services.get(code)
    }

    pub fn partner(&self, order: &OrderRow) -> Option<&PartnerCard> {
        order.mitra_id.and_then(|id| self.partners.get(&id))
    }

    pub fn basics(&self, order: &OrderRow) -> Basics {
        let service = self.service(&order.service_code);
        let items = order_items(order);
        Basics {
            id: order.id,
            code: order.code.clone(),
            status: order.status.clone(),
            service: order.service_code.clone(),
            service_name: self.service_name(&order.service_code),
            summary: self.summary(&order.service_code, &order.variant_code, order.units),
            inspection: service.is_some_and(|s| s.is_inspection),
            category: service.map_or_else(String::new, |s| s.category.clone()),
            ac_type: order.variant_code.clone(),
            ac_type_label: self.variant_label(&order.service_code, &order.variant_code),
            units: order.units,
            unit_label: self.unit_label(&order.service_code),
            needs_photos: self.needs_photos(order),
            partner_gender: gender_view(order.partner_gender.as_deref()),
            estimated_minutes: service.map(|s| {
                s.estimated_minutes(order.units)
                    + items
                        .iter()
                        .filter_map(|i| {
                            self.service(&i.line.service)
                                .map(|s| s.estimated_minutes(i.line.units))
                        })
                        .sum::<i64>()
            }),
            items: items.into_iter().map(|i| self.item_view(i)).collect(),
            area_label: order.area_label.clone(),
            destination_area: order.dest_area_label.clone(),
            visit: visit_view(
                Some(order.visit_date),
                Some(&order.visit_slot),
                &order.district_code,
            ),
            notes: order.notes.clone(),
            customer_confirmed_done_at: order.customer_confirmed_done_at,
            created_at: order.created_at,
        }
    }

    pub fn needs_photos(&self, order: &OrderRow) -> bool {
        self.service(&order.service_code)
            .is_none_or(|s| s.needs_photos)
    }

    pub fn service_name(&self, code: &str) -> String {
        self.service(code)
            .map_or_else(|| code.to_owned(), |s| s.name.clone())
    }

    pub fn summary(&self, code: &str, variant: &str, units: i32) -> String {
        self.service(code)
            .map_or_else(|| code.to_owned(), |s| s.summary(variant, units))
    }

    /// Satuan harga: jasa per kunjungan berharga sama berapa pun jumlahnya.
    pub fn price_unit(&self, code: &str) -> String {
        match self.service(code) {
            Some(s) if !s.per_unit => "kunjungan".to_owned(),
            _ => self.unit_label(code),
        }
    }

    fn unit_label(&self, code: &str) -> String {
        self.service(code)
            .map_or("unit", ServiceInfo::unit_label)
            .to_owned()
    }

    fn variant_label(&self, code: &str, variant: &str) -> String {
        self.service(code)
            .map_or(variant, |s| s.variant_label(variant))
            .to_owned()
    }

    fn item_view(&self, item: OrderItem) -> ItemView {
        let line = item.line;
        ItemView {
            service_name: self.service_name(&line.service),
            ac_type_label: self.variant_label(&line.service, &line.variant),
            unit_label: self.unit_label(&line.service),
            service: line.service,
            ac_type: line.variant,
            units: line.units,
            price_per_unit: line.price_per_unit,
            subtotal: line.subtotal,
        }
    }

    pub fn extras_view(&self, state: &AppApi, details: &OrderDetails) -> Vec<ExtraView> {
        let service = self.service(&details.order.service_code);
        details
            .extras
            .iter()
            .map(|extra| extra_view(state, service, extra))
            .collect()
    }

    pub fn customer_view(
        &self,
        state: &AppApi,
        details: &OrderDetails,
    ) -> AppResult<CustomerOrderView> {
        let now = Utc::now();
        let order = &details.order;
        let service = self.service(&order.service_code);
        let is_about_people = !self.needs_photos(order);
        let discount = |kind: &str| match order.discount_kind.as_deref() {
            Some(own) if own != kind => 0,
            None if kind != "PROMO" => 0,
            _ => order.promo_discount_rp,
        };
        Ok(CustomerOrderView {
            basics: self.basics(order),
            timeline: timeline(order),
            location: point(order.lat, order.lng),
            tracking: tracking_view(order, now),
            price_per_unit: order.price_per_unit_rp,
            service_fee: service_fee(order),
            extras: self.extras_view(state, details),
            subtotal: order.subtotal_rp + order.extras_total_rp,
            // Poin ditampilkan sebagai pembayaran, bukan pengurang biaya layanan.
            app_fee: order.app_fee_rp - order.promo_discount_rp + discount("POINTS"),
            fee_breakdown: fee_breakdown(order.app_fee_rp, self.has_warranty(order)),
            total: order.locked_total_rp,
            contact_name: order.contact_name.clone(),
            address_line: order.address_line.clone(),
            address_note: order.address_note.clone(),
            access_note: order.access_note.clone(),
            destination: destination_view(order),
            search_expires_at: order.search_expires_at,
            partners_contacted: details.offers_count,
            needs_new_slot: order.needs_slot_at.is_some() && order.status == "SEARCHING",
            cancel_reason: order.cancel_reason.clone(),
            cancelled_by: order.cancelled_by.clone(),
            replaced_mitra_at: details.released_at,
            can_reschedule: order.rescheduled_at.is_none() && order.group_id.is_none(),
            pay_with_wallet: order.wallet_status != "NONE",
            wallet_hold_amount: (order.wallet_status == "HELD").then_some(order.locked_total_rp),
            wallet_hold_status: match order.wallet_status.as_str() {
                "HELD" => Some("HELD"),
                "DONE" => Some("CAPTURED"),
                _ => None,
            },
            payment_method: order.payment_method.clone(),
            promo: (discount("PROMO") > 0).then(|| Discount {
                label: order
                    .discount_label
                    .clone()
                    .unwrap_or_else(|| "Promo".to_owned()),
                amount: discount("PROMO"),
            }),
            points_used: discount("POINTS"),
            level_discount: 0,
            group_discount: discount("GROUP"),
            group: self
                .group_of(order)
                .map(|g| group_view(&self.names, g, Some(order.customer_id)))
                .transpose()?,
            delegate_code_to_host: order.delegate_code_to_host,
            start_code: is_before_start(&order.status).then(|| order.start_code_4digit.clone()),
            tip_amount: order.tip_paid_at.map_or(0, |_| order.tip_rp),
            tips_enabled: false,
            rating: details.rating.as_ref().map(rating_view),
            warranty: order.warranty_until.map(|until| WarrantyView {
                until,
                claim: details
                    .claim
                    .as_ref()
                    .map(|c| claim_view(c, &order.district_code)),
            }),
            mitra: self.partner(order).map(|p| partner_view(state, details, p)),
            photos: photos_view(state, &details.photos),
            intake: intake_view(state, order_intake(order)),
            scope: scope_view(order, service),
            result_check: ResultCheckView {
                questions: result_questions(is_about_people)
                    .iter()
                    .map(|q| QuestionView {
                        id: q.id,
                        text: q.text,
                    })
                    .collect(),
                answered: has_result_check(order),
            },
            damage: details.damage.as_ref().map(|d| damage_view(state, d)),
            cancellation: None,
            cancellation_fee: order.cancellation_fee_rp,
            cancellation_fee_paid: order.cancellation_fee_paid_rp,
        })
    }

    fn standard_view(&self, order: &OrderRow) -> StandardView {
        let service = self.service(&order.service_code);
        let details = service.map(|s| s.details.clone()).unwrap_or_default();
        StandardView {
            includes: details.includes,
            excludes: details.excludes,
            check_start: [],
            check_finish: [],
            photos_before: details.photos_before.into_iter().take(1).collect(),
            photos_after: details.photos_after.into_iter().take(1).collect(),
            parts: details.parts,
            tools: details.tools,
            stop_when: service.map_or_else(Vec::new, |s| s.stop_when.clone()),
        }
    }

    pub fn offer_view(
        &self,
        state: &AppApi,
        offer: &OrderOfferRow,
        order: &OrderRow,
        mitra_at: Option<LatLng>,
        joint_stops: &[Uuid],
    ) -> AppResult<OfferView> {
        let home = point(order.lat, order.lng);
        Ok(OfferView {
            offer_id: offer.id,
            expires_at: offer.expires_at,
            wage: order.mitra_share_rp,
            partner_commission: order.partner_commission_rp,
            app_cut_percent: cut_percent(order),
            distance: mitra_at.zip(home).map(|(at, home)| {
                let km = at.distance_km(home);
                DistanceView {
                    km,
                    minutes: eta_minutes(km),
                }
            }),
            approx_location: home.map(LatLng::approximate),
            basics: self.basics(order),
            intake: intake_view(state, order_intake(order)),
            standard: self.standard_view(order),
            group: self
                .group_of(order)
                .map(|g| partner_group_view(&self.names, g, None, joint_stops))
                .transpose()?,
        })
    }

    pub fn mitra_view(&self, state: &AppApi, details: &OrderDetails) -> AppResult<MitraJobView> {
        let order = &details.order;
        let customer_phone = self
            .customer_phones
            .get(&order.customer_id)
            .filter(|_| is_contact_open(details))
            .map(|phone| app_phone(phone));
        Ok(MitraJobView {
            basics: self.basics(order),
            timeline: timeline(order),
            selfie_step: None,
            identity_hold: false,
            stop_sequence: order.stop_sequence,
            wage: order.mitra_share_rp,
            partner_commission: (order.subtotal_rp + order.extras_total_rp - order.mitra_share_rp)
                .max(0),
            app_cut_percent: cut_percent(order),
            extras_cut_percent: EXTRAS_COMMISSION_BPS / 100,
            service_fee: service_fee(order),
            extras: self.extras_view(state, details),
            depart_opens_at: if order.status == "ASSIGNED" {
                departs_from(order)?
            } else {
                None
            },
            tip: order.tip_paid_at.map_or(0, |_| order.tip_rp),
            rating_stars: details.rating.as_ref().map(|r| r.stars),
            rating_comment: details
                .rating
                .as_ref()
                .map(|r| r.comment.clone())
                .filter(|c| !c.is_empty()),
            customer_name: order.contact_name.clone(),
            customer_phone,
            cancel_reason: order.cancel_reason.clone(),
            cancelled_by: order.cancelled_by.clone(),
            address_line: order.address_line.clone(),
            location: point(order.lat, order.lng),
            address_note: order.address_note.clone(),
            access_note: order.access_note.clone(),
            destination: destination_view(order),
            photos: photos_view(state, &details.photos),
            intake: intake_view(state, order_intake(order)),
            standard: self.standard_view(order),
            damage: details.damage.as_ref().map(|d| damage_view(state, d)),
            customer_flagged: false,
            group: self
                .group_of(order)
                .map(|g| partner_group_view(&self.names, g, order.mitra_id, &[]))
                .transpose()?,
            payment: None,
        })
    }

    pub fn customer_phone(&self, order: &OrderRow) -> Option<String> {
        let phone = self.customer_phones.get(&order.customer_id)?;
        Some(app_phone(phone))
    }

    pub fn has_warranty(&self, order: &OrderRow) -> bool {
        self.service(&order.service_code)
            .is_some_and(|s| s.warranty_days > 0)
    }
}

/// Harga jasa utama dalam subtotal; 0 bila biaya cek gugur karena perbaikan disetujui.
pub fn service_fee(order: &OrderRow) -> i64 {
    order.subtotal_rp - items_subtotal(order)
}

/// Persen potongan dari harga jasa awal; potongan biaya tambahan punya persen sendiri.
fn cut_percent(order: &OrderRow) -> i64 {
    let base = order.price_per_unit_rp * i64::from(order.units) + items_subtotal(order);
    if base <= 0 {
        return 0;
    }
    (order.partner_commission_rp * 100 + base / 2) / base
}

pub fn gender_view(gender: Option<&str>) -> Option<&'static str> {
    match gender {
        Some("L") => Some("LAKI_LAKI"),
        Some("P") => Some("PEREMPUAN"),
        _ => None,
    }
}

/// `None` untuk kunjungan secepatnya.
pub fn visit_view(
    date: Option<NaiveDate>,
    slot: Option<&str>,
    district_code: &str,
) -> Option<VisitView> {
    let parsed = VisitSlot::parse(slot?).ok()?;
    if parsed == VisitSlot::Asap {
        return None;
    }
    Some(VisitView {
        date: date?,
        slot: parsed.as_str().to_owned(),
        window: parsed.window(),
        zone: zone_label(district_code),
    })
}

pub fn is_before_start(status: &str) -> bool {
    matches!(status, "ASSIGNED" | "ON_THE_WAY" | "ARRIVED")
}

/// Nomor telepon hanya dibuka selama pekerjaan berjalan atau klaim garansi terbuka, supaya
/// pesanan berikutnya tidak diambil di luar aplikasi.
pub fn is_contact_open(details: &OrderDetails) -> bool {
    matches!(
        details.order.status.as_str(),
        "ASSIGNED" | "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS" | "AWAITING_PAYMENT"
    ) || details
        .claim
        .as_ref()
        .is_some_and(WarrantyClaimRow::is_open)
}

pub fn file_view(state: &AppApi, id: Uuid) -> FileView {
    FileView {
        id,
        url: state.file_url(id),
    }
}

fn extra_view(state: &AppApi, service: Option<&ServiceInfo>, extra: &OrderExtraRow) -> ExtraView {
    let name = extra.description.trim().to_lowercase();
    ExtraView {
        id: extra.id,
        description: extra.description.clone(),
        amount: extra.amount_rp,
        status: match extra.status.as_str() {
            "APPROVED" => "APPROVED",
            "DECLINED" => "DECLINED",
            _ => "PROPOSED",
        },
        created_at: extra.created_at,
        photo: extra.photo_media_id.map(|id| file_view(state, id)),
        typical: service
            .and_then(|s| {
                s.details
                    .parts
                    .iter()
                    .find(|p| p.name.to_lowercase() == name)
            })
            .map(|p| Range {
                min: p.min,
                max: p.max,
            }),
    }
}

pub fn photos_view(state: &AppApi, photos: &[OrderPhotoRow]) -> JobPhotosView {
    let of_kind = |kind: &str| {
        photos
            .iter()
            .filter(|p| p.kind == kind)
            .filter_map(|p| {
                p.media_id.map(|id| JobPhotoView {
                    file: file_view(state, id),
                    slot: Some(p.slot.clone()).filter(|s| !s.is_empty()),
                })
            })
            .collect()
    };
    JobPhotosView {
        before: of_kind("BEFORE"),
        after: of_kind("AFTER"),
    }
}

pub fn intake_view(state: &AppApi, records: Vec<IntakeRecord>) -> Vec<IntakeView> {
    records
        .into_iter()
        .map(|r| IntakeView {
            photo: r.upload_id.map(|id| file_view(state, id)),
            id: r.id,
            label: r.label,
            kind: r.kind,
            value: r.value,
        })
        .collect()
}

pub fn timeline(order: &OrderRow) -> Timeline {
    Timeline {
        assigned_at: order.assigned_at,
        departed_at: order.departed_at,
        arrived_at: order.arrived_at,
        started_at: order.started_at,
        work_done_at: order.work_done_at,
        paid_at: order.paid_at,
        cancelled_at: order.cancelled_at,
    }
}

pub fn destination_view(order: &OrderRow) -> Option<DestinationView> {
    Some(DestinationView {
        address_line: order.dest_address_line.clone()?,
        address_note: order.dest_address_note.clone(),
        area_label: order.dest_area_label.clone()?,
        location: point(order.dest_lat, order.dest_lng),
    })
}

fn tracking_view(order: &OrderRow, now: DateTime<Utc>) -> Option<TrackingView> {
    let (at, updated_at) = fresh_position(order, now)?;
    let km = point(order.lat, order.lng).map(|home| at.distance_km(home));
    Some(TrackingView {
        lat: at.lat,
        lng: at.lng,
        updated_at,
        distance_km: km,
        eta_minutes: km.map(eta_minutes),
    })
}

/// Posisi mitra selama menuju lokasi, bila baru saja dikirim.
pub fn fresh_position(order: &OrderRow, now: DateTime<Utc>) -> Option<(LatLng, DateTime<Utc>)> {
    let at = point(order.mitra_lat, order.mitra_lng)?;
    let updated_at = order.mitra_located_at?;
    (order.status == "ON_THE_WAY" && now - updated_at <= Duration::minutes(TRACKING_FRESH_MINUTES))
        .then_some((at, updated_at))
}

fn partner_view(state: &AppApi, details: &OrderDetails, partner: &PartnerCard) -> PartnerView {
    let status = details.order.status.as_str();
    let shows_face = matches!(
        status,
        "ON_THE_WAY" | "ARRIVED" | "IN_PROGRESS" | "AWAITING_PAYMENT"
    );
    PartnerView {
        id: partner.id,
        name: partner.name.clone(),
        first_name: partner.name.split_whitespace().next().map(str::to_owned),
        phone_number: is_contact_open(details).then(|| app_phone(&partner.phone_e164)),
        selfie_at: partner.last_selfie_at.filter(|_| is_before_start(status)),
        photo_url: partner
            .last_selfie_media_id
            .filter(|_| shows_face)
            .map(|id| state.file_url(id)),
    }
}

/// Aplikasi memakai nomor tanpa tanda `+`.
pub fn app_phone(phone_e164: &str) -> String {
    phone_e164.trim_start_matches('+').to_owned()
}

fn rating_view(rating: &RatingRow) -> RatingView {
    RatingView {
        stars: rating.stars,
        kebersihan: rating.kebersihan,
        ketepatan: rating.ketepatan,
        komunikasi: rating.komunikasi,
        harga: rating.harga,
        tags: rating.tags.clone(),
        comment: Some(rating.comment.clone()).filter(|c| !c.is_empty()),
    }
}

pub fn claim_view(claim: &WarrantyClaimRow, district_code: &str) -> ClaimView {
    ClaimView {
        id: claim.id,
        status: claim.status.clone(),
        description: claim.description.clone(),
        visit: visit_view(claim.visit_date, claim.visit_slot.as_deref(), district_code),
        preferred_slots: claim.preferred_slots.clone(),
        mitra_note: claim.mitra_note.clone(),
        escalation_reason: claim.escalation_reason.clone(),
        created_at: claim.created_at,
        schedule_by: claim.created_at + Duration::hours(CLAIM_SCHEDULE_HOURS),
        resolved_at: claim.resolved_at,
        customer_confirmed_at: claim.customer_confirmed_at,
        awaiting_confirmation: claim.status == "RESOLVED" && claim.customer_confirmed_at.is_none(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DamageView {
    id: Uuid,
    status: String,
    description: String,
    photos: Vec<FileView>,
    partner_response: Option<String>,
    respond_deadline: DateTime<Utc>,
    escalated_by: Option<String>,
    created_at: DateTime<Utc>,
}

pub fn damage_view(state: &AppApi, report: &DamageRow) -> DamageView {
    DamageView {
        id: report.id,
        status: report.status.clone(),
        description: report.description.clone(),
        photos: report
            .photo_media_ids
            .iter()
            .map(|id| file_view(state, *id))
            .collect(),
        partner_response: report.partner_response.clone(),
        respond_deadline: report.respond_deadline(),
        escalated_by: report.escalated_by.clone(),
        created_at: report.created_at,
    }
}

fn scope_view(order: &OrderRow, service: Option<&ServiceInfo>) -> ScopeView {
    // Garansi yang sudah berjalan tidak ikut berubah bila katalognya diubah.
    let granted = order
        .paid_at
        .zip(order.warranty_until)
        .map(|(paid, until)| ((until - paid).num_hours() + 12) / 24);
    ScopeView {
        includes: service.map_or_else(Vec::new, |s| s.details.includes.clone()),
        excludes: service.map_or_else(Vec::new, |s| s.details.excludes.clone()),
        warranty_days: granted.unwrap_or_else(|| service.map_or(0, |s| i64::from(s.warranty_days))),
        warranty_covers: service.map_or_else(String::new, |s| s.details.warranty_covers.clone()),
    }
}
