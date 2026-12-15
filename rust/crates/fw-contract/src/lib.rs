#![forbid(unsafe_code)]
//! Core operations of the authenticated daemon API. Audience describes the
//! intended consumer, not an access control decision.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Audience {
    Ui,
    Operator,
    Internal,
}

#[derive(Debug)]
pub struct Route {
    pub method: &'static str,
    pub path: &'static str,
    pub audience: Audience,
    pub summary: &'static str,
    pub requires_auth: bool,
    pub alias_of: Option<&'static str>,
}

use Audience::*;

const fn route(
    method: &'static str,
    path: &'static str,
    audience: Audience,
    summary: &'static str,
    requires_auth: bool,
) -> Route {
    Route {
        method,
        path,
        audience,
        summary,
        requires_auth,
        alias_of: None,
    }
}

/// Canonical static paths only. Legacy web aliases and implicit HEAD are omitted.
#[rustfmt::skip]
pub const CANONICAL_V1_ROUTES: &[Route] = &[
    route("GET", "/v1/health", Operator, "Check daemon liveness, version and environment", false),
    route("GET", "/v1/ready", Operator, "Check snapshot readiness", true),
    route("GET", "/v1/status", Ui, "Read daemon status", true),
    route("GET", "/v1/live", Ui, "Read live fleet state", true),
    route("GET", "/v1/capabilities", Ui, "Discover daemon capabilities", true),
    route("GET", "/v1/pacing", Ui, "Read usage pacing", true),
    route("GET", "/v1/providers", Ui, "List configured providers", true),
    route("GET", "/v1/providers/auth", Ui, "Read provider authentication readiness", true),
    route("GET", "/v1/dashboard/snapshot", Ui, "Read the dashboard snapshot", true),
    route("GET", "/v1/toggles", Ui, "Read feature toggles", true),
    route("PATCH", "/v1/toggles", Ui, "Update feature toggles", true),
    route("POST", "/v1/toggles", Ui, "Apply feature toggle changes", true),
    route("POST", "/v1/attachments", Ui, "Upload a prompt attachment", true),
    route("POST", "/v1/transcribe", Ui, "Transcribe an audio clip", true),
    route("GET", "/v1/fleet/peers", Ui, "List fleet peers and sharing settings", true),
    route("GET", "/v1/backlog", Ui, "List backlog items", true),
    route("POST", "/v1/backlog", Ui, "Submit a backlog item", true),
    route("GET", "/v1/backlog/status-summary", Ui, "Summarize backlog items by status", true),
    route("GET", "/v1/schedules", Ui, "List stored schedules", true),
    route("POST", "/v1/schedules", Ui, "Create a schedule", true),
    route("GET", "/v1/loops/catalog", Ui, "List available automation loops", true),
    route("GET", "/v1/models/catalog", Ui, "List available models", true),
    route("GET", "/v1/models/registry", Operator, "Read the model registry", true),
    route("GET", "/v1/colab/status", Ui, "Read Colab status", true),
    route("GET", "/v1/colab/pacing", Operator, "Read Colab usage pacing", true),
    route("GET", "/v1/threads", Ui, "List threads", true),
    route("POST", "/v1/threads", Ui, "Create a thread", true),
    route("GET", "/v1/delegates", Internal, "List delegated tasks", true),
    route("POST", "/v1/delegates", Internal, "Start a delegated task", true),
    route("GET", "/v1/wake/inbox", Internal, "Read wake events", true),
    route("GET", "/v1/telemetry/resources", Operator, "Read resource telemetry", true),
    route("GET", "/v1/token-economics", Operator, "Read token economics", true),
    route("GET", "/v1/prs", Operator, "List watched pull requests", true),
    route("POST", "/v1/prs/watch", Operator, "Watch a pull request", true),
];

#[test]
fn canonical_operations_are_unique_and_only_health_is_public() {
    let mut seen = std::collections::BTreeSet::new();
    for route in CANONICAL_V1_ROUTES {
        assert!(seen.insert((route.method, route.path)), "{route:?}");
        assert!(route.path.starts_with("/v1/") && route.alias_of.is_none());
        assert!(!route.summary.trim().is_empty());
        assert_eq!(route.requires_auth, route.path != "/v1/health");
    }
    assert!(seen.contains(&("GET", "/v1/health")));
}
