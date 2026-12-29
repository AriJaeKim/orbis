//! Set up this computer for linked-computer work: discover, plan, apply.
//!
//! The owner reviews a plan and applies exactly that plan. The resulting private policy is
//! an extra limit on top of the existing sharing settings and never widens them.

mod apply;
pub(crate) mod desired;
mod discover;
pub(crate) mod facts;
mod plan;
pub(crate) mod policy;
pub(crate) mod repo;
#[cfg(test)]
pub(crate) use apply::FAIL_AT;

use crate::{
    provider_ingest::CustomProviderStore, runner::SessionService, toggles::ToggleStore,
    workload_balancer::WorkloadBalancer, workspace_routes::WorkspaceRoots,
};
use chrono::{DateTime, Utc};
use fw_contract::onboarding::{
    ONBOARDING_APPLY, ONBOARDING_DISCOVER, ONBOARDING_PLAN, ONBOARDING_VERIFY,
};
use fw_http_proto::{Response, error, json_response, parse_json_body_with_limit};
use serde_json::{Value, json};
use std::path::Path;

const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingRoute {
    Discover,
    Plan,
    Apply,
    Verify,
}

impl OnboardingRoute {
    pub(crate) fn lookup(path: &str) -> Option<Self> {
        match path {
            ONBOARDING_DISCOVER => Some(Self::Discover),
            ONBOARDING_PLAN => Some(Self::Plan),
            ONBOARDING_APPLY => Some(Self::Apply),
            ONBOARDING_VERIFY => Some(Self::Verify),
            _ => None,
        }
    }

    pub(crate) fn allow(self) -> &'static str {
        match self {
            Self::Discover => "GET, HEAD",
            _ => "POST",
        }
    }

    pub(crate) fn accepts(self, method: &str) -> bool {
        match self {
            Self::Discover => matches!(method, "GET" | "HEAD"),
            _ => method == "POST",
        }
    }

    pub(crate) fn max_body_bytes(self) -> usize {
        match self {
            Self::Discover => 0,
            _ => MAX_BODY_BYTES,
        }
    }
}

/// The existing stores and writers onboarding reads and calls.
pub(crate) struct Context<'a> {
    /// The daemon state directory that holds `projects.json` and the settings.
    pub dir: &'a Path,
    pub toggles: &'a ToggleStore,
    pub balancer: &'a WorkloadBalancer,
    pub sessions: &'a SessionService,
    pub roots: Option<&'a WorkspaceRoots>,
    pub policy_dir: Option<&'a Path>,
    pub skill_dir: Option<&'a Path>,
    pub custom_providers: Option<&'a CustomProviderStore>,
    pub status: &'a Value,
    pub providers: &'a Value,
    pub now: DateTime<Utc>,
    /// The project route's own writer: create without an ID, change with one.
    pub register: &'a dyn Fn(Option<&str>, &Value) -> Response,
}

/// Answer discover, plan and apply. Verify needs the peer connection and lives with it.
pub(crate) fn respond(route: OnboardingRoute, body: &[u8], ctx: &Context<'_>) -> Response {
    let result = match route {
        OnboardingRoute::Discover => {
            discover::discover(ctx).map(|found| json_response(200, &json!(found)))
        }
        OnboardingRoute::Plan => parse_json_body_with_limit(body, MAX_BODY_BYTES)
            .and_then(|wanted| desired::normalize(wanted).map_err(|code| error(400, code)))
            .and_then(|wanted| plan::build(ctx, &wanted))
            .map(|reviewed| json_response(200, &json!(reviewed.plan))),
        OnboardingRoute::Apply => parse_json_body_with_limit(body, MAX_BODY_BYTES)
            .and_then(|request| apply::apply(ctx, request)),
        OnboardingRoute::Verify => Err(error(503, "endpoint_unavailable")),
    };
    result.unwrap_or_else(|response| response)
}
