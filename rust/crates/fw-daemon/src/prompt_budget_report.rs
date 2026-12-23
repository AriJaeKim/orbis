//! The assembled system-prompt parts and `GET /v1/prompt/budget`.
//!
//! The builders are shared with the send path. The report measures them and
//! never returns their content.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::context_packet::{Audience, Packet};
use crate::frozen_context::{Core, Store};
use crate::threads::ThreadRecord;

/// Append the Main Console workspace line, as the send path does.
pub(crate) fn ground(system: &mut String, thread_id: &str, project: Option<&str>) {
    if thread_id == crate::threads::MAIN_CONSOLE_THREAD_ID {
        crate::web_host_routes::append_workspace_grounding(system, project);
    }
}

/// The orchestrator context packet for `mandatory`, carrying `prefs` when they fit.
pub(crate) fn packet(
    store: &Store,
    project: Option<&str>,
    mandatory: &str,
    prefs: &str,
) -> Result<String, &'static str> {
    Packet::new(Audience::Orchestrator, project, Some(&store.source), None)
        .build(mandatory, 0, &[("routine", prefs)])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Measured { bytes: usize, chars: usize },
    Unknown,
    NotApplicable,
}

impl Section {
    fn of(text: &str) -> Self {
        Self::Measured { bytes: text.len(), chars: text.chars().count() }
    }

    fn json(self) -> Value {
        match self {
            Self::Measured { bytes, chars } => {
                json!({"status": "measured", "bytes": bytes, "chars": chars})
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
    let grounded = if grounding == 0 { NotApplicable } else { Section::of(&system) };
    let Some(store) = store else {
        return [NotApplicable, grounded, NotApplicable];
    };
    // `load` only reads; `freeze` would write the snapshot cache.
    let Ok(core) = Core::load(Some(store), project) else {
        return [Unknown, Unknown, Unknown];
    };
    let stable = if core.text().is_empty() { NotApplicable } else { Section::of(core.text()) };
    system.insert_str(0, core.text());
    let Ok(prefs) = crate::project_memory::Store::new(&store.source.0)
        .try_preferences(project, Some(&thread.id))
    else {
        return [stable, Unknown, Unknown];
    };
    let Ok(block) = packet(store, project, &system, &prefs) else {
        return [stable, Unknown, Unknown];
    };
    let carried = if block.ends_with(&prefs) { prefs.as_str() } else { "" };
    let header = &block[..block.len() - carried.len()];
    let context = Measured {
        bytes: grounding + header.len(),
        chars: system[core.text().len()..].chars().count() + header.chars().count(),
    };
    [stable, context, Section::of(carried)]
}

fn report(thread_id: Option<&str>, parts: [Section; 3]) -> Value {
    // A total is the sum of what is known. Any unknown part makes it unknown.
    let mut total = None;
    let mut unknown = false;
    for part in parts {
        match part {
            Section::Measured { bytes, chars } => {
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
        "schema_version": crate::http::SCHEMA_VERSION,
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
