//! Shared skills use the same daemon state and ordered roots as /v1/skills.
use crate::{
    live_routes::workspace::{self, InstalledSkill},
    runtime, storage,
};
use fw_core::json::{Limits, parse_strict};
use fw_core::skills_guard::{
    MAX_SCAN_BYTES, ProvenanceStatus, SkillGuardReport, SkillGuardVerdict, SkillProvenanceLedger,
    SkillTrustTier, is_safe_skill_name, scan_skill, scan_skill_directory_with_files,
};
use fw_core::threat_patterns::{evaluate_verdict, rules as threat_rules};
use fw_http_proto::MAX_BODY_BYTES;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

mod bundle;
mod provenance;
#[cfg(test)]
mod removed_tests;
#[cfg(test)]
mod tests;

pub(crate) use provenance::SKILLS_PROVENANCE_FILE;
use provenance::{RemovedExternal, SkillsProvenanceFile};

const MAX_SKILLS: usize = 128;

fn is_default_trust_tier(tier: &Option<SkillTrustTier>) -> bool {
    matches!(tier, None | Some(SkillTrustTier::TrustedLocal))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Skill {
    pub id: String,
    pub name: String,
    path: String,
    trigger_description: String,
    enabled: bool,
    #[serde(default, skip_serializing_if = "is_default_trust_tier")]
    pub trust_tier: Option<SkillTrustTier>,
}

impl Skill {
    pub(crate) fn effective_trust_tier(&self) -> SkillTrustTier {
        self.trust_tier.unwrap_or(SkillTrustTier::TrustedLocal)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub skills: Vec<Skill>,
    // Keep instruction bodies separate from client-editable metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<SkillProvenanceLedger>,
    /// Kept in the sidecar only. Clients neither see nor send it.
    #[serde(skip)]
    removed: RemovedExternal,
}

#[derive(Debug)]
pub(crate) struct GuardBlocked {
    pub skill_name: String,
    pub trust_tier: SkillTrustTier,
    pub report: SkillGuardReport,
}

#[derive(Debug)]
pub(crate) enum PutError {
    Invalid,
    GuardBlocked(Box<GuardBlocked>),
}

fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn parse_structure(bytes: &[u8]) -> Option<Settings> {
    let value = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            max_depth: 6,
        },
    )
    .ok()?;
    let settings: Settings = serde_json::from_value(value).ok()?;
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let valid = settings.skills.len() <= MAX_SKILLS
        && settings.skills.iter().all(|skill| {
            identifier(&skill.id)
                && ids.insert(&skill.id)
                && safe_name(&skill.name)
                && names.insert(skill.name.to_ascii_lowercase())
                && skill.path == format!(".agents/skills/{}/SKILL.md", skill.name)
                && skill.trigger_description.chars().count() <= 1024
                && !skill.trigger_description.chars().any(char::is_control)
                && skill.trust_tier != Some(SkillTrustTier::Builtin)
        });
    if !valid
        || settings.instructions.iter().flatten().any(|(id, body)| {
            !ids.contains(id)
                || body.trim().is_empty()
                || body.len() > workspace::MAX_SKILL_MD_BYTES
        })
    {
        return None;
    }
    if let Some(provenance) = &settings.provenance
        && (provenance.entries.len() > MAX_SKILLS
            || !provenance.entries.iter().all(|(key, entry)| {
                safe_name(key)
                    && key == &key.to_ascii_lowercase()
                    && entry.skill_name.to_ascii_lowercase() == *key
                    && entry.trust_tier != SkillTrustTier::Builtin
                    && entry.is_well_formed()
            }))
    {
        return None;
    }
    Some(settings)
}

pub(crate) fn parse_for_put(bytes: &[u8]) -> Result<Settings, PutError> {
    let settings = parse_structure(bytes).ok_or(PutError::Invalid)?;
    // Reject caller-supplied provenance; the daemon computes it from scanned bytes.
    if settings.provenance.is_some() {
        return Err(PutError::Invalid);
    }
    // Screen merged content in verify_before_save, after restoring existing tiers.
    Ok(settings)
}

/// Reads the saved skills. A skill whose trust tier no file records is external.
pub(crate) fn load(path: &Path) -> std::io::Result<Option<Settings>> {
    storage::verify_parent_no_reparse(path)?;
    if !storage::regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage::read(path, MAX_BODY_BYTES)?;
    let mut settings = provenance::parse_disk_settings(&bytes)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
    provenance::merge_provenance(&mut settings, load_sidecar(path)?, &bytes);
    Ok(Some(settings))
}

/// Reads the sidecar of the `skills.json` at `path`, which itself may be missing.
fn load_sidecar(path: &Path) -> io::Result<Option<SkillsProvenanceFile>> {
    let path = provenance::provenance_path(path);
    storage::verify_parent_no_reparse(&path)?;
    if !storage::regular_exists_no_follow(&path)? {
        return Ok(None);
    }
    provenance::parse_provenance_file(&storage::read(&path, MAX_BODY_BYTES)?)
        .map(Some)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
}

/// Saved settings, and the skills recorded as external.
pub(crate) struct Saved {
    pub settings: Option<Settings>,
    sidecar: Option<SkillsProvenanceFile>,
}

pub(crate) fn load_for_put(path: &Path) -> io::Result<Saved> {
    Ok(Saved {
        settings: load(path)?,
        sidecar: load_sidecar(path)?,
    })
}

impl Saved {
    /// Carries external trust over to `next`, by id, name or custom instructions. Returns
    /// false when `next` asks for more trust than recorded. A skill that is external only
    /// because no file records its tier takes the tier that `next` names, and so does one
    /// that an earlier save removed.
    pub(crate) fn keep_external(&self, next: &mut Settings) -> bool {
        let recorded = |skill: &Skill| self.sidecar.as_ref().is_some_and(|s| s.is_external(skill));
        let saved = self.settings.iter().flat_map(|s| &s.skills);
        let mut removed = RemovedExternal::default();
        let mut external = RemovedExternal::default();
        if let Some(sidecar) = &self.sidecar {
            removed = sidecar.removed.clone();
            removed.add_missing(sidecar.external(), next);
        }
        if let Some(settings) = &self.settings {
            external = RemovedExternal::of(settings, recorded);
            let untrusted =
                |skill: &Skill| skill.effective_trust_tier() == SkillTrustTier::UntrustedExternal;
            removed.add_missing(RemovedExternal::of(settings, untrusted), next);
        }
        let bodies: Vec<_> = next
            .skills
            .iter()
            .map(|skill| provenance::body_digest(next, skill))
            .collect();
        for (skill, body) in next.skills.iter_mut().zip(&bodies) {
            let body = body.as_ref();
            let prior = saved
                .clone()
                .filter(|old| old.id == skill.id || old.name.eq_ignore_ascii_case(&skill.name));
            if recorded(skill) || prior.clone().any(recorded) || external.has_body(body) {
                if skill
                    .trust_tier
                    .is_some_and(|t| t != SkillTrustTier::UntrustedExternal)
                {
                    return false;
                }
                skill.trust_tier = Some(SkillTrustTier::UntrustedExternal);
            } else if skill.effective_trust_tier() == SkillTrustTier::UntrustedExternal {
                // Nothing to carry over.
            } else if skill.trust_tier.is_some() {
                removed.forget(skill, body);
            } else if removed.matches(skill, body)
                || (removed.overflowed && prior.clone().next().is_none())
            {
                skill.trust_tier = Some(SkillTrustTier::UntrustedExternal);
            } else {
                skill.trust_tier = prior.filter_map(|old| old.trust_tier).next();
            }
        }
        next.removed = removed;
        true
    }
}

/// Atomically persist rollback-compatible `skills.json` alongside daemon-owned
/// `skills_provenance.json` (provenance ledger + non-default trust tiers). The sidecar
/// goes first. If the second write fails, it no longer matches `skills.json`, so
/// [`load`] trusts none of the skills there that it does not record.
pub(crate) fn save(dir: &Path, settings: &Settings) -> io::Result<()> {
    let disk_bytes = provenance::to_disk_bytes(settings)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let prov_bytes = provenance::to_provenance_bytes(settings)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    storage::ensure_dir_no_reparse(dir)?;
    storage::atomic_private(&dir.join(SKILLS_PROVENANCE_FILE), &prov_bytes)?;
    storage::atomic_private(&dir.join("skills.json"), &disk_bytes)?;
    Ok(())
}

// CLI launches come from several services (including probes and delegates).
// Bind only the daemon's state location for its lifetime, never a cached policy.
static STATE: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);
pub(crate) struct Scope;
pub(crate) fn bind_state_dir(home: &Path, dir: &Path) -> io::Result<Scope> {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.is_some() {
        return Err(storage::invalid("daemon state already bound"));
    }
    *state = Some((home.to_owned(), std::path::absolute(dir)?));
    Ok(Scope)
}
impl Drop for Scope {
    fn drop(&mut self) {
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
pub(crate) fn state_dir(home: &Path) -> Option<PathBuf> {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(bound, _)| bound == home)
        .map(|(_, dir)| dir.clone())
}

fn safe_name(name: &str) -> bool {
    is_safe_skill_name(name)
}

fn clean(text: &str) -> bool {
    !text.contains('\0')
        && !fw_core::secrets::looks_like_raw_secret(text, false)
        && !fw_core::secrets::has_url_credentials(text)
        && fw_core::redact::scrub_secrets_only_cow(text) == text
}

fn custom_document_checked(
    skill: &Skill,
    body: &str,
) -> Result<(Vec<u8>, SkillGuardReport), PutError> {
    let name = skill.name.to_ascii_lowercase();
    let desc = serde_json::to_string(&skill.trigger_description).map_err(|_| PutError::Invalid)?;
    let doc = format!("---\nname: {name}\ndescription: {desc}\n---\n{body}\n");
    if body.trim().is_empty()
        || doc.len() > workspace::MAX_SKILL_MD_BYTES
        || !clean(&doc)
        || !fw_core::skills_validator::validate_skill(doc.as_bytes(), Some(&name)).is_valid()
    {
        return Err(PutError::Invalid);
    }
    let tier = skill.effective_trust_tier();
    let report = scan_skill(doc.as_bytes(), tier);
    if !report.is_complete() || report.verdict == SkillGuardVerdict::Block {
        return Err(PutError::GuardBlocked(Box::new(GuardBlocked {
            skill_name: name,
            trust_tier: tier,
            report,
        })));
    }
    Ok((doc.into_bytes(), report))
}

const MAX_SKILL_ROOT_ENTRIES: usize = workspace::MAX_SKILL_DIR_SCAN_ENTRIES;

/// Walk configured skill roots directly without `workspace::discover` pre-dropping
/// blocked, oversized, malformed, or symlinked skill folders. Valid `SKILL.md`
/// folders take precedence over empty/unusable folders in earlier roots so
/// save-time screening matches discovery, while broken folders with no valid
/// counterpart remain indexed fail-closed.
fn find_installed_skill_folders(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut folders: BTreeMap<String, (bool, PathBuf)> = BTreeMap::new();
    let record_valid =
        |map: &mut BTreeMap<String, (bool, PathBuf)>, key: String, path: PathBuf| match map
            .get_mut(&key)
        {
            Some((true, _)) => {}
            Some(entry) => *entry = (true, path),
            None => {
                map.insert(key, (true, path));
            }
        };
    for dir in dirs {
        if dir.as_os_str().is_empty()
            || dir
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        let Ok(dir) = std::path::absolute(dir) else {
            continue;
        };
        if storage::verify_local_path(&dir, false).is_err()
            || storage::verify_dir_no_reparse(&dir).is_err()
        {
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let Ok(mut entries) = read_dir
            .take(MAX_SKILL_ROOT_ENTRIES + 1)
            .collect::<io::Result<Vec<_>>>()
        else {
            continue;
        };
        if entries.len() > MAX_SKILL_ROOT_ENTRIES {
            continue;
        }
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let sub_dir = entry.path();
            let folder_name = entry
                .file_name()
                .to_str()
                .filter(|s| safe_name(s))
                .map(|s| s.to_ascii_lowercase());
            let Ok(meta) = std::fs::symlink_metadata(&sub_dir) else {
                continue;
            };
            if storage::is_reparse_or_symlink(&meta) {
                if let Some(name) = folder_name {
                    folders.entry(name).or_insert((false, sub_dir));
                }
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            let skill_md = sub_dir.join("SKILL.md");
            if matches!(storage::regular_exists_no_follow(&skill_md), Ok(true)) {
                match crate::t3_provider::open_source(&skill_md)
                    .and_then(|file| storage::read_bounded(file, MAX_SCAN_BYTES))
                {
                    Ok(bytes) => {
                        if let Some((name, _, _)) = workspace::validated_skill_metadata(
                            &bytes,
                            entry.file_name().as_os_str(),
                        ) && safe_name(&name)
                        {
                            record_valid(&mut folders, name.to_ascii_lowercase(), sub_dir.clone());
                        }
                    }
                    Err(_) => {
                        if let Some(name) = folder_name {
                            folders.entry(name).or_insert((false, sub_dir));
                        }
                    }
                }
            } else if let Some(name) = folder_name {
                folders.entry(name).or_insert((false, sub_dir));
            }
        }
    }
    folders.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

fn oversized_skill_md_report(
    mut report: SkillGuardReport,
    tier: SkillTrustTier,
) -> SkillGuardReport {
    report
        .findings
        .push(threat_rules::FILE_BYTES.finding(None, None));
    report.verdict = evaluate_verdict(&report.findings, tier);
    report.content_sha256.clear();
    report
}

impl Settings {
    fn unchanged_custom(&self, skill: &Skill, body: &str) -> bool {
        self.instructions
            .as_ref()
            .and_then(|b| b.get(&skill.id))
            .is_some_and(|b| b == body)
            && self.skills.iter().any(|prior| {
                prior.id == skill.id
                    && prior.name == skill.name
                    && prior.trigger_description == skill.trigger_description
                    && prior.effective_trust_tier() == skill.effective_trust_tier()
                    && (prior.enabled || !skill.enabled)
            })
    }
}

/// Fail-closed pre-activation scan for `PUT /v1/skills`.
///
/// Screens every custom skill body and inspects every enabled installed skill
/// folder directly (without `workspace::discover` pre-dropping blocked/oversized
/// skills) before `skills.json` is written, recording deterministic SHA-256
/// provenance entries for verified skills.
pub(crate) fn verify_before_save(
    dirs: &[PathBuf],
    settings: &mut Settings,
    previous: Option<&Settings>,
) -> Result<(), PutError> {
    let folders = find_installed_skill_folders(dirs);
    let mut provenance = SkillProvenanceLedger::default();
    for skill in &settings.skills {
        let name = skill.name.to_ascii_lowercase();
        let tier = skill.effective_trust_tier();
        if let Some(body) = settings
            .instructions
            .as_ref()
            .and_then(|bodies| bodies.get(&skill.id))
        {
            let report = match custom_document_checked(skill, body) {
                Ok((_, report)) => report,
                // A rule change can quarantine an already saved body. Preserve it
                // without provenance when editing other skills, never on activation.
                Err(_) if previous.is_some_and(|old| old.unchanged_custom(skill, body)) => continue,
                Err(err) => return Err(err),
            };
            let entry = report.to_provenance(name.clone(), tier);
            if !entry.is_well_formed() {
                return Err(PutError::GuardBlocked(Box::new(GuardBlocked {
                    skill_name: name,
                    trust_tier: tier,
                    report,
                })));
            }
            provenance.record(entry);
            continue;
        }
        if !skill.enabled {
            continue;
        }
        if let Some(folder) = folders.get(&name) {
            let scanned = scan_skill_directory_with_files(folder, tier);
            if !scanned.report.is_complete() || scanned.report.verdict == SkillGuardVerdict::Block {
                return Err(PutError::GuardBlocked(Box::new(GuardBlocked {
                    skill_name: name,
                    trust_tier: tier,
                    report: scanned.report,
                })));
            }
            if scanned
                .files
                .iter()
                .any(|(rel, _)| bundle::is_blocked_companion_name(rel))
            {
                let mut report = scanned.report;
                report
                    .findings
                    .push(threat_rules::UNSAFE_ENTRY.finding(None, None));
                report.verdict = evaluate_verdict(&report.findings, tier);
                report.content_sha256.clear();
                return Err(PutError::GuardBlocked(Box::new(GuardBlocked {
                    skill_name: name,
                    trust_tier: tier,
                    report,
                })));
            }
            let skill_md_ok = scanned
                .files
                .iter()
                .find(|(rel, _)| rel == "SKILL.md")
                .is_some_and(|(_, bytes)| bytes.len() <= workspace::MAX_SKILL_MD_BYTES);
            if !skill_md_ok {
                let report = oversized_skill_md_report(scanned.report, tier);
                return Err(PutError::GuardBlocked(Box::new(GuardBlocked {
                    skill_name: name,
                    trust_tier: tier,
                    report,
                })));
            }
            let entry = scanned.report.to_provenance(name.clone(), tier);
            if !entry.is_well_formed() {
                return Err(PutError::GuardBlocked(Box::new(GuardBlocked {
                    skill_name: name,
                    trust_tier: tier,
                    report: scanned.report,
                })));
            }
            provenance.record(entry);
        }
    }
    settings.provenance = Some(provenance);
    Ok(())
}

fn provenance_verified(
    settings: Option<&Settings>,
    name: &str,
    tier: SkillTrustTier,
    digest: &str,
) -> bool {
    match settings.and_then(|s| s.provenance.as_ref()) {
        Some(ledger) => ledger.verify_for(name, tier, digest) == ProvenanceStatus::Verified,
        // Fail closed when sibling `skills_provenance.json` is missing or unverified.
        None => false,
    }
}

fn origin(root: &Path) -> (&'static str, &'static str) {
    for (provider, suffix) in [
        ("Shared", "Documents/.agents/skills"),
        ("Claude", ".claude/skills"),
        ("Codex", ".codex/skills"),
        ("Gemini", ".gemini/skills"),
        ("Gemini", ".gemini/config/skills"),
    ] {
        if root.ends_with(suffix) {
            return (provider, suffix);
        }
    }
    if root.parent().and_then(Path::parent) == std::env::home_dir().as_deref() {
        ("Shared", ".agents/skills")
    } else {
        ("Shared", "<skill_dir>/.agents/skills")
    }
}

struct Entry {
    name: String,
    description: String,
    source: &'static str,
    root: &'static str,
    enabled: bool,
    trust_tier: SkillTrustTier,
    guard: SkillGuardReport,
    data: Option<bundle::Bundle>,
}

fn entries(dirs: &[PathBuf], settings: Option<&Settings>) -> Vec<Entry> {
    let mut result = BTreeMap::new();
    let mut budget = bundle::Budget::default();
    for InstalledSkill { item, folder } in workspace::discover(dirs) {
        let Some(name) = item["name"].as_str().filter(|s| safe_name(s)) else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        let (source, root) = origin(folder.parent().unwrap());
        let preference =
            settings.and_then(|s| s.skills.iter().find(|p| p.name.eq_ignore_ascii_case(&name)));
        if preference.is_some_and(|p| {
            settings
                .and_then(|s| s.instructions.as_ref())
                .is_some_and(|bodies| bodies.contains_key(&p.id))
        }) {
            continue;
        }
        let tier = preference
            .map(Skill::effective_trust_tier)
            .unwrap_or(SkillTrustTier::TrustedLocal);
        let scanned = scan_skill_directory_with_files(&folder, tier);
        let guard = scanned.report;
        let provenance_ok = provenance_verified(settings, &name, tier, &guard.content_sha256);
        let enabled = preference.is_some_and(|p| p.enabled);
        let data = preference
            .filter(|p| {
                p.enabled
                    && guard.is_complete()
                    && guard.verdict != SkillGuardVerdict::Block
                    && provenance_ok
            })
            .and_then(|p| budget.installed_from_files(p, &folder, &scanned.files));
        result.insert(
            name.clone(),
            Entry {
                name,
                source,
                root,
                enabled,
                trust_tier: tier,
                guard,
                data,
                description: item["desc"].as_str().unwrap_or_default().to_owned(),
            },
        );
    }
    if let Some(settings) = settings {
        for skill in &settings.skills {
            let name = skill.name.to_ascii_lowercase();
            let Some(body) = settings
                .instructions
                .as_ref()
                .and_then(|b| b.get(&skill.id))
            else {
                continue;
            };
            let tier = skill.effective_trust_tier();
            let (bytes, guard) = match custom_document_checked(skill, body) {
                Ok(pair) => pair,
                Err(_) => continue,
            };
            let provenance_ok =
                provenance_verified(Some(settings), &name, tier, &guard.content_sha256);
            let data = (skill.enabled && provenance_ok)
                .then(|| budget.custom(skill, bytes))
                .flatten();
            result.insert(
                name.clone(),
                Entry {
                    name,
                    source: "Custom",
                    root: "Orbis",
                    enabled: skill.enabled,
                    trust_tier: tier,
                    guard,
                    description: skill.trigger_description.clone(),
                    data,
                },
            );
        }
    }
    result.into_values().collect()
}

pub(crate) fn catalog(dirs: &[PathBuf], settings: Option<&Settings>, isolate: bool) -> Vec<Value> {
    entries(dirs, settings)
        .into_iter()
        .map(|entry| {
            let providers: &[&str] = match (&entry.data, entry.enabled) {
                (Some(bundle), true) if isolate && bundle.ml => &["Codex", "Gemini"],
                (Some(_), true) => &["Codex", "Gemini", "Claude"],
                _ => &[],
            };
            json!({
                "name": entry.name,
                "desc": entry.description,
                "source": entry.source,
                "root": entry.root,
                "enabled": entry.enabled,
                "providers": providers,
                "guard": {
                    "verdict": entry.guard.verdict,
                    "complete": entry.guard.is_complete(),
                    "trust_tier": entry.trust_tier,
                    "content_sha256": entry.guard.content_sha256,
                    "findings": entry.guard.findings,
                }
            })
        })
        .collect()
}

pub(crate) fn stage(home: &Path, state: &Path, provider: &str, root: &Path) -> io::Result<()> {
    let destinations: &[&str] = match provider {
        "codex" => &[".agents/skills", ".codex/skills", "skills"],
        "claude" => &[".agents/skills", ".claude/skills", "skills"],
        "gemini" | "agy" => &[".agents/skills", ".gemini/skills", ".gemini/config/skills"],
        _ => return Err(storage::invalid("unknown skill target")),
    };
    let Some(settings) = load(&state.join("skills.json"))? else {
        return Ok(());
    };
    if !settings.skills.iter().any(|s| s.enabled) {
        return Ok(());
    }
    let local = runtime::resolve_skill_dir_for_state_dir(state).unwrap_or_default();
    let dirs = runtime::paths::default_skills_dirs_from_home(Some(home), &local);
    let isolate = crate::toggles::ml_isolation_enabled(state);
    for entry in entries(&dirs, Some(&settings)) {
        let Some(bundle) = entry.data else { continue };
        if !entry.enabled || (isolate && provider == "claude" && bundle.ml) {
            continue;
        }
        for destination in destinations {
            let base = root.join(destination).join(&entry.name);
            for (relative, bytes) in &bundle.files {
                let path = base.join(relative);
                storage::ensure_dir_no_reparse(path.parent().unwrap())?;
                storage::atomic_private_local(&path, bytes)?;
            }
        }
    }
    Ok(())
}
