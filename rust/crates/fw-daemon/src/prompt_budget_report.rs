//! The assembled system-prompt parts and `GET /v1/prompt/budget`.
//!
//! The builders are shared with the send path. The report measures them and
//! never returns their content.

use std::sync::Arc;

use fw_core::prompt_compiler::canonical::{ContentClass, estimate_tokens};
use fw_core::prompt_compiler::{BandKind, CompilerProfile, PromptCompiler, PromptCompilerInput};
use serde_json::{Value, json};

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
fn sections(store: Option<&Arc<Store>>, thread: &ThreadRecord) -> [Section; 3] {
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
    let Ok(split) = packet_split(store, project, &system, &prefs, obs_tail) else {
        return [stable, Unknown, Unknown];
    };
    let header = split.stable_header.as_str();
    let grounding_text = &system[core.text().len()..];
    // Compile through the canonical 5-band PromptCompiler so token budgets match the compiler.
    let compiled =
        PromptCompiler::for_profile(CompilerProfile::Orchestrator).compile(&PromptCompilerInput {
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            frozen_project_id: project.map(str::to_owned),
            frozen_rules: core.text().to_owned(),
            volatile_notes: vec![split.volatile_tail.clone()],
            ..PromptCompilerInput::default()
        });
    let stable = if core.text().is_empty() {
        NotApplicable
    } else {
        Measured {
            bytes: core.text().len(),
            chars: core.text().chars().count(),
            est_tokens: compiled.band(BandKind::FrozenContext).tokens,
        }
    };
    let context = Measured {
        bytes: grounding + header.len(),
        chars: grounding_text.chars().count() + header.chars().count(),
        est_tokens: estimate_tokens(grounding_text, ContentClass::Mixed)
            .saturating_add(estimate_tokens(header, ContentClass::JsonSchema)),
    };
    let volatile = Measured {
        bytes: split.volatile_tail.len(),
        chars: split.volatile_tail.chars().count(),
        est_tokens: compiled.band(BandKind::VolatileTurn).tokens,
    };
    [stable, context, volatile]
}

fn report(thread_id: Option<&str>, parts: [Section; 3]) -> Value {
    // A total is the sum of what is known. Any unknown part makes it unknown.
    let mut total = None;
    let mut unknown = false;
    for part in parts {
        match part {
            Section::Measured { bytes, chars, .. } => {
                let (b, c) = total.unwrap_or((0, 0));
                total = Some((b + bytes, c + chars));
            }
            Section::Unknown => unknown = true,
            Section::NotApplicable => {}
        }
    }
    let total = total.filter(|_| !unknown);
    let [stable, context, volatile] = parts.map(Section::json);
    json!({
        "schema_version": fw_http_proto::SCHEMA_VERSION,
        "thread_id": thread_id,
        "sections": {"stable": stable, "context": context, "volatile": volatile},
        "total_bytes": total.map(|t| t.0),
        "total_chars": total.map(|t| t.1),
        "excludes": ["caller_system", "history", "prompt"],
    })
}

/// The report for one thread, or an all-`not_applicable` report without one.
pub(crate) fn budget(store: Option<&Arc<Store>>, thread: Option<&ThreadRecord>) -> Value {
    match thread {
        Some(thread) => report(Some(&thread.id), sections(store, thread)),
        None => report(None, [Section::NotApplicable; 3]),
    }
}

#[cfg(test)]
#[path = "prompt_budget_report_tests.rs"]
mod tests;
