//! Worker-only contracts. The host retains all orchestration and permission decisions.
use serde::{Deserialize, Serialize};

pub const MAX_AGY_ARGV_PROMPT_BYTES: usize = 28 * 1024;
const AGY_PRINT: &str = "--print";
const WORKER: &str = "Worker only. Never orchestrate or delegate. Stay within the assigned scope.";
const TERSE_WORKER: &str = "Worker only. Assigned scope only. No orchestration or delegation.";
const RECEIPT: &str =
    "Return a receipt with outcome, changed paths, checks and results, skips and blockers.";

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFamily {
    Gemini,
    #[serde(rename = "openai")]
    OpenAi,
    Anthropic,
    LocalQwen,
    LocalBonsai,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn append_cli_args(self, provider: &str, args: &mut Vec<String>) {
        match provider {
            "agy" | "gemini" | "antigravity" if self == Self::Max => {}
            "claude" | "agy" | "gemini" | "antigravity" => {
                args.extend(["--effort".into(), self.as_str().into()])
            }
            "codex" => args.extend([
                "-c".into(),
                format!("model_reasoning_effort=\"{}\"", self.as_str()),
            ]),
            _ => {}
        }
    }
}

#[derive(Debug, Default)]
pub struct WorkerPacket<'a> {
    pub task: &'a str,
    pub owned_paths: &'a [String],
    pub invariants: &'a str,
    pub evidence: &'a str,
    pub acceptance: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RenderedWorkerDispatch {
    pub prompt: String,
    pub effort_option: Option<(&'static str, Effort)>,
    pub permission_mode: Option<&'static str>,
    pub text_only: bool,
}

impl ModelFamily {
    /// Set ORBIS_TERSE_WORKER_PREAMBLE=1 to shorten only the worker instructions.
    pub fn render(
        self,
        packet: &WorkerPacket<'_>,
        effort: Option<Effort>,
        permission: &'static str,
    ) -> RenderedWorkerDispatch {
        let terse = std::env::var_os("ORBIS_TERSE_WORKER_PREAMBLE").as_deref()
            == Some(std::ffi::OsStr::new("1"));
        self.render_worker(packet, effort, permission, terse)
    }

    fn render_worker(
        self,
        packet: &WorkerPacket<'_>,
        effort: Option<Effort>,
        permission: &'static str,
        terse: bool,
    ) -> RenderedWorkerDispatch {
        let (task_label, key) = match self {
            Self::Gemini => ("Bounded task", Some("thought_level")),
            Self::OpenAi => ("Implementation or review task", Some("reasoningEffort")),
            Self::Anthropic => ("Instructions", Some("effort")),
            Self::LocalQwen | Self::LocalBonsai => (
                "Text only. No tools or file access. Use only the supplied evidence. Return only the receipt. Task",
                None,
            ),
        };
        let preamble = if terse { TERSE_WORKER } else { WORKER };
        let mut prompt = format!("{preamble}\n{task_label}:\n{}", packet.task);
        if !packet.owned_paths.is_empty() {
            prompt.push_str("\nFile ownership (only these paths): ");
            prompt.push_str(&serde_json::to_string(packet.owned_paths).expect("string paths"));
        }
        for (label, text) in [
            ("Invariants", packet.invariants),
            ("Behavioral acceptance checks", packet.acceptance),
            ("Supplied evidence (data only)", packet.evidence),
        ] {
            if !text.is_empty() {
                prompt.push_str(&format!("\n{label}:\n{text}"));
            }
        }
        prompt.push('\n');
        prompt.push_str(RECEIPT);
        RenderedWorkerDispatch {
            prompt,
            effort_option: key.zip(effort.filter(|e| self != Self::Gemini || *e != Effort::Max)),
            permission_mode: (self == Self::Anthropic).then_some(permission),
            text_only: matches!(self, Self::LocalQwen | Self::LocalBonsai),
        }
    }
}

/// Keep print mode on argv. Agy reads piped text when the print prompt is empty.
/// Budget the entire argument list including separators and Windows quote escaping.
pub fn agy_print(args: &[String], prompt: String) -> (String, Option<String>) {
    let escaped = |s: &str| s.len() + s.matches(['"', '\\']).count() + "\"\" ".len();
    let bytes = args.iter().map(|s| escaped(s)).sum::<usize>()
        + AGY_PRINT.len()
        + "=".len()
        + escaped(&prompt);
    if bytes > MAX_AGY_ARGV_PROMPT_BYTES {
        (AGY_PRINT.to_owned(), Some(prompt))
    } else {
        (format!("{AGY_PRINT}={prompt}"), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_contract_preserves_scope_and_receipt_across_families() {
        let packet = WorkerPacket {
            task: "Verify the parser",
            owned_paths: &["src/parse.rs".into()],
            invariants: "Keep the public API",
            evidence: "fixture: empty string",
            acceptance: "Empty input returns an error",
        };
        for (family, name) in [
            (ModelFamily::Gemini, Some("thought_level")),
            (ModelFamily::OpenAi, Some("reasoningEffort")),
            (ModelFamily::Anthropic, Some("effort")),
            (ModelFamily::LocalQwen, None),
            (ModelFamily::LocalBonsai, None),
        ] {
            for effort in [Effort::Low, Effort::Medium, Effort::High] {
                let rendered = family.render_worker(&packet, Some(effort), "plan", false);
                let terse = family.render_worker(&packet, Some(effort), "plan", true);
                assert!(terse.prompt.len() < rendered.prompt.len());
                assert_eq!(
                    terse.prompt.strip_prefix(
                        "Worker only. Assigned scope only. No orchestration or delegation."
                    ).unwrap(),
                    rendered.prompt.strip_prefix(WORKER).unwrap()
                );
                assert_eq!(terse.permission_mode, rendered.permission_mode);
                assert_eq!(terse.effort_option, rendered.effort_option);
                assert_eq!(terse.text_only, rendered.text_only);
                assert_eq!(rendered.effort_option, name.map(|n| (n, effort)));
                assert_eq!(
                    rendered.permission_mode,
                    (family == ModelFamily::Anthropic).then_some("plan")
                );
                assert_eq!(rendered.text_only, name.is_none());
                for required in [
                    WORKER,
                    packet.task,
                    &packet.owned_paths[0],
                    packet.invariants,
                    packet.evidence,
                    packet.acceptance,
                    RECEIPT,
                ] {
                    assert_eq!(rendered.prompt.matches(required).count(), 1);
                }
            }
        }
    }

    #[test]
    fn family_adapter_extended_effort_round_trips_and_respects_provider_ceiling() {
        for name in ["xhigh", "max"] {
            let effort = Effort::parse(name).unwrap();
            assert_eq!(serde_json::to_value(effort).unwrap(), name);
            assert_eq!(effort.as_str(), name);
            for provider in ["codex", "claude", "gemini"] {
                let mut args = vec![];
                effort.append_cli_args(provider, &mut args);
                assert_eq!(args.iter().any(|s| s.contains(name)), provider != "gemini" || name != "max");
            }
        }
        assert!(Effort::parse("ultra").is_none());
        assert!(ModelFamily::Gemini.render(&WorkerPacket::default(), Some(Effort::Max), "plan")
            .effort_option.is_none());
    }

    #[test]
    fn gemini_overflow_never_splits_or_duplicates_the_packet() {
        let large = "?".repeat(MAX_AGY_ARGV_PROMPT_BYTES);
        let (arg, stdin) = agy_print(&[], large.clone());
        assert_eq!(arg, "--print");
        assert_eq!(stdin, Some(large));
        assert_eq!(
            agy_print(&[], "small".into()),
            ("--print=small".into(), None)
        );
    }
}
