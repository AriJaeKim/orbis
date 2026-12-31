//! The assembled system-prompt parts and `GET /v1/prompt/budget`.
//!
//! The builders are shared with the send path. The report measures them and
//! never returns their content.

use std::sync::Arc;

use crate::context_policy::TurnBudget;
use fw_core::prompt_compiler::canonical::{ContentClass, estimate_tokens};

use serde_json::{Value, json};

mod usage;
pub(crate) use usage::record_cli;

use crate::context_packet::{Audience, Packet, SplitPacket};
use crate::frozen_context::{Core, Store};
use crate::threads::ThreadRecord;

/// Append the Main Console workspace line, as the send path does.
pub(crate) fn ground(system: &mut String, thread_id: &str, project: Option<&str>) {
    if thread_id == crate::threads::MAIN_CONSOLE_THREAD_ID {
        crate::web_host_routes::append_workspace_grounding(system, project);
    }
}

/// Split orchestrator context packet separating stable Band 0–1 header from volatile tail
/// (git `HEAD`/`branch`, `routine` prefs, and `observation_digest`).
pub(crate) fn packet_split(
    store: &Store,
    project: Option<&str>,
    mandatory: &str,
    prefs: &str,
    observation_tail: &str,
) -> Result<SplitPacket, &'static str> {
    Packet::new(Audience::Orchestrator, project, Some(&store.source), None).build_split(
        mandatory,
        0,
        &[("routine", prefs), ("observation_digest", observation_tail)],
    )
}

/// The stable orchestrator context packet header for `mandatory` (zero volatile tail).
#[cfg(test)]
pub(crate) fn packet(
    store: &Store,
    project: Option<&str>,
    mandatory: &str,
    prefs: &str,
) -> Result<String, &'static str> {
    packet_split(store, project, mandatory, prefs, "").map(|split| split.stable_header)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Measured {
        bytes: usize,
        chars: usize,
        est_tokens: u32,
    },
    Unknown,
    NotApplicable,
}

impl Section {
    fn of(text: &str) -> Self {
        Self::Measured {
            bytes: text.len(),
            chars: text.chars().count(),
            est_tokens: estimate_tokens(text, ContentClass::Mixed),
        }
    }

    fn json(self) -> Value {
        match self {
            Self::Measured {
                bytes,
                chars,
                est_tokens,
            } => {
                json!({"status": "measured", "bytes": bytes, "chars": chars, "est_tokens": est_tokens})
            }
            Self::Unknown => json!({"status": "unknown", "bytes": null, "chars": null}),
            Self::NotApplicable => {
                json!({"status": "not_applicable", "bytes": null, "chars": null})
            }
        }
    }
}

/// Stable (frozen core), context (grounding and packet header) and volatile
/// (preferences) parts, in that order.
fn sections(store: Option<&Arc<Store>>, thread: &ThreadRecord, limits: TurnBudget) -> [Section; 3] {
    use Section::{Measured, NotApplicable, Unknown};
    let project = thread.project_id.as_deref();
    let mut system = String::new();
    ground(&mut system, &thread.id, project);
    let grounding = system.len();
    let grounded = if grounding == 0 {
        NotApplicable
    } else {
        Section::of(&system)
    };
    let Some(store) = store else {
        return [NotApplicable, grounded, NotApplicable];
    };
    // `load` only reads; `freeze` would write the snapshot cache.
    let Ok(core) = Core::load(Some(store), project) else {
        return [Unknown, Unknown, Unknown];
    };
    let stable = if core.text().is_empty() {
        NotApplicable
    } else {
        Section::of(core.text())
    };
    system.insert_str(0, core.text());
    let Ok(prefs) = crate::project_memory::Store::new(&store.source.0)
        .try_preferences(project, Some(&thread.id))
    else {
        return [stable, Unknown, Unknown];
    };
    let obs_tail = core.observation_tail().unwrap_or("");
    let packet = Packet::with_budget(
        Audience::Orchestrator,
        project,
        Some(&store.source),
        None,
        limits,
    );
    let Ok(split) = packet.build_split(
        &system,
        0,
        &[("routine", &prefs), ("observation_digest", obs_tail)],
    ) else {
        return [stable, Unknown, Unknown];
    };
    let header = split.stable_header.as_str();
    let grounding_text = &system[core.text().len()..];
    // Measure rendered bytes, without adding a second compiler's framing.
    let context = Measured {
        bytes: grounding + header.len(),
        chars: grounding_text.chars().count() + header.chars().count(),
        est_tokens: estimate_tokens(&system, ContentClass::Mixed)
            .saturating_sub(estimate_tokens(core.text(), ContentClass::Mixed))
            .saturating_add(estimate_tokens(header, ContentClass::JsonSchema)),
    };
    [stable, context, Section::of(&split.volatile_tail)]
}

fn totals(parts: &[Section]) -> Option<(usize, usize, u64)> {
    let mut total = None;
    for part in parts {
        match *part {
            Section::Measured {
                bytes,
                chars,
                est_tokens,
            } => {
                let (b, c, t) = total.unwrap_or_default();
                total = Some((b + bytes, c + chars, t + u64::from(est_tokens)));
            }
            Section::Unknown => return None,
            Section::NotApplicable => {}
        }
    }
    total
}

fn report(thread_id: Option<&str>, parts: [Section; 3]) -> Value {
    let total = totals(&parts);
    let prefix = totals(&parts[..2]);
    let [stable, context, volatile] = parts.map(Section::json);
    json!({
        "schema_version": fw_http_proto::SCHEMA_VERSION,
        "thread_id": thread_id,
        "sections": {"stable": stable, "context": context, "volatile": volatile},
        "stable_prefix_bytes": prefix.map(|t| t.0),
        "volatile_turn_bytes": volatile["bytes"],
        "total_estimated_tokens": total.map(|t| t.2),
        "total_bytes": total.map(|t| t.0),
        "total_chars": total.map(|t| t.1),
        "excludes": ["caller_system", "history", "prompt"],
    })
}

/// The report for one thread, or an all-`not_applicable` report without one.
pub(crate) fn budget(store: Option<&Arc<Store>>, thread: Option<&ThreadRecord>) -> Value {
    let dir = store.map(|store| store.source.0.as_path());
    let limits = TurnBudget::load(dir);
    let mut body = match thread {
        Some(thread) => report(Some(&thread.id), sections(store, thread, limits)),
        None => report(None, [Section::NotApplicable; 3]),
    };
    body["budget"] = json!(limits);
    // Provider contributions belong to a completed turn, not the reconstructed
    // packet above. Never add them twice or substitute predictions for usage.
    body["last_turn"] = usage::report(dir, thread);
    body
}

#[cfg(test)]
#[path = "prompt_budget_report_tests.rs"]
mod tests;
