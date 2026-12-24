use super::*;

const NOW: f64 = 1_796_421_600.0;
const INTERVAL_S: f64 = 60.0;

fn zone() -> Zone {
    Zone::get("America/Los_Angeles").unwrap()
}

fn good() -> Value {
    json!({"ok": true, "primary": {"pct": 2.0}})
}

fn failed(error: &str) -> Value {
    json!({"ok": false, "error": error})
}

fn shown(view: &View, agent: &str, at: f64) -> Value {
    view.render(&[agent], &zone(), at, INTERVAL_S)[agent].clone()
}

#[test]
fn one_transient_failure_keeps_a_codex_or_gemini_reading_and_a_second_shows_the_error() {
    for (agent, errors) in [
        ("codex", ["meter poll timed out", "meter unavailable"]),
        ("gemini", ["cli_timeout", "cli_failed"]),
    ] {
        for error in errors {
            let mut view = View::default();
            view.record(agent, NOW, good());
            let mut failure = failed(error);
            failure["diagnostics"] = json!({"stage": "help"});
            view.record(agent, NOW + 60.0, failure);
            let kept = shown(&view, agent, NOW + 60.0);
            assert_eq!(kept["ok"], true, "{agent} {error}");
            assert_eq!(kept["stale"], false);
            assert_eq!(kept["primary"]["pct"], 2.0);
            // The reading keeps its own time; the failure has its own.
            assert_eq!(kept["checked_at"], json!(zone().iso(NOW)));
            assert_eq!(
                kept["last_error"],
                json!({"error": error, "checked_at": zone().iso(NOW + 60.0),
                       "diagnostics": {"stage": "help"}})
            );

            view.record(agent, NOW + 120.0, failed(error));
            let gone = shown(&view, agent, NOW + 120.0);
            assert_eq!(gone["ok"], false);
            assert_eq!(gone["stale"], true);
            assert_eq!(gone["error"], error);
            assert_eq!(gone["last_ok"]["primary"]["pct"], 2.0);
            assert!(gone.get("last_error").is_none());

            // A success starts the count again.
            view.record(agent, NOW + 180.0, good());
            assert!(shown(&view, agent, NOW + 180.0).get("last_error").is_none());
            view.record(agent, NOW + 240.0, failed(error));
            assert_eq!(shown(&view, agent, NOW + 240.0)["ok"], true);
        }
    }
}

#[test]
fn the_age_limit_ends_the_grace() {
    let mut view = View::default();
    view.record("codex", NOW, good());
    view.record("codex", NOW + 60.0, failed("meter poll timed out"));
    let limit = 3.0 * INTERVAL_S.max(MIN_POLL_S);
    assert_eq!(shown(&view, "codex", NOW + limit)["ok"], true);
    let old = shown(&view, "codex", NOW + limit + 1.0);
    assert_eq!(old["ok"], false);
    assert_eq!(old["last_ok"]["primary"]["pct"], 2.0);
}

#[test]
fn claude_refusals_and_a_first_failure_get_no_grace() {
    for (agent, error) in [
        ("claude", "meter poll timed out"),
        ("gemini", "account_unverified"),
        ("gemini", "cli_not_slash_command"),
        ("gemini", "missing_buckets"),
    ] {
        let mut view = View::default();
        view.record(agent, NOW, good());
        view.record(agent, NOW + 1.0, failed(error));
        let entry = shown(&view, agent, NOW + 1.0);
        assert_eq!(entry["ok"], false, "{agent} {error}");
        assert_eq!(entry["error"], error);
    }
    let mut view = View::default();
    view.record("codex", NOW, failed("meter poll timed out"));
    assert_eq!(shown(&view, "codex", NOW)["ok"], false);
}
