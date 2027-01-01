//! Inspect exactly the bytes we will write. A companion can make the whole skill
//! ineligible for Claude, so finish screening before publishing any part.
use super::*;
use crate::dispatch_eval::ml_isolation::marker;
use fw_core::skills_guard::{MAX_SCAN_BYTES, MAX_SKILL_SCAN_FILES, scan_skill_bundle};

const MAX_FILES: usize = 512;
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Default)]
pub(super) struct Budget {
    files: usize,
    bytes: usize,
}
pub(super) struct Bundle {
    pub ml: bool,
    pub files: Vec<(PathBuf, Vec<u8>)>,
}

pub(super) fn find_installed_skill_folders(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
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

pub(super) fn is_blocked_companion_name(rel_str: &str) -> bool {
    if rel_str == "SKILL.md" {
        return false;
    }
    let Some(name) = rel_str.rsplit('/').next() else {
        return true;
    };
    let lower = name.to_ascii_lowercase();
    name.eq_ignore_ascii_case("SKILL.md")
        || lower.split(['.', '-', '_']).any(|part| {
            matches!(
                part,
                "secret"
                    | "secrets"
                    | "credentials"
                    | "password"
                    | "passwords"
                    | "token"
                    | "tokens"
                    | "auth"
                    | "apikey"
            )
        })
}

impl Budget {
    fn add(&mut self, bundle: &mut Bundle, path: PathBuf, bytes: Vec<u8>) -> Option<()> {
        let text = std::str::from_utf8(&bytes).ok()?;
        let relative = path.to_str()?;
        if self.files >= MAX_FILES
            || self.bytes + bytes.len() > MAX_BYTES
            || !clean(text)
            || !clean(relative)
        {
            return None;
        }
        bundle.ml |= marker(relative) || marker(text);
        self.files += 1;
        self.bytes += bytes.len();
        bundle.files.push((path, bytes));
        Some(())
    }

    pub(super) fn custom(&mut self, skill: &Skill, bytes: Vec<u8>) -> Option<Bundle> {
        let mut bundle = Bundle {
            ml: marker(&skill.name) || marker(&skill.id) || marker(&skill.trigger_description),
            files: Vec::new(),
        };
        self.add(&mut bundle, "SKILL.md".into(), bytes)?;
        Some(bundle)
    }

    /// Stage directly from the single-pass in-memory files captured by
    /// `scan_skill_directory_with_files`, eliminating TOCTOU disk re-reads.
    pub(super) fn installed_from_files(
        &mut self,
        skill: &Skill,
        folder: &Path,
        scanned_files: &[(String, Vec<u8>)],
    ) -> Option<Bundle> {
        let mut candidate = *self;
        let bundle = candidate.build_installed_from_files(skill, folder, scanned_files)?;
        *self = candidate;
        Some(bundle)
    }

    fn build_installed_from_files(
        &mut self,
        skill: &Skill,
        folder: &Path,
        scanned_files: &[(String, Vec<u8>)],
    ) -> Option<Bundle> {
        if scanned_files.len() > MAX_SKILL_SCAN_FILES {
            return None;
        }
        let (_, skill_md_bytes) = scanned_files.iter().find(|(rel, _)| rel == "SKILL.md")?;
        if skill_md_bytes.len() > workspace::MAX_SKILL_MD_BYTES {
            return None;
        }
        let mut bundle = self.custom(skill, skill_md_bytes.clone())?;
        bundle.ml |= marker(folder.file_name()?.to_str()?);
        for (rel_str, bytes) in scanned_files {
            if rel_str == "SKILL.md" {
                continue;
            }
            if bytes.len() > MAX_SCAN_BYTES {
                return None;
            }
            if !fw_core::skills_guard::is_skill_bundle_file(rel_str) {
                return None;
            }
            if is_blocked_companion_name(rel_str) {
                return None;
            }
            let report = scan_skill(bytes, skill.effective_trust_tier());
            if !report.is_complete() || report.verdict == SkillGuardVerdict::Block {
                return None;
            }
            self.add(&mut bundle, PathBuf::from(rel_str), bytes.clone())?;
        }
        let staged: Vec<(String, &[u8])> = bundle
            .files
            .iter()
            .filter_map(|(rel, bytes)| Some((rel.to_str()?.replace('\\', "/"), bytes.as_slice())))
            .collect();
        let staged_refs: Vec<(&str, &[u8])> = staged
            .iter()
            .map(|(rel, bytes)| (rel.as_str(), *bytes))
            .collect();
        let final_report = scan_skill_bundle(&staged_refs, skill.effective_trust_tier());
        if !final_report.is_complete() || final_report.verdict == SkillGuardVerdict::Block {
            return None;
        }
        Some(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::fs;

    #[test]
    fn rejected_scan_preserves_remaining_file_and_byte_budget() {
        let temp = TempDir::new("skill-budget");
        let skill = Skill {
            id: "release".into(),
            name: "release".into(),
            path: ".agents/skills/release/SKILL.md".into(),
            trigger_description: "Check releases".into(),
            enabled: true,
            trust_tier: None,
        };
        let mut budget = Budget {
            files: MAX_FILES - 2,
            bytes: MAX_BYTES - 2,
        };
        fs::write(temp.path().join("SKILL.md"), "x").unwrap();
        fs::write(temp.path().join("a.md"), "a").unwrap();
        fs::write(temp.path().join("tokens.PY"), "b").unwrap();
        let bad_scanned = scan_skill_directory_with_files(temp.path(), SkillTrustTier::TrustedLocal);
        assert!(
            budget
                .installed_from_files(&skill, temp.path(), &bad_scanned.files)
                .is_none()
        );
        assert_eq!((budget.files, budget.bytes), (MAX_FILES - 2, MAX_BYTES - 2));
        let valid = TempDir::new("valid-skill");
        fs::write(valid.path().join("SKILL.md"), "x").unwrap();
        fs::write(valid.path().join("guide.MD"), "b").unwrap();
        let ok_scanned = scan_skill_directory_with_files(valid.path(), SkillTrustTier::TrustedLocal);
        assert!(
            budget
                .installed_from_files(&skill, valid.path(), &ok_scanned.files)
                .is_some()
        );
        assert_eq!((budget.files, budget.bytes), (MAX_FILES, MAX_BYTES));
    }
}
