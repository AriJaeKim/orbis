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
        self.packet_with_history(parent, isolation, worktree, prompt, text_envelope_bytes, &[], Audience::Delegate.bytes())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is a separate packet input or size limit"
    )]
    pub(crate) fn packet_with_history(
        &self,
        parent: &str,
        isolation: Option<&WorktreeIsolation>,
        worktree: Option<&str>,
        prompt: &mut String,
        text_envelope_bytes: Option<usize>,
        history: &[crate::native_harness::ChatMessage],
        limit: usize,
    ) -> Result<bool, ServiceError> {
        let limit = limit.min(Audience::Delegate.bytes());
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
            if text_envelope_bytes.is_none() && !history.is_empty() {
                *prompt = recorded_task(prompt, history, limit).map_err(invalid)?;
            }
            return Ok(false);
        }
        let audience = if text_envelope_bytes.is_some() {
            Audience::Local
        } else {
            Audience::Delegate
        };
        let packet = Packet::new(audience, project, source, repo.as_deref()).bounded(limit);
        // Reserve mandatory rules and the revision header before selecting
        // recent turns. Older turns and optional memories yield to the latest
        // requested result. A task must never silently lose a receipt lookup.
        let history_bytes = if text_envelope_bytes.is_none() && !history.is_empty() {
            let base = packet.build_split(&rules, 2, &[]).map_err(invalid)?;
            let reserved = base.stable_header.len() + base.volatile_tail.len() + rules.len() + 2;
            let room = packet.limit().saturating_sub(reserved).min(base.history_capacity);
            let grounded = recorded_task(prompt, history, room).map_err(invalid)?;
            let added = grounded.len() - prompt.len();
            *prompt = grounded;
            added
        } else {
            0
        };
        let extra = packet
            .build(
                &rules,
                text_envelope_bytes.unwrap_or(2 + history_bytes),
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

fn recorded_task(
    task: &str,
    history: &[crate::native_harness::ChatMessage],
    room: usize,
) -> Result<String, &'static str> {
    let (prefix, rest) = crate::frozen_context::split_cli(history);
    let result = crate::web_host_routes::format_history_with_budget(task, history, room);
    if result.len().saturating_sub(task.len()) > room
        || (result.len() == prefix.len() + task.len() && rest.iter().any(|m| !m.content.trim().is_empty()))
    {
        return Err("protected_context_too_large");
    }
    Ok(result)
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

    #[test]
    fn custom_delegate_packet_trims_old_history_before_admission() {
        use crate::context_policy::{BudgetProfile, ContextPolicy};
        use crate::native_harness::ChatMessage;
        use crate::threads::{NewThread, ThreadStore};
        let dir = crate::storage::tests::temp_root("delegate-budget");
        let threads = ThreadStore::open(&dir).unwrap();
        let thread = threads.create_thread(NewThread {
            id: None, title: "budget".into(), provider: "claude".into(),
            model: "m".into(), project_id: None,
        }, chrono::Utc::now()).unwrap();
        threads.set_context_policy(ContextPolicy {
            budget_profile: Some(BudgetProfile::Custom { bytes: 1024, tokens: 4096 }),
            ..Default::default()
        }).unwrap();
        let mut service = SessionService::without_runner(threads);
        service.project_rules = Some(crate::project_rules::Source(dir, Default::default()));
        let mut task = "task".to_owned();
        let history = [ChatMessage::user("old".repeat(500)), ChatMessage::assistant("receipt")];
        service.packet_with_history(&thread.id, None, None, &mut task, None, &history,
            Audience::Delegate.bytes()).unwrap();
        assert!(task.contains("receipt") && task.contains("task"));
        assert!(!task.contains("oldold") && task.len() <= 1024 + 4);
    }

    fn shared_prefix(a: &str, b: &str) -> usize {
        a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
    }

    #[test]
    fn tight_delegate_packet_keeps_recent_receipt_before_optional_memory() {
        use crate::native_harness::ChatMessage;
        let task = "Read the requested line";
        let rules = "mandatory".repeat(1500);
        let history = [
            ChatMessage::user("x".repeat(4000)),
            ChatMessage::assistant("selected receipt line"),
        ];
        let packet = Packet::new(Audience::Delegate, Some("demo"), None, None);
        let base = packet.build(&rules, 2, &[]).unwrap();
        let room = Audience::Delegate.bytes() - rules.len() - 2 - base.len();
        let grounded = recorded_task(task, &history, room).unwrap();
        let extra = packet.build(
            &rules, 2 + grounded.len() - task.len(), &[("routine", &"m".repeat(room))],
        ).unwrap();
        let sent = assemble_delegate_prompt(&rules, &grounded, &extra);
        assert!(sent.starts_with(&rules));
        assert!(sent.contains("selected receipt line"));
        assert!(sent.contains(task));
        assert!(!sent.contains("xxxx"));
        assert!(sent.len() <= task.len() + Audience::Delegate.bytes());
        assert_eq!(recorded_task(task, &history, 4), Err("protected_context_too_large"));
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
