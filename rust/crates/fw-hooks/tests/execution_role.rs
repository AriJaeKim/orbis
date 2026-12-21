//! A dispatch title can never grant the orchestrator's pacing exemption: a
//! worker such as "Neon-worker" stays subject to worker pacing and holds.

use fw_hooks::core_compat::pacing::MeterPace;
use fw_hooks::dispatch_gate_hook as dgh;
use fw_hooks::saved_view::ProjectedWindow;
use fw_hooks::team_gate::{self as tg, ExecutionRole};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

const NOW: f64 = 1_800_000_000.0;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "fw-hooks-{prefix}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(path.join("daemon")).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn over_pace(provider: &str) -> ProjectedWindow {
    let (used, gap) = (40.0, 5.0);
    ProjectedWindow {
        provider: provider.to_owned(),
        window: "weekly".to_owned(),
        freshness: "fresh".to_owned(),
        usage_percent: Some(used),
        observed_at: Some(NOW - 60.0),
        reset_at: Some(NOW + 86400.0),
        pacing: "normal".to_owned(),
        allowance_pct_per_hour: Some(1.0),
        pace: MeterPace {
            elapsed_pct: Some(used - gap),
            gap_pts: Some(gap),
            level: "over".to_owned(),
        },
    }
}

fn dispatch(title: &str) -> serde_json::Value {
    json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__delegate_task",
        "tool_input": {"title": title, "target": {"driverKind": "gemini", "model": "gemini-4-neon"}}
    })
}

#[test]
fn neon_worker_is_held_while_title_roles_never_grant_the_orchestrator_exemption() {
    let dir = TempDir::new("neon-worker-role");
    let skill = dir.0.as_path();
    fs::write(
        skill.join("config.json"),
        serde_json::to_string(&json!({
            "dispatch_gate": {
                "pace_exemptions": true,
                "step_down": false,
                "failover": false,
                "orchestrators": ["Neon"],
                "pace_exempt_agents": ["neon", "exempt-worker"],
                "pools": {
                    "gemini-workers": {
                        "agents": ["Neon-worker", "exempt-worker"],
                        "dispatchers": ["Neon"],
                        "meters": ["gemini/weekly"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let rows = vec![over_pace("gemini")];

    // The control: a standing worker exemption still admits its own worker.
    assert!(dgh::decide(&dispatch("exempt-worker: task"), skill, Some(NOW), Some(&rows)).is_none());

    // "Neon-worker" shares a prefix and a model with main Neon but is a worker:
    // it is held on worker pacing however its task is titled.
    for title in ["Neon-worker: task", "NEON-WORKER: retry after restart"] {
        let held = dgh::decide(&dispatch(title), skill, Some(NOW), Some(&rows));
        assert!(held.is_some(), "{title} must be held on worker pacing");
    }

    let config = json!({"dispatch_gate": {"orchestrators": ["Neon"]}});
    let (policy, errors) = tg::settings(config.as_object().unwrap());
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(tg::execution_role("Neon-worker: task", &policy), ExecutionRole::Worker);
    assert_eq!(tg::execution_role("Neon", &policy), ExecutionRole::Orchestrator);
    assert_eq!(tg::execution_role("Neon - worker", &policy), ExecutionRole::Orchestrator);
}

#[test]
fn claude_56_and_55_opus_never_bypass_step_down_while_sonnet_and_haiku_qualify() {
    let policy = tg::GateSettings::default();
    let row = tg::PoolDecision {
        state: tg::HOLD.to_owned(),
        reason: "over_pace".to_owned(),
        meter: Some("anthropic/weekly".to_owned()),
        gap_pts: Some(12.0),
        usage_percent: Some(65.0),
        agents: vec![],
        dispatchers: vec![],
        meters: vec!["anthropic/weekly".to_owned()],
        enabled: true,
        latched: false,
        since: NOW,
        previous: None,
        burn_providers: vec![],
        pace_only: false,
        step_down: Some("anthropic".to_owned()),
        provider: Some("anthropic".to_owned()),
        retry_at: None,
        failover: None,
    };
    for blocked in ["claude-opus-5-6", "claude-opus-5-5"] {
        assert!(
            !tg::is_step_down_model(&row, Some("claudeAgent"), Some(blocked), &policy),
            "{blocked} must not qualify as a step-down model"
        );
    }
    for allowed in ["claude-sonnet-5-6", "claude-sonnet-5-5", "claude-haiku-5-5"] {
        assert!(
            tg::is_step_down_model(&row, Some("claudeAgent"), Some(allowed), &policy),
            "{allowed} should qualify as a step-down model"
        );
    }
}
