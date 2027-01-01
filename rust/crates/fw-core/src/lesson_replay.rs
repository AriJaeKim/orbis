//! Historical Coach approval rules shared by the daemon, prompt hook and MCP.
use serde_json::{Map, Value};

fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

pub fn strip_invisible(raw: &str) -> String {
    raw.chars().filter(|c| !is_invisible_format(*c)).collect()
}

pub fn reserved_actor(name: &str) -> bool {
    ["owner", "o", "operator"]
        .iter()
        .any(|role| name.eq_ignore_ascii_case(role))
}

/// Legacy L2 approvals need a distinct owner even when neither agent was pinned.
pub fn independent_l2_approval(actor: &str, proposer: &str, verifier: &str) -> bool {
    let actor = strip_invisible(actor);
    let proposer = strip_invisible(proposer);
    let verifier = strip_invisible(verifier);
    let (actor, proposer, verifier) = (actor.trim(), proposer.trim(), verifier.trim());
    reserved_actor(actor)
        && !proposer.is_empty()
        && !verifier.is_empty()
        && !proposer.eq_ignore_ascii_case(verifier)
        && !reserved_actor(proposer)
        && !reserved_actor(verifier)
}

/// Only an explicit, non-pruning migration may activate an approved L2 lesson.
pub fn valid_l2_migration(payload: &Map<String, Value>) -> bool {
    payload.get("migrated_from").and_then(Value::as_str) == Some("approved")
        && payload
            .get("pruned")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_aliases_are_reserved_for_approval_only() {
        for approver in ["owner", "O", "operator"] {
            assert!(independent_l2_approval(approver, "author", "reviewer"));
            for alias in [" Ow\u{200b}ner ", " o ", "OPERATOR"] {
                assert!(!independent_l2_approval(approver, alias, "reviewer"));
                assert!(!independent_l2_approval(approver, "author", alias));
            }
        }
    }
}
