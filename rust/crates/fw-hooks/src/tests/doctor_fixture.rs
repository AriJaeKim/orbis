//! Test-only hook health fixture, shared by `fw-hooks`, `fw-cli` and `fw-daemon` tests
//! through `#[path]`. It builds an isolated fake home under the system temp dir and
//! never reads or writes a real client config. Uses only `std` and `serde_json`.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A fake home with broken, ephemeral and healthy hook registrations.
pub struct HookFixture {
    pub home: PathBuf,
    pub skill: PathBuf,
    pub t3_root: PathBuf,
    /// Dead `cuw-wt/install-main` Antigravity adapter (missing + ephemeral).
    pub dead_gemini: PathBuf,
    /// Dead `cuw-wt/install-main` Codex `guard_commands` adapter (missing + ephemeral).
    pub dead_codex: PathBuf,
    /// Live but ephemeral `fw-wt/feature-lane-runtime` script.
    pub ephemeral_lane: PathBuf,
    /// Dead shim inside a `neon-wt` checkout (Claude status line).
    pub dead_shim: PathBuf,
    /// Unrelated user hook that must survive repair byte-for-byte in its command.
    pub user_hook: PathBuf,
    pub user_command: String,
    pub gemini_file: PathBuf,
    pub codex_file: PathBuf,
    pub claude_file: PathBuf,
    pub t3_file: PathBuf,
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"").unwrap();
}

fn write_json(path: &Path, doc: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(doc).unwrap()).unwrap();
}

fn q(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

fn slash(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn antigravity_groups(interp: &Path, adapter: &Path, config: &Path) -> Value {
    let cmd = |module: &str, event: &str| {
        format!("call {} -I -B {} --module {module} --config {} --event {event}", q(interp), q(adapter), q(config))
    };
    json!({
        "fleet-watch:auto_clear": {
            "enabled": true,
            "PreInvocation": [{"type": "command", "command": cmd("auto_clear", "PreInvocation"), "timeout": 5}],
            "SessionStart": [{"type": "command", "command": cmd("auto_clear", "SessionStart"), "timeout": 5}],
        },
        "fleet-watch:guard_protected_branches": {
            "enabled": true,
            "PreToolUse": [{"matcher": "run_command", "hooks": [
                {"type": "command", "command": cmd("guard_protected_branches", "PreToolUse"), "timeout": 5},
            ]}],
        },
    })
}

impl HookFixture {
    /// Build the fixture under a fresh `<temp>/<tag>-<pid>` directory.
    pub fn new(tag: &str) -> Self {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let temp = std::env::temp_dir();
        #[cfg(unix)]
        let temp = temp.canonicalize().unwrap();
        let home = temp.join(format!("{tag}-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&home).unwrap();
        let skill = home.join(".fleet-watch");
        let interp = home.join("python").join("python.exe");
        let config = skill.join("hooks-config.json");
        for path in [&interp, &config] {
            touch(path);
        }
        for name in ["antigravity.py", "claude_code.py", "codex.py", "codex_t3.py"] {
            touch(&skill.join("hooks-pack/adapters").join(name));
        }
        for name in ["feature_lane.py", "feature_native_receipt.py"] {
            touch(&skill.join("feature-lane-runtime/tools").join(name));
        }
        touch(&skill.join("bin").join("fw-hook-shim.exe"));
        let adapters = home.join("cuw-wt").join("install-main").join("hooks-pack").join("adapters");
        let dead_gemini = adapters.join("antigravity.py");
        let dead_codex = adapters.join("codex.py");
        let ephemeral_lane = home.join("fw-wt").join("feature-lane-runtime").join("tools").join("feature_lane.py");
        touch(&ephemeral_lane);
        let dead_shim = home.join("neon-wt").join("old").join("fw-hook-shim.exe");
        let user_hook = home.join("user").join("guards.py");
        touch(&user_hook);
        let user_command = format!("{} -I '{}'", q(&interp), user_hook.display());

        let gemini_file = home.join(".gemini").join("config").join("hooks.json");
        let mut gemini = antigravity_groups(&interp, &dead_gemini, &config);
        gemini["local:user"] = json!({"enabled": true, "Stop": [{"type": "command", "command": user_command}]});
        write_json(&gemini_file, &gemini);

        let codex_file = home.join(".codex").join("hooks.json");
        let guard_tail = format!("--module guard_commands --config {}", slash(&config));
        write_json(&codex_file, &json!({"hooks": {
            "PreToolUse": [
                {"matcher": "Bash", "hooks": [{"type": "command", "command": user_command, "timeout": 30}]},
                {"matcher": "^(?:Bash|PowerShell)$", "hooks": [{
                    "type": "command",
                    "command": format!("{} -I -B {} {guard_tail}", slash(&interp), slash(&dead_codex)),
                    "commandWindows": format!("{} -I -B {} --module guard_commands --config {}", q(&interp), q(&dead_codex), q(&config)),
                    "timeout": 5,
                }]},
                {"matcher": "delegate_task", "hooks": [{
                    "type": "command",
                    "command": format!("{} -I -B {} hook pre", slash(&interp), slash(&ephemeral_lane)),
                    "commandWindows": format!("{} -I -B {} hook pre", q(&interp), q(&ephemeral_lane)),
                }]},
            ],
        }}));

        let claude_file = home.join(".claude").join("settings.json");
        write_json(&claude_file, &json!({
            "permissions": {"allow": ["Bash(ls:*)"]},
            "statusLine": {"type": "command", "command": format!("{} --module usage_statusline --skill-dir {}", q(&dead_shim), q(&skill))},
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": user_command}]}]},
        }));

        let t3_root = home.join(".t3").join("userdata").join("providers").join("antigravity");
        let t3_file = t3_root.join("ac0a3dfd").join("config").join("hooks.json");
        write_json(&t3_file, &antigravity_groups(&interp, &dead_gemini, &config));
        Self {
            home,
            skill,
            t3_root,
            dead_gemini,
            dead_codex,
            ephemeral_lane,
            dead_shim,
            user_hook,
            user_command,
            gemini_file,
            codex_file,
            claude_file,
            t3_file,
        }
    }

    /// Every planted unhealthy path, as the report shows it.
    pub fn planted(&self) -> [String; 4] {
        [&self.dead_gemini, &self.dead_codex, &self.ephemeral_lane, &self.dead_shim].map(|p| p.display().to_string())
    }

    pub fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}
