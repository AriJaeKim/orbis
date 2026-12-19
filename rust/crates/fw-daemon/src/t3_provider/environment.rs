//! Discovery must see exactly the settings inherited by this child. In
//! particular, a rejected home is a launch error even when bridging is off.
use super::*;
use std::ffi::OsString;

fn home_keys(program: &str) -> &'static [&'static str] {
    match program {
        "codex" => &["CODEX_HOME"],
        "claude" => &["CLAUDE_CONFIG_DIR"],
        "agy" | "gemini" | "antigravity" => &[
            "GEMINI_HOME",
            "ANTIGRAVITY_APP_DATA_DIR",
            "AGY_HOME",
            "AGY_CONFIG_DIR",
        ],
        _ => &[],
    }
}

// Resolve existing aliases (including Windows short names), retaining the
// missing suffix because the CLI may create it on first use.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    storage::verify_local_path(path, false)?;
    storage::verify_dir_no_reparse(path)?;
    for ancestor in path.ancestors() {
        match fs::canonicalize(ancestor) {
            Ok(base) => return Ok(base.join(path.strip_prefix(ancestor).expect("ancestor"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Err(storage::invalid("unresolved provider home"))
}

fn validate(home: &Path, path: &Path) -> io::Result<()> {
    let protected = resolved(&home.join(".t3/userdata"))?;
    let candidate = resolved(path)?;
    let mut parts = candidate.components();
    if protected.components().all(|p| {
        parts.next().is_some_and(|part| {
            let actual = part.as_os_str().to_string_lossy();
            actual
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(&p.as_os_str().to_string_lossy())
        })
    }) {
        return Err(storage::invalid("protected provider home"));
    }
    Ok(())
}

pub(super) fn checked(
    home: Option<&Path>,
    program: &str,
    quota: Option<&T3QuotaConfig>,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> io::Result<Option<Auth>> {
    for &key in home_keys(program) {
        if let Some(value) = lookup(key).filter(|v| !v.is_empty()) {
            let home = home.ok_or_else(|| storage::invalid("unknown provider home"))?;
            validate(home, Path::new(&value))?;
        }
    }
    Ok(home.zip(quota).and_then(|(home, quota)| {
        resolve(home, program, quota, |key| {
            lookup(key).is_some_and(|v| !v.is_empty())
        })
    }))
}

pub(crate) fn discover(program: &str, quota: Option<&T3QuotaConfig>) -> io::Result<Option<Auth>> {
    checked(env::home_dir().as_deref(), program, quota, |key| {
        env::var_os(key)
    })
}

pub(crate) fn configure_delegate(
    cmd: &mut Command,
    program: &str,
    quota: Option<&T3QuotaConfig>,
) -> io::Result<Option<PrivateHome>> {
    let auth = delegate_auth(env::home_dir().as_deref(), cmd, program, quota)?;
    match auth {
        Some(auth) => auth.configure(cmd),
        None => Ok(None),
    }
}

pub(super) fn delegate_auth(
    home: Option<&Path>,
    cmd: &Command,
    program: &str,
    quota: Option<&T3QuotaConfig>,
) -> io::Result<Option<Auth>> {
    // build_std_command calls env_clear() before applying its allowlist.
    checked(home, program, quota, |key| {
        cmd.get_envs()
            .find(|(name, _)| *name == key)?
            .1
            .map(OsString::from)
    })
}
