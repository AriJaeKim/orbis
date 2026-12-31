use super::{DispatchEvalRequest, ScopeSize, TaskKind};

impl DispatchEvalRequest {
    pub(crate) fn inferred(category: &str, paths: &[String]) -> Self {
        use crate::auto_policy::*;
        Self {
            task_kind: match category {
                CATEGORY_REVIEW_QA => TaskKind::Review,
                CATEGORY_TESTING_VERIFICATION => TaskKind::Verification,
                CATEGORY_RESEARCH_ANALYSIS => TaskKind::Research,
                _ => TaskKind::Implementation,
            },
            risk_level: crate::dispatch_eval::RiskLevel::Medium,
            scope_size: None,
            touched_paths: Some(paths.to_vec()),
            touches_ml: None,
            prompt_context: None,
            reviewer_family: None,
            author_provider: None,
        }
    }

    /// Keep fields separate for phrase matching without changing the worker prompt.
    pub(crate) fn risk_text<'a>(
        &self,
        prompt: &'a str,
        packet: Option<&fw_contract::delegation_contract::TaskPacket>,
    ) -> std::borrow::Cow<'a, str> {
        let mut text = std::borrow::Cow::Borrowed(prompt);
        for field in [
            packet.map(|p| p.objective.as_str()),
            self.prompt_context.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        {
            text.to_mut().push('\n');
            text.to_mut().push_str(field);
        }
        text
    }

    pub(crate) fn paths(&self) -> &[String] {
        self.touched_paths.as_deref().unwrap_or_default()
    }

    pub(crate) fn valid_paths(&self) -> bool {
        self.paths().len() <= crate::auto_policy::MAX_CLASSIFY_TOUCHED_PATHS
            && self.paths().iter().all(|path| {
                !path.trim().is_empty()
                    && path.len() <= crate::auto_policy::MAX_TOUCHED_PATH_LEN
                    && !path.chars().any(char::is_control)
            })
    }

    /// Effective scope size (`medium` when omitted or `null`).
    #[must_use]
    pub fn effective_scope(&self) -> ScopeSize {
        self.scope_size.unwrap_or_default()
    }
}
