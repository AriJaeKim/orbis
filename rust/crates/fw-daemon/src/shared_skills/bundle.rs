//! Inspect exactly the bytes we will write. A companion can make the whole skill
//! ineligible for Claude, so finish screening before publishing any part.
use super::*;
use crate::dispatch_eval::ml_isolation::marker;
use fw_core::skills_guard::{MAX_SCAN_BYTES, MAX_SKILL_SCAN_FILES};
use std::fs;

const MAX_FILES: usize = 512;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 5;

#[derive(Clone, Copy, Default)]
pub(super) struct Budget {
    files: usize,
    bytes: usize,
}
pub(super) struct Bundle {
    pub ml: bool,
    pub files: Vec<(PathBuf, Vec<u8>)>,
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

    pub(super) fn installed(
        &mut self,
        skill: &Skill,
        folder: &Path,
        bytes: Vec<u8>,
    ) -> Option<Bundle> {
        let mut candidate = *self;
        let bundle = candidate.scan_installed(skill, folder, bytes)?;
        *self = candidate;
        Some(bundle)
    }

    fn scan_installed(&mut self, skill: &Skill, folder: &Path, bytes: Vec<u8>) -> Option<Bundle> {
        let mut bundle = self.custom(skill, bytes)?;
        bundle.ml |= marker(folder.file_name()?.to_str()?);
        let mut remaining = MAX_SKILL_SCAN_FILES;
        let mut pending = vec![folder.to_owned()];
        while let Some(dir) = pending.pop() {
            storage::verify_dir_no_reparse(&dir).ok()?;
            let mut entries = fs::read_dir(&dir)
                .ok()?
                .take(remaining + 1)
                .collect::<io::Result<Vec<_>>>()
                .ok()?;
            remaining = remaining.checked_sub(entries.len())?;
            entries.sort_by_key(fs::DirEntry::file_name);
            for entry in entries {
                let path = entry.path();
                let rel = path.strip_prefix(folder).ok()?;
                let name = entry.file_name();
                let name = name.to_str()?;
                if rel == Path::new("SKILL.md") || name.starts_with('.') {
                    continue;
                }
                let stem = name.split('.').next()?;
                if rel.components().count() > MAX_DEPTH
                    || name.ends_with('.')
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                    || !(safe_name(stem) || (stem.starts_with('_') && stem.len() <= 64))
                {
                    return None;
                }
                let meta = fs::symlink_metadata(&path).ok()?;
                if storage::is_reparse_or_symlink(&meta) {
                    return None;
                }
                if meta.is_dir() {
                    pending.push(path);
                    continue;
                }
                // No auth/config files, opaque archives, binaries, or special files.
                let lower = name.to_ascii_lowercase();
                if !meta.is_file()
                    || !matches!(
                        Path::new(&lower).extension().and_then(|s| s.to_str()),
                        Some(
                            "md" | "txt"
                                | "py"
                                | "sh"
                                | "ps1"
                                | "js"
                                | "mjs"
                                | "ts"
                                | "css"
                                | "html"
                                | "csv"
                        )
                    )
                {
                    continue;
                }
                if name.eq_ignore_ascii_case("SKILL.md")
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
                {
                    return None;
                }
                let file = crate::t3_provider::open_source(&path).ok()?;
                let bytes = storage::read_bounded(file, MAX_SCAN_BYTES).ok()?;
                let report = scan_skill(&bytes, SkillTrustTier::TrustedLocal);
                if !report.is_complete() || report.verdict == SkillGuardVerdict::Block {
                    return None;
                }
                self.add(&mut bundle, rel.to_owned(), bytes)?;
            }
        }
        Some(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn rejected_scan_preserves_remaining_file_and_byte_budget() {
        let temp = TempDir::new("skill-budget");
        let skill = Skill {
            id: "release".into(),
            name: "release".into(),
            path: ".agents/skills/release/SKILL.md".into(),
            trigger_description: "Check releases".into(),
            enabled: true,
        };
        let mut budget = Budget {
            files: MAX_FILES - 2,
            bytes: MAX_BYTES - 2,
        };
        fs::write(temp.path().join("a.md"), "a").unwrap();
        let rejected = temp.path().join("tokens.PY");
        fs::write(&rejected, "b").unwrap();
        assert!(budget.installed(&skill, temp.path(), vec![b'x']).is_none());
        assert_eq!((budget.files, budget.bytes), (MAX_FILES - 2, MAX_BYTES - 2));
        let valid = TempDir::new("valid-skill");
        fs::write(valid.path().join("guide.MD"), "b").unwrap();
        assert!(budget.installed(&skill, valid.path(), vec![b'x']).is_some());
        assert_eq!((budget.files, budget.bytes), (MAX_FILES, MAX_BYTES));
    }
}
