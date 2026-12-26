//! Shared skills use the same daemon state and ordered roots as /v1/skills.
use crate::{
    live_routes::workspace::{self, InstalledSkill},
    runtime, storage,
};
use fw_core::json::{Limits, parse_strict};
use fw_core::skills_guard::{SkillGuardVerdict, SkillTrustTier, scan_skill};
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
#[cfg(test)]
mod tests;

const MAX_SKILLS: usize = 128;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Skill {
    pub id: String,
    pub name: String,
    path: String,
    trigger_description: String,
    enabled: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub skills: Vec<Skill>,
    // Separate to keep the desktop five-field skill contract intact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<BTreeMap<String, String>>,
}

fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn parse(bytes: &[u8]) -> Option<Settings> {
    let value = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            max_depth: 5,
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
        });
    if !valid {
        return None;
    }
    for (id, body) in settings.instructions.iter().flatten() {
        let skill = settings.skills.iter().find(|s| &s.id == id)?;
        custom_document(skill, body)?;
    }
    Some(settings)
}

pub(crate) fn load(path: &Path) -> std::io::Result<Option<Settings>> {
    storage::verify_parent_no_reparse(path)?;
    if !storage::regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage::read(path, MAX_BODY_BYTES)?;
    parse(&bytes)
        .map(Some)
        .ok_or_else(|| std::io::ErrorKind::InvalidData.into())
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
    let lower = name.to_ascii_lowercase();
    identifier(name)
        && !matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        && !lower
            .strip_prefix("com")
            .or_else(|| lower.strip_prefix("lpt"))
            .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
}

fn clean(text: &str) -> bool {
    !text.contains('\0')
        && !fw_core::secrets::looks_like_raw_secret(text, false)
        && !fw_core::secrets::has_url_credentials(text)
        && fw_core::redact::scrub_secrets_only_cow(text) == text
}

fn custom_document(skill: &Skill, body: &str) -> Option<Vec<u8>> {
    let name = skill.name.to_ascii_lowercase();
    let desc = serde_json::to_string(&skill.trigger_description).ok()?;
    let doc = format!("---\nname: {name}\ndescription: {desc}\n---\n{body}\n");
    if body.trim().is_empty()
        || doc.len() > workspace::MAX_SKILL_MD_BYTES
        || !clean(&doc)
        || !fw_core::skills_validator::validate_skill(doc.as_bytes(), Some(&name)).is_valid()
    {
        return None;
    }
    let report = scan_skill(doc.as_bytes(), SkillTrustTier::TrustedLocal);
    (report.is_complete() && report.verdict != SkillGuardVerdict::Block).then(|| doc.into_bytes())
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
    data: Option<bundle::Bundle>,
}

fn entries(dirs: &[PathBuf], settings: Option<&Settings>) -> Vec<Entry> {
    let mut result = BTreeMap::new();
    let mut budget = bundle::Budget::default();
    for InstalledSkill {
        item,
        folder,
        bytes,
    } in workspace::discover(dirs)
    {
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
        let enabled = preference.is_some_and(|p| p.enabled);
        let data = preference
            .filter(|p| p.enabled)
            .and_then(|p| budget.installed(p, &folder, bytes));
        result.insert(
            name.clone(),
            Entry {
                name,
                source,
                root,
                enabled,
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
            let data = skill
                .enabled
                .then(|| custom_document(skill, body))
                .flatten()
                .and_then(|bytes| budget.custom(skill, bytes));
            result.insert(
                name.clone(),
                Entry {
                    name,
                    source: "Custom",
                    root: "Orbis",
                    enabled: skill.enabled,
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
            json!({"name":entry.name,"desc":entry.description,"source":entry.source,
            "root":entry.root,"enabled":entry.enabled,"providers":providers})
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
