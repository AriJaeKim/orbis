//! Prompts held for usage-limit recovery and their resume path.

use super::*;

pub(super) const MAX_HELD_PROMPTS: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct HeldPrompt {
    pub(super) candidate: crate::usage_limit_recovery::LimitRecoveryCandidate,
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) project: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) delegate_mode: Option<&'static str>,
    pub(super) max_agents: Option<String>,
}

impl HeldPrompt {
    pub(super) fn matches_thread(&self, thread: &ThreadRecord) -> bool {
        !thread.archived
            && thread.messages.last().map(|message| &message.id) == self.candidate.latest_run_id.as_ref()
            && thread.provider == self.provider
            && thread.model == self.model
            && thread.project_id == self.project
    }

    pub(crate) fn resume(
        self,
        snap: &Snapshot<'_>,
        config: &WebHostConfig,
        now: DateTime<Utc>,
    ) {
        let body = json!({
            "prompt": crate::usage_limit_recovery::RESUME_TEXT,
            "thread_id": self.candidate.id,
            "record_in_thread": true,
            "effort": self.effort,
            "delegate_mode": self.delegate_mode,
            "max_agents": self.max_agents,
        });
        let mut turn = PromptTurn::default();
        let response = respond_api_prompt_inner(
            None, body.to_string().as_bytes(), snap, Some(config), None, None, None, None,
            now, Some(&self), &mut turn,
        );
        turn.finish(&response);
    }
}
