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
        if !rules.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&rules);
        }
        prompt.push_str(&extra);
        Ok(!rules.is_empty())
    }
}
