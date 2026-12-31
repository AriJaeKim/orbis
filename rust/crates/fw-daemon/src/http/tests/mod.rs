//! Tests for `http.rs`, split by domain.
//!
//! Fragments are `include!`d rather than declared as modules so they share one
//! namespace and every test keeps its `http::tests::<name>` path. `cargo fmt`
//! does not follow `include!`; run `rustfmt --edition 2024` on a fragment directly.

include!("../durable_tests.rs");
include!("../delegate_lineage_tests.rs");
mod dispatch_plan_tests {
    use super::*;
    include!("../dispatch_plan_tests.rs");
}
mod dispatch_plan_delegate_tests {
    use super::*;
    include!("../dispatch_plan_delegate_tests.rs");
}
mod schedule_incident_routes_tests {
    use super::*;
    include!("../schedule_incident_routes_tests.rs");
}
mod schedule_notepad_routes_tests {
    use super::*;
    include!("../schedule_notepad_routes_tests.rs");
}
include!("../dispatch_receipt_tests.rs");
include!("../project_memory_tests.rs");
include!("../../backlog/http_tests.rs");
include!("../../t3_chat/http_tests.rs");
use super::authority::{is_tailscale_ip_host, is_tailscale_magicdns_host};
use super::*;
use crate::bearer::digest_eq;
use fw_core::secrets;
use std::net::TcpStream;

include!("../retrieval_tests.rs");
include!("../panel_tests.rs");
include!("../trace_history_route_tests.rs");
include!("../blackboard_routes_tests.rs");
include!("../preview_url_policy_tests.rs");
include!("../desktop_settings_tests.rs");
include!("../rag_sync_tests.rs");
include!("../balance_tests.rs");
mod peer_poll_budget;
include!("write_placement.rs");
include!("../peer_config_sync_tests.rs");
include!("../peer_verify_tests.rs");
include!("../onboarding_tests.rs");
include!("../onboarding_verify_tests.rs");
include!("peer_svid_estop.rs");
include!("linked_renewal.rs");
mod device_restart_tests {
    use super::*;
    include!("device_restart.rs");
    include!("push_notify.rs");
}
include!("peer_reconciliation.rs");
include!("../route_pipeline_tests.rs");
include!("../../http_prune_test.rs");
include!("../../schedule_tests.rs");

// Domain fragments of this module.
include!("support.rs");
include!("policy.rs");
include!("protocol.rs");
include!("auth.rs");
include!("bearer.rs");
include!("ready.rs");
include!("projects.rs");
include!("sessions.rs");
include!("delegates.rs");
include!("threads.rs");
include!("t3.rs");
include!("worktree.rs");
include!("telemetry.rs");
include!("token_economics.rs");
include!("analytics.rs");
include!("local_llm.rs");
include!("core_routes.rs");
include!("dispatch.rs");
include!("dashboard.rs");
include!("rw.rs");
include!("feature_requests.rs");
include!("schedule.rs");
include!("schedule_limits.rs");
include!("server.rs");
include!("views.rs");
include!("hook_timers.rs");
include!("wake.rs");
