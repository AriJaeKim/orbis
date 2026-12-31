use super::TurnBudget;
use fw_core::direct_cli_runner::CLAUDE_ENABLE_TOOL_SEARCH_ENV;

impl TurnBudget {
    /// Global config overrides precede both exec and app-server. Neither the
    /// sandbox nor the selected tools, approval policy or effort are changed.
    pub(crate) fn stage_codex(self, args: &mut Vec<String>) {
        if self.compact_cli {
            args.splice(
                ..0,
                [
                    "-c".into(),
                    "features.compact_filesystem_context=true".into(),
                ],
            );
        }
    }

    /// Prefer deferred discovery to restricting tools. In particular Claude
    /// stream-json still requires --verbose. Respect explicit host overrides.
    pub(crate) fn compact_mcp(self, program: &str) -> bool {
        self.compact_cli
            && matches!(program, "claude" | "codex")
            && std::env::var_os("FW_COMPACT_MCP").is_none()
    }

    pub(crate) fn defer_tools(self, program: &str) -> bool {
        self.compact_cli
            && program == "claude"
            && std::env::var_os(CLAUDE_ENABLE_TOOL_SEARCH_ENV).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::context_policy::{BudgetProfile, ContextPolicy};

    #[test]
    fn staged_launch_preserves_permissions_effort_and_prompt_transport() {
        let mut policy = ContextPolicy {
            budget_profile: Some(BudgetProfile::Compact),
            ..Default::default()
        };
        for provider in [
            AgentProvider::Claude,
            AgentProvider::Codex,
            AgentProvider::Agy,
        ] {
            let request = RunRequest {
                provider,
                run_id: "run1".into(),
                parent_thread_id: "parent".into(),
                model: "test-model".into(),
                prompt: "private task".into(),
                worktree: None,
                permission_mode: PermissionMode::ReadOnly,
            };
            let build = |p: &ContextPolicy| {
                build_with_budget(
                    &request,
                    Some(crate::dispatch_eval::EffortLevel::High),
                    p.turn_budget(),
                )
                .unwrap()
            };
            policy.compact_cli = None;
            let mut staged = build(&policy);
            policy.compact_cli = Some(false);
            let legacy = build(&policy);
            assert_eq!(legacy, build(&ContextPolicy::default()));
            if provider == AgentProvider::Codex {
                assert_eq!(
                    staged.args.drain(..2).collect::<Vec<_>>(),
                    ["-c", "features.compact_filesystem_context=true"]
                );
                assert_eq!(staged.args.last().unwrap(), "-");
            }
            if provider != AgentProvider::Agy && std::env::var_os("FW_COMPACT_MCP").is_none() {
                assert_eq!(staged.env.remove("FW_COMPACT_MCP").as_deref(), Some("1"));
            }
            if provider == AgentProvider::Claude && std::env::var_os("ENABLE_TOOL_SEARCH").is_none()
            {
                assert_eq!(
                    staged.env.remove("ENABLE_TOOL_SEARCH").as_deref(),
                    Some("auto:0")
                );
            }
            assert_eq!(staged, legacy);
        }
    }
}
