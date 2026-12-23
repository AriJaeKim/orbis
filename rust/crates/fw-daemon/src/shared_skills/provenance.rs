//! Rollback-compatible disk serialization for `skills.json` and the daemon-owned
//! sibling `skills_provenance.json` sidecar holding provenance digests and non-default
//! trust tiers.
use super::{MAX_SKILLS, Settings, Skill, identifier, safe_name};
use crate::{http::MAX_BODY_BYTES, live_routes::workspace};
use fw_core::{
    json::{Limits, parse_strict},
    skills_guard::{SkillProvenanceLedger, SkillTrustTier, ledger::sha256_hex},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
};

pub(crate) const SKILLS_PROVENANCE_FILE: &str = "skills_provenance.json";
/// Removed ids, names and bodies that are remembered, each.
pub(super) const MAX_REMOVED: usize = 2 * MAX_SKILLS;

/// Frozen base schema (`bb4a0497`) for each skill entry in `skills.json`.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DiskSkill {
    id: String,
    name: String,
    path: String,
    trigger_description: String,
    enabled: bool,
}

/// Frozen base schema (`bb4a0497`) for `skills.json` on disk.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DiskSettings {
    skills: Vec<DiskSkill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instructions: Option<BTreeMap<String, String>>,
}

/// Daemon-owned sibling state file (`skills_provenance.json`) storing SHA-256
/// provenance entries and non-default trust tiers without extending `skills.json`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SkillsProvenanceFile {
    /// SHA-256 of the `skills.json` bytes that this file was written for.
    #[serde(default)]
    pub skills_sha256: String,
    #[serde(default)]
    pub provenance: SkillProvenanceLedger,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trust_tiers_by_id: BTreeMap<String, SkillTrustTier>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trust_tiers_by_name: BTreeMap<String, SkillTrustTier>,
    #[serde(default, skip_serializing_if = "RemovedExternal::is_empty")]
    pub removed: RemovedExternal,
}

/// What external skills left behind when they were removed or changed. A skill that is
/// added with one of these is external again, unless the request names its tier.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct RemovedExternal {
    ids: BTreeSet<String>,
    names: BTreeSet<String>,
    body_sha256: BTreeSet<String>,
    /// More was removed than fits, so any new skill may be one of those.
    pub(super) overflowed: bool,
}

impl RemovedExternal {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    fn is_well_formed(&self) -> bool {
        let sets = [&self.ids, &self.names, &self.body_sha256];
        sets.iter().all(|set| set.len() <= MAX_REMOVED)
            && self.ids.iter().all(|id| identifier(id))
            && self
                .names
                .iter()
                .all(|name| safe_name(name) && *name == name.to_ascii_lowercase())
            && self.body_sha256.iter().all(|digest| {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
    }

    /// Adds what `external` has and `next` no longer does.
    pub(super) fn add_missing(&mut self, external: Self, next: &Settings) {
        let next = Self::of(next, |_| true);
        self.ids.extend(&external.ids - &next.ids);
        self.names.extend(&external.names - &next.names);
        self.body_sha256
            .extend(&external.body_sha256 - &next.body_sha256);
        for set in [&mut self.ids, &mut self.names, &mut self.body_sha256] {
            while set.len() > MAX_REMOVED {
                set.pop_last();
                self.overflowed = true;
            }
        }
    }

    /// The ids, names and bodies of the skills that `include` accepts.
    pub(super) fn of(settings: &Settings, include: impl Fn(&Skill) -> bool) -> Self {
        let mut found = Self::default();
        for skill in settings.skills.iter().filter(|skill| include(skill)) {
            found.ids.insert(skill.id.clone());
            found.names.insert(skill.name.to_ascii_lowercase());
            found.body_sha256.extend(body_digest(settings, skill));
        }
        found
    }

    pub(super) fn has_body(&self, body: Option<&String>) -> bool {
        body.is_some_and(|body| self.body_sha256.contains(body))
    }

    pub(super) fn matches(&self, skill: &Skill, body: Option<&String>) -> bool {
        self.ids.contains(&skill.id)
            || self.names.contains(&skill.name.to_ascii_lowercase())
            || self.has_body(body)
    }

    pub(super) fn forget(&mut self, skill: &Skill, body: Option<&String>) {
        self.ids.remove(&skill.id);
        self.names.remove(&skill.name.to_ascii_lowercase());
        if let Some(body) = body {
            self.body_sha256.remove(body);
        }
    }
}

/// Digest of the custom instructions of `skill`. Blanks do not count.
pub(super) fn body_digest(settings: &Settings, skill: &Skill) -> Option<String> {
    let body = settings.instructions.as_ref()?.get(&skill.id)?;
    let words: Vec<_> = body.split_whitespace().collect();
    Some(sha256_hex(words.join(" ").as_bytes()))
}

pub(crate) fn provenance_path(skills_path: &Path) -> PathBuf {
    skills_path.with_file_name(SKILLS_PROVENANCE_FILE)
}

pub(super) fn parse_disk_settings(bytes: &[u8]) -> Option<Settings> {
    let value = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            max_depth: 5,
        },
    )
    .ok()?;
    let disk: DiskSettings = serde_json::from_value(value).ok()?;
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let valid = disk.skills.len() <= MAX_SKILLS
        && disk.skills.iter().all(|skill| {
            identifier(&skill.id)
                && ids.insert(&skill.id)
                && safe_name(&skill.name)
                && names.insert(skill.name.to_ascii_lowercase())
                && skill.path == format!(".agents/skills/{}/SKILL.md", skill.name)
                && skill.trigger_description.chars().count() <= 1024
                && !skill.trigger_description.chars().any(char::is_control)
        });
    if !valid
        || disk.instructions.iter().flatten().any(|(id, body)| {
            !ids.contains(id)
                || body.trim().is_empty()
                || body.len() > workspace::MAX_SKILL_MD_BYTES
        })
    {
        return None;
    }
    Some(Settings {
        skills: disk
            .skills
            .into_iter()
            .map(|skill| Skill {
                id: skill.id,
                name: skill.name,
                path: skill.path,
                trigger_description: skill.trigger_description,
                enabled: skill.enabled,
                trust_tier: None,
            })
            .collect(),
        instructions: disk.instructions,
        provenance: None,
        removed: RemovedExternal::default(),
    })
}

pub(super) fn parse_provenance_file(bytes: &[u8]) -> Option<SkillsProvenanceFile> {
    let value = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            max_depth: 6,
        },
    )
    .ok()?;
    let file: SkillsProvenanceFile = serde_json::from_value(value).ok()?;
    if file.provenance.entries.len() > MAX_SKILLS
        || file.trust_tiers_by_id.len() > MAX_SKILLS
        || file.trust_tiers_by_name.len() > MAX_SKILLS
    {
        return None;
    }
    let provenance_ok = file.provenance.entries.iter().all(|(key, entry)| {
        safe_name(key)
            && key == &key.to_ascii_lowercase()
            && entry.skill_name.to_ascii_lowercase() == *key
            && entry.trust_tier != SkillTrustTier::Builtin
            && entry.is_well_formed()
    });
    let ids_ok = file
        .trust_tiers_by_id
        .iter()
        .all(|(id, tier)| identifier(id) && *tier == SkillTrustTier::UntrustedExternal);
    let names_ok = file.trust_tiers_by_name.iter().all(|(name, tier)| {
        safe_name(name)
            && name == &name.to_ascii_lowercase()
            && *tier == SkillTrustTier::UntrustedExternal
    });
    (provenance_ok && ids_ok && names_ok && file.removed.is_well_formed()).then_some(file)
}

pub(super) fn to_disk_bytes(settings: &Settings) -> Option<Vec<u8>> {
    let disk = DiskSettings {
        skills: settings
            .skills
            .iter()
            .map(|skill| DiskSkill {
                id: skill.id.clone(),
                name: skill.name.clone(),
                path: skill.path.clone(),
                trigger_description: skill.trigger_description.clone(),
                enabled: skill.enabled,
            })
            .collect(),
        instructions: settings.instructions.clone(),
    };
    let bytes = serde_json::to_vec(&disk).ok()?;
    if bytes.len() > MAX_BODY_BYTES || parse_disk_settings(&bytes).is_none() {
        return None;
    }
    Some(bytes)
}

pub(super) fn to_provenance_bytes(settings: &Settings) -> Option<Vec<u8>> {
    let mut trust_tiers_by_id = BTreeMap::new();
    let mut trust_tiers_by_name = BTreeMap::new();
    for skill in &settings.skills {
        if skill.effective_trust_tier() == SkillTrustTier::UntrustedExternal {
            trust_tiers_by_id.insert(skill.id.clone(), SkillTrustTier::UntrustedExternal);
            trust_tiers_by_name.insert(
                skill.name.to_ascii_lowercase(),
                SkillTrustTier::UntrustedExternal,
            );
        }
    }
    let file = SkillsProvenanceFile {
        skills_sha256: sha256_hex(&to_disk_bytes(settings)?),
        provenance: settings.provenance.clone().unwrap_or_default(),
        trust_tiers_by_id,
        trust_tiers_by_name,
        removed: settings.removed.clone(),
    };
    let bytes = serde_json::to_vec(&file).ok()?;
    if bytes.len() > MAX_BODY_BYTES || parse_provenance_file(&bytes).is_none() {
        return None;
    }
    Some(bytes)
}

impl SkillsProvenanceFile {
    pub(super) fn is_external(&self, skill: &Skill) -> bool {
        let name = skill.name.to_ascii_lowercase();
        self.trust_tiers_by_id.contains_key(&skill.id)
            || self.trust_tiers_by_name.contains_key(&name)
    }

    /// The ids and names that this file records as external.
    pub(super) fn external(&self) -> RemovedExternal {
        RemovedExternal {
            ids: self.trust_tiers_by_id.keys().cloned().collect(),
            names: self.trust_tiers_by_name.keys().cloned().collect(),
            ..RemovedExternal::default()
        }
    }
}

/// Adds the sidecar to settings read from `disk_bytes`. A missing one, or one written
/// for other bytes, vouches for no skill. No skill is staged until the next save then,
/// and all of them count as external, since a tier may have been lost.
pub(super) fn merge_provenance(
    settings: &mut Settings,
    file: Option<SkillsProvenanceFile>,
    disk_bytes: &[u8],
) {
    let found = file.is_some();
    let current = file.filter(|file| file.skills_sha256 == sha256_hex(disk_bytes));
    for skill in &mut settings.skills {
        if current.as_ref().is_none_or(|file| file.is_external(skill)) {
            skill.trust_tier = Some(SkillTrustTier::UntrustedExternal);
        }
    }
    settings.provenance = found.then(|| current.map(|file| file.provenance).unwrap_or_default());
}
