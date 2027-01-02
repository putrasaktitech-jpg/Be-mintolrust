//! Keahlian yang bisa dibuktikan mitra, syarat tiap jasa, dan materi ulang singkat. Isinya di
//! `data/skills.json`, sama dengan daftar di aplikasi.

use std::{collections::BTreeSet, sync::LazyLock};

use serde::Deserialize;
use shared::{AppError, AppResult};

#[derive(Debug, Deserialize)]
pub struct SkillCatalog {
    pub phrase: PhraseWords,
    pub retrain: RetrainLesson,
    pub menus: Vec<SkillMenu>,
}

/// Kata pembuka acak, mis. "biru 47 sapu".
#[derive(Debug, Deserialize)]
pub struct PhraseWords {
    pub colors: Vec<String>,
    pub numbers: Vec<i32>,
    pub objects: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RetrainLesson {
    pub lesson: Vec<String>,
    pub questions: Vec<RetrainQuestion>,
}

#[derive(Debug, Deserialize)]
pub struct RetrainQuestion {
    pub id: String,
    pub text: String,
    pub options: Vec<String>,
    pub answer: i32,
}

/// Satu keahlian di layar "Apa keahlianmu?"; jasanya bisa berasal dari beberapa kategori.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillMenu {
    pub id: String,
    pub name: String,
    pub proof: String,
    pub profile: String,
    pub profile_label: String,
    pub cert_code: String,
    pub is_open: bool,
    /// Hanya untuk klinik berizin, tidak pernah untuk perorangan.
    pub is_clinic_only: bool,
    pub checklist: Vec<String>,
    pub tiers: Vec<SkillTier>,
    pub proofs: Vec<ServiceProof>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillTier {
    pub id: String,
    pub level: i32,
    pub label: String,
    pub summary: String,
    pub services: Vec<String>,
    pub tools: Vec<String>,
    pub requires_tier: Option<String>,
    /// SKCK asli, bukan resi.
    pub needs_full_skck: bool,
    pub needs_admin_review: bool,
    pub license_label: Option<String>,
    pub needs_license: bool,
    pub legal_ref: Option<String>,
}

/// Yang harus ditunjukkan supaya satu jasa terbuka.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceProof {
    pub service: String,
    pub category: String,
    pub requirement: Requirement,
    pub tool: Option<String>,
    pub needs_vehicle_docs: bool,
    /// Wajib wawancara; tidak bisa diminta lewat video jasa itu saja.
    pub is_interview_only: bool,
    /// Boleh dibuka dengan video alat tambahan tanpa mengulang dari awal.
    pub can_add_by_tool: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Requirement {
    KeyTools,
    Document,
    VideoOnly,
    ClinicOnly,
}

static CATALOG: LazyLock<Result<SkillCatalog, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/skills.json")).map_err(|err| err.to_string())
});

pub fn skill_catalog() -> AppResult<&'static SkillCatalog> {
    CATALOG
        .as_ref()
        .map_err(|err| AppError::Internal(format!("Daftar keahlian rusak: {err}")))
}

/// Keahlian dan level dari ID-nya, mis. `servis_ac_l2` adalah level 2 dari `servis_ac`.
pub fn find_skill(id: &str) -> AppResult<(&'static SkillMenu, &'static SkillTier)> {
    skill_catalog()?
        .menus
        .iter()
        .find_map(|m| m.tiers.iter().find(|t| t.id == id).map(|t| (m, t)))
        .ok_or_else(|| AppError::NotFound("Layanan tidak ditemukan.".to_owned()))
}

/// Keahlian tempat jasa ini dibuktikan.
pub fn menu_of_service(service: &str) -> AppResult<Option<&'static SkillMenu>> {
    Ok(skill_catalog()?
        .menus
        .iter()
        .find(|m| m.proof_of(service).is_some()))
}

/// Semua jasa di kategori-kategori ini.
pub fn services_in(categories: &[String]) -> AppResult<Vec<String>> {
    Ok(skill_catalog()?
        .menus
        .iter()
        .flat_map(|m| &m.proofs)
        .filter(|p| categories.contains(&p.category))
        .map(|p| p.service.clone())
        .collect())
}

impl SkillMenu {
    #[must_use]
    pub fn proof_of(&self, service: &str) -> Option<&ServiceProof> {
        self.proofs.iter().find(|p| p.service == service)
    }

    /// Urut dari level terendah.
    #[must_use]
    pub fn services(&self) -> Vec<&str> {
        let all = self.tiers.iter().flat_map(|t| &t.services);
        all.map(String::as_str).collect()
    }

    #[must_use]
    pub fn categories_of(&self, services: &[String]) -> BTreeSet<&str> {
        let chosen = self.proofs.iter().filter(|p| services.contains(&p.service));
        chosen.map(|p| p.category.as_str()).collect()
    }

    /// Alat yang ditunjukkan di video beserta jasa yang dibukanya.
    #[must_use]
    pub fn video_tools(&self) -> Vec<(&str, Vec<&str>)> {
        group_by_tool(
            self.proofs
                .iter()
                .filter(|p| p.requirement == Requirement::KeyTools),
        )
    }
}

/// Jasa yang memakai alat utama yang sama cukup ditunjukkan sekali.
pub(crate) fn group_by_tool<'a>(
    proofs: impl Iterator<Item = &'a ServiceProof>,
) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut tools: Vec<(&str, Vec<&str>)> = Vec::new();
    for proof in proofs {
        let Some(tool) = proof.tool.as_deref() else {
            continue;
        };
        match tools.iter_mut().find(|(known, _)| *known == tool) {
            Some((_, services)) => services.push(&proof.service),
            None => tools.push((tool, vec![&proof.service])),
        }
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tier_service_has_exactly_one_proof() {
        let catalog = skill_catalog().unwrap();
        let mut seen = BTreeSet::new();
        for menu in &catalog.menus {
            for service in menu.services() {
                assert!(menu.proof_of(service).is_some(), "{service}");
                assert!(seen.insert(service), "{service} ada di dua keahlian");
            }
            assert_eq!(menu.services().len(), menu.proofs.len(), "{}", menu.id);
            assert_eq!(menu.tiers.first().map(|t| &t.id), Some(&menu.id));
            for tier in &menu.tiers {
                let needed = tier.requires_tier.as_ref();
                assert!(needed.is_none_or(|id| menu.tiers.iter().any(|t| t.id == *id)));
            }
        }
        for question in &catalog.retrain.questions {
            let answer = usize::try_from(question.answer).unwrap();
            assert!(answer < question.options.len(), "{}", question.id);
        }
    }

    #[test]
    fn one_tool_opens_all_its_services() {
        let (menu, _) = find_skill("servis_ac").unwrap();
        let tools = menu.video_tools();
        let jet = tools.iter().find(|(tool, _)| *tool == "Mesin jet cleaner");
        assert_eq!(jet.unwrap().1, ["cuci", "cuci_besar"]);
        assert!(find_skill("bukan_jasa").is_err());
    }
}
