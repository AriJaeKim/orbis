use super::SessionService;
use crate::{
    context_packet::{Audience, Packet},
    runner::{ServiceError, WorktreeIsolation},
};
use std::path::PathBuf;

impl SessionService {
    pub(crate) fn prepare_delegate_prompt(
        &self,
        parent: &str,
        isolation: Option<&WorktreeIsolation>,
        worktree: Option<&str>,
        prompt: &mut String,
    ) -> Result<(), ServiceError> {
        self.packet(parent, isolation, worktree, prompt, None)
            .map(|_| ())
    }

    /// Returns whether mandatory local rules prohibit exporting the ungrounded task.
    pub(crate) fn packet(
        &self,
        parent: &str,
        isolation: Option<&WorktreeIsolation>,
        worktree: Option<&str>,
        prompt: &mut String,
        text_envelope_bytes: Option<usize>,
    ) -> Result<bool, ServiceError> {
        let id = self.get_thread(parent)?.project_id;
        let project = id.as_deref();
        let source = self.project_rules.as_ref();
        let repo = match (project, isolation, &self.worktrees) {
            (None, Some(options), Some(manager)) if source.is_some() => {
                manager.repository(options.repo_path.as_deref())?
            }
            _ => worktree.map(PathBuf::from),
        };
        let invalid = |code: &str| ServiceError::InvalidInput(code.into());
        let rules = source
            .and_then(|s| s.lookup(project, repo.as_deref()))
            .map(|row| crate::project_rules::mandatory(&row))
            .transpose()
            .map_err(invalid)?
            .unwrap_or_default();
        let mut data = String::new();
        let mut routine = String::new();
        if text_envelope_bytes.is_none() {
            routine = self.project_memory.preferences(project, Some(parent));
            if let Some(id) = project {
                let query = crate::dynamic_rag::truncate_utf8_bytes(
                    prompt,
                    fw_core::project_memory::MAX_QUERY_BYTES,
                );
                data.push_str(query);
                self.project_memory
                    .append_to_prompt(id, query.len(), &mut data);
                data.drain(..query.len());
            }
        }
        if source.is_none() && project.is_none() && routine.is_empty() {
            return Ok(false);
        }
        let audience = if text_envelope_bytes.is_some() {
            Audience::Local
        } else {
            Audience::Delegate
        };
        let packet = Packet::new(audience, project, source, repo.as_deref());
        let extra = packet
            .build(
                &rules,
                text_envelope_bytes.unwrap_or(2),
                &[("routine", &routine), ("project_memory", &data)],
            )
            .map_err(invalid)?;
        // The local packet is an admission check. The isolated worker receives only
        // the task and its fixed no-tools envelope, never private project context.
        if text_envelope_bytes.is_some() {
            return Ok(!rules.is_empty());
        }
        *prompt = assemble_delegate_prompt(&rules, prompt, &extra);
        Ok(!rules.is_empty())
    }
}

/// Order a delegate's input for provider prompt-cache reuse. The project rules are
/// the same bytes on every call, so they lead. The per-call task follows, and the
/// context revision (commit, source hashes, memories) always trails.
pub(crate) fn assemble_delegate_prompt(rules: &str, task: &str, supplement: &str) -> String {
    let mut prompt = String::with_capacity(rules.len() + 2 + task.len() + supplement.len());
    if !rules.is_empty() {
        prompt.push_str(rules);
        prompt.push_str("\n\n");
    }
    prompt.push_str(task);
    prompt.push_str(supplement);
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared_prefix(a: &str, b: &str) -> usize {
        a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
    }

    #[test]
    fn static_rules_lead_and_per_call_fields_trail() {
        let rules = "Project rules:\n1. Keep changes small.\n2. Run the tests.";
        let task = "Fix the flaky upload test.";
        let packet = Packet::new(Audience::Delegate, Some("demo"), None, None);
        let build = |task: &str, memory: &str| {
            let supplement = packet
                .build(rules, 2, &[("routine", "prefers short replies"), ("project_memory", memory)])
                .unwrap();
            assemble_delegate_prompt(rules, task, &supplement)
        };
        // Same task, different timestamps and run ids in the per-call data.
        let first = build(task, "run del_aaa at 2026-12-18T01:00:00+09:00");
        let second = build(task, "run del_bbb at 2026-12-19T02:30:00+09:00");
        assert_ne!(first, second);
        let stable = format!("{rules}\n\n{task}");
        assert!(first.starts_with(&stable) && second.starts_with(&stable));
        assert!(shared_prefix(&first, &second) >= stable.len());
        assert!(first.ends_with("run del_aaa at 2026-12-18T01:00:00+09:00"));
        // A different task still reuses every rule byte.
        let other = build("Rename the config flag.", "run del_ccc at 2026-12-20T03:00:00+09:00");
        assert_eq!(shared_prefix(&first, &other), rules.len() + 2);
        // Nothing is dropped and nothing is added.
        let supplement = packet.build(rules, 2, &[]).unwrap();
        let whole = assemble_delegate_prompt(rules, task, &supplement);
        assert_eq!(whole.len(), rules.len() + 2 + task.len() + supplement.len());
        assert_eq!(assemble_delegate_prompt("", task, &supplement), format!("{task}{supplement}"));
    }
}
