//! Cheaper defaults for prompts that need neither workspace context nor deep reasoning.
use crate::dynamic_rag::has_workspace_cue;

const MAX_WORDS: usize = 60;
const HEALTH_CUES: &[&str] = &["health check", "healthcheck", "heartbeat", "liveness check", "uptime check"];
const HEALTH_ROUTES: &[&str] = &["/health", "/healthz", "/livez", "/readyz"];

fn is_link_triage(thread: Option<&str>) -> bool {
    thread.map(str::trim) == Some(crate::x_watch::DEFAULT_TARGET_THREAD)
}

/// Link triage runs at low effort. A level chosen by the request, the thread, a route or a
/// model suffix such as `-high` still applies.
pub(super) fn default_effort(
    thread: Option<&str>,
    provider: &str,
    model: Option<&str>,
) -> Option<&'static str> {
    let level_in_model = model.is_some_and(|model| {
        let model = model.to_ascii_lowercase();
        ["-low", "-medium", "-high", "-xhigh", "-max"].iter().any(|level| model.ends_with(level))
    });
    (is_link_triage(thread) && matches!(provider, "agy" | "antigravity" | "gemini") && !level_in_model)
        .then_some("low")
}

/// True when workspace retrieval cannot help: link triage, or a scheduled health check that
/// carries everything it needs. The request's own `rag_auto_inject` takes priority.
pub(super) fn skips_auto_rag(
    prompt: &str,
    thread: Option<&str>,
    project: Option<&str>,
    touched_paths: &[String],
    scheduled: bool,
) -> bool {
    if is_link_triage(thread) {
        return true;
    }
    if !touched_paths.is_empty() || prompt.split_whitespace().count() > MAX_WORDS {
        return false;
    }
    let (links, words): (Vec<&str>, Vec<&str>) = prompt.split_whitespace()
        .partition(|word| url_of(word).is_some());
    let text = words.iter().copied()
        .filter(|word| !HEALTH_ROUTES.contains(&word.trim_end_matches(['.', ',', ';', ':'])))
        .collect::<Vec<_>>()
        .join(" ");
    if has_workspace_cue(&text) || links.iter().any(|link| crate::dynamic_rag::is_repo_link(link)) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if scheduled && HEALTH_CUES.iter().any(|cue| lower.contains(cue)) {
        return true;
    }
    let project = project.map(|name| name.trim().to_ascii_lowercase()).filter(|name| !name.is_empty());
    !links.is_empty() && links.iter().filter_map(|link| url_of(link)).all(|url| {
        is_external(&url) && project.as_ref().is_none_or(|name| !url.as_str().to_ascii_lowercase().contains(name))
    })
}

fn url_of(word: &str) -> Option<url::Url> {
    let word = word.trim_matches(|c: char| "<>()[]\"'.,;!?".contains(c));
    url::Url::parse(word).ok().filter(|url| matches!(url.scheme(), "http" | "https"))
}

fn is_external(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => {
            name.contains('.') && !name.ends_with(".local") && !name.ends_with(".internal")
                && !name.ends_with(".ts.net") && !name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => is_public(ip),
        _ => false,
    }
}

/// False for this host, private networks and the shared range that tailnets use.
fn is_public(ip: std::net::Ipv4Addr) -> bool {
    let [first, second, ..] = ip.octets();
    let shared = first == 100 && second & 0b1100_0000 == 64;
    !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified() || shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRIAGE: Option<&str> = Some(crate::x_watch::DEFAULT_TARGET_THREAD);

    fn skips(prompt: &str, scheduled: bool) -> bool {
        skips_auto_rag(prompt, Some("other"), Some("acme"), &[], scheduled)
    }

    #[test]
    fn rag_bypass_covers_link_triage_only() {
        assert!(skips_auto_rag("what did we decide?", TRIAGE, None, &[], false));
        for prompt in [
            "https://example.com/post/1",
            "Summarize https://example.com/a and (https://news.example.org/b).",
        ] {
            assert!(skips(prompt, false), "{prompt}");
        }
        for prompt in [
            "Summarize the news",
            "Compare https://example.com/a with our design",
            "Implement https://example.com/spec",
            "Is https://example.com/a used in src/main.rs?",
            "Summarize https://github.com/example/ACME/pull/1",
            "https://github.com/example/other/pull/42",
            "Read http://127.0.0.1:8080/status",
            "Read http://localhost:8080/status and https://example.com/a",
        ] {
            assert!(!skips(prompt, false), "{prompt}");
        }
        let touched = ["src/lib.rs".to_owned()];
        assert!(!skips_auto_rag("https://example.com", None, None, &touched, false));
        let long = format!("https://example.com {}", "word ".repeat(MAX_WORDS));
        assert!(!skips(&long, false));
    }

    #[test]
    fn rag_bypass_covers_self_contained_scheduled_health_checks() {
        let check = "Health check: GET http://127.0.0.1:8080/healthz and reply OK or DOWN";
        assert!(skips(check, true));
        assert!(!skips(check, false));
        assert!(skips("Heartbeat for /healthz, reply OK", true));
        assert!(!skips("Health check: run the pytest module and list any regression", true));
        assert!(!skips("Write the daily summary", true));
    }

    #[test]
    fn rag_bypass_treats_only_public_addresses_as_external() {
        for (octets, public) in [
            ([0, 0, 0, 0], false),
            ([100, 64, 0, 1], false),
            ([100, 127, 255, 254], false),
            ([100, 63, 255, 254], true),
            ([100, 128, 0, 1], true),
            ([8, 8, 8, 8], true),
        ] {
            let ip = std::net::Ipv4Addr::from(octets);
            assert_eq!(is_public(ip), public, "{ip}");
            assert_eq!(skips(&format!("Read http://{ip}/status"), false), public, "{ip}");
        }
    }

    #[test]
    fn link_triage_defaults_agy_to_low_effort() {
        assert_eq!(default_effort(TRIAGE, "agy", Some("gemini-helium")), Some("low"));
        assert_eq!(default_effort(TRIAGE, "gemini", None), Some("low"));
        assert_eq!(default_effort(TRIAGE, "agy", Some("gemini-helium-high")), None);
        assert_eq!(default_effort(TRIAGE, "codex", None), None);
        assert_eq!(default_effort(Some("other"), "agy", None), None);
    }
}
