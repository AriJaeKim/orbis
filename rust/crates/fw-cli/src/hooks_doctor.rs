//! `fleet-watch hooks doctor` and `fleet-watch hooks repair`.
//!
//! Both use the shared [`fw_hooks::doctor`] classifier, the same rules the daemon's
//! `GET /v1/hooks/health` applies. `doctor` is read-only and exits 5 when any
//! registered command targets a `missing` path or an `ephemeral_worktree`, naming the
//! client, file, event and path. `repair` defaults to a dry run; `--apply` backs up
//! each changed file to `<file>.bak-<UTC stamp>` and replaces it atomically, rewriting
//! only dead or ephemeral targets to their copies under `<skill-dir>/hooks-pack/adapters/ or feature-lane-runtime/tools/` or
//! `<skill-dir>/bin/fw-hook-shim[.exe]`.

use crate::hooks::{option_value, BoxResult};
use crate::{default_skill_dir, invalid_args, CliOutput, EXIT_ERROR, EXIT_OK};
use fw_hooks::doctor::{self, HookFile};
use fw_hooks::doctor_repair::repair_hooks;
use fw_hooks::registry;
use serde_json::{json, Value};
use std::path::PathBuf;

/// Parsed `doctor` / `repair` options.
struct Options {
    skill: PathBuf,
    home: Option<PathBuf>,
    t3_root: Option<PathBuf>,
    apply: bool,
    mode: doctor::ReportMode,
}

pub(crate) fn run(args: &[String], help: &str) -> CliOutput {
    render(parse(args, help, false).and_then(|o| doctor_report(&o)), "doctor")
}

pub(crate) fn run_repair(args: &[String], help: &str) -> CliOutput {
    render(parse(args, help, true).and_then(|o| repair_report(&o)), "repair")
}

fn render(result: BoxResult<Value>, verb: &str) -> CliOutput {
    match result {
        Ok(report) => CliOutput {
            exit_code: if report["ok"] == true { EXIT_OK } else { EXIT_ERROR },
            stdout: format!("{}\n", serde_json::to_string_pretty(&report).unwrap_or_default()),
            stderr: String::new(),
        },
        Err(e) => invalid_args(&format!("hooks {verb}: {e}"), false),
    }
}

fn parse(args: &[String], help: &str, repair: bool) -> BoxResult<Options> {
    let (mut skill, mut home, mut t3_root) = (None, None::<PathBuf>, None::<PathBuf>);
    let (mut dry, mut apply) = (false, false);
    let mut mode = doctor::ReportMode::Full;
    let mut it = args.iter().map(String::as_str);
    while let Some(flag) = it.next() {
        let mut value = || option_value(it.next()).map(PathBuf::from).ok_or(help);
        match flag {
            "--skill-dir" if skill.is_none() => skill = Some(value()?),
            "--host-home" if home.is_none() => home = Some(value()?),
            "--t3-providers-dir" if t3_root.is_none() => t3_root = Some(value()?),
            "--dry-run" if repair && !dry => dry = true,
            "--apply" if repair && !apply => apply = true,
            "--compact" if !repair && mode == doctor::ReportMode::Full => mode = doctor::ReportMode::Compact,
            "--summary" if !repair && mode == doctor::ReportMode::Full => mode = doctor::ReportMode::Summary,
            _ => return Err(help.into()),
        }
    }
    if dry && apply {
        return Err("choose --dry-run or --apply, not both".into());
    }
    for dir in [&home, &t3_root].into_iter().flatten() {
        if !dir.is_absolute() || !dir.is_dir() {
            return Err("expected an existing absolute --host-home / --t3-providers-dir directory".into());
        }
    }
    let skill = std::path::absolute(skill.unwrap_or_else(default_skill_dir))?;
    Ok(Options { skill, home, t3_root, apply, mode })
}

/// Files to inspect; an explicit `--host-home` ignores `CLAUDE_CONFIG_DIR`/`CODEX_HOME`.
fn files(o: &Options) -> (Vec<HookFile>, Option<PathBuf>) {
    let home = o.home.clone().or_else(std::env::home_dir);
    let explicit = o.home.is_some();
    let var = move |key: &str| if explicit { None } else { std::env::var_os(key) };
    let t3 = o.t3_root.clone().or_else(|| home.as_deref().map(doctor::default_t3_providers_root));
    (doctor::discover_files(home.as_deref(), &var, t3.as_slice()), home)
}

fn doctor_report(o: &Options) -> BoxResult<Value> {
    let (files, home) = files(o);
    let report = doctor::inspect(&files, &o.skill, home.as_deref());
    let skill_issue = registry::ephemeral_worktree_root(&o.skill).map(|w| w.display().to_string());
    let mut value = o.mode.hook_report(&report)?;
    value["ok"] = json!(report.ok && skill_issue.is_none());
    value["skill_dir_worktree"] = json!(skill_issue);
    Ok(value)
}

fn repair_report(o: &Options) -> BoxResult<Value> {
    if let Some(root) = registry::ephemeral_worktree_root(&o.skill) {
        return Err(format!("skill dir is inside ephemeral worktree {}", root.display()).into());
    }
    let (files, home) = files(o);
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let report = repair_hooks(&files, &o.skill, home.as_deref(), o.apply, &stamp)?;
    let mut value = serde_json::to_value(&report)?;
    // Dry run: ok when everything found can be fixed. Apply: ok when health is clean.
    let ok = report.errors.is_empty() && report.health.clients.iter().all(|c| c.error.is_none())
        && if o.apply { report.health.ok } else { report.unrepairable.is_empty() };
    value["ok"] = json!(ok);
    value["mode"] = json!(if o.apply { "apply" } else { "dry_run" });
    Ok(value)
}

#[cfg(test)]
#[path = "../../fw-hooks/src/tests/doctor_fixture.rs"]
#[allow(dead_code, reason = "shared fixture from fw-hooks: each crate uses a different subset")]
mod doctor_fixture;

#[cfg(test)]
mod tests {
    use super::doctor_fixture::HookFixture;
    use super::*;
    use std::path::Path;

    fn args(fx: &HookFixture, extra: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
        for (flag, dir) in [("--skill-dir", &fx.skill), ("--host-home", &fx.home), ("--t3-providers-dir", &fx.t3_root)] {
            out.extend([flag.to_owned(), dir.display().to_string()]);
        }
        out
    }

    #[test]
    fn invalid_options_fail() {
        for home in ["relative", "--skill-dir", ""] {
            let args = ["--host-home", home].map(String::from);
            assert!(parse(&args, "usage", false).is_err());
        }
        let file = std::env::current_exe().unwrap();
        assert!(parse(&["--host-home".into(), file.display().to_string()], "usage", false).is_err());
        assert!(parse(&["--apply".into()], "usage", false).is_err(), "doctor has no --apply");
        assert!(parse(&["--apply".into(), "--dry-run".into()], "usage", true).is_err());
        assert_eq!(run(&["--bogus".to_owned()], "help").exit_code, crate::EXIT_INVALID_ARGS);
    }

    #[test]
    fn hooks_doctor_flags_every_planted_hook_and_repair_clears_them() {
        let fx = HookFixture::new("fw-cli-hooks-doctor");
        let out = run(&args(&fx, &[]), "help");
        assert_eq!(out.exit_code, EXIT_ERROR, "{}", out.stdout);
        let report: Value = serde_json::from_str(&out.stdout).unwrap();
        for flag in ["--compact", "--summary"] {
            let reduced = run(&args(&fx, &[flag]), "help");
            assert_eq!(reduced.exit_code, out.exit_code);
            assert!(reduced.stdout.len() < out.stdout.len());
            let value: Value = serde_json::from_str(&reduced.stdout).unwrap();
            assert_eq!(value["finding_count"], report["findings"].as_array().unwrap().len());
            assert!(parse(&args(&fx, &[flag]), "help", true).is_err());
        }
        let paths: Vec<String> = report["findings"].as_array().unwrap().iter()
            .map(|f| f["path"].as_str().unwrap().replace('\\', "/")).collect();
        for planted in fx.planted() {
            assert!(paths.contains(&planted.replace('\\', "/")), "{planted} missing from {paths:?}");
        }
        let first = &report["findings"][0];
        for key in ["client", "event", "path", "issue", "file", "field"] {
            assert!(first[key].is_string(), "{key} reported: {first}");
        }
        assert!(report["clients"].as_array().unwrap().iter().any(|c| c["scope"] == "t3_provider"));

        let dry = run_repair(&args(&fx, &["--dry-run"]), "help");
        assert_eq!(dry.exit_code, EXIT_OK, "{}", dry.stdout);
        assert_eq!(run(&args(&fx, &[]), "help").exit_code, EXIT_ERROR, "dry run changed nothing");
        let applied = run_repair(&args(&fx, &["--apply"]), "help");
        assert_eq!(applied.exit_code, EXIT_OK, "{}", applied.stdout);
        let applied: Value = serde_json::from_str(&applied.stdout).unwrap();
        assert_eq!(applied["mode"], "apply");
        assert_eq!(applied["backups"].as_array().unwrap().len(), 4);
        assert_eq!(applied["health"]["findings"].as_array().unwrap().len(), 0);
        let clean = run(&args(&fx, &[]), "help");
        assert_eq!(clean.exit_code, EXIT_OK, "{}", clean.stdout);
        let codex = std::fs::read_to_string(&fx.codex_file).unwrap();
        assert!(codex.contains(&serde_json::to_string(&fx.user_command).unwrap()), "user hook preserved");
        fx.cleanup();
    }

    #[test]
    fn malformed_config_fails_repair_preview() {
        let fx = HookFixture::new("fw-cli-doctor-invalid");
        std::fs::write(&fx.codex_file, b"{").unwrap();
        let out = run_repair(&args(&fx, &["--dry-run"]), "help");
        assert_eq!(out.exit_code, EXIT_ERROR);
        assert!(out.stdout.contains("invalid JSON"));
        fx.cleanup();
    }

    #[test]
    fn skill_dir_inside_a_worktree_fails_doctor_and_blocks_repair() {
        let fx = HookFixture::new("fw-cli-hooks-skill-in-worktree");
        let skill = fx.home.join("cuw-wt").join("skill");
        std::fs::create_dir_all(&skill).unwrap();
        let mut a = args(&fx, &[]);
        a[1] = skill.display().to_string();
        let report: Value = serde_json::from_str(&run(&a, "help").stdout).unwrap();
        assert!(report["skill_dir_worktree"].is_string());
        assert_eq!(run_repair(&a, "help").exit_code, crate::EXIT_INVALID_ARGS);
        assert!(Path::new(&fx.codex_file).is_file());
        fx.cleanup();
    }
}
