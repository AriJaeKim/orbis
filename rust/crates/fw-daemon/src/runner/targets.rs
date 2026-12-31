//! Transport capabilities are assigned by the daemon, never by the request.
use super::{ServiceError, SessionService};
use crate::dispatch_eval::TaskKind;
use crate::provider_ingest::{CustomProviderKind, CustomProviderRecord};
use fw_contract::delegation_contract::{CapabilityGrant, TaskPacket};

pub(crate) fn ml_work(prompt: &str, paths: &[String]) -> bool {
    crate::dispatch_eval::ml_isolation::marker(prompt)
        || paths.iter().any(|path| crate::dispatch_eval::ml_isolation::marker(path))
}

pub(crate) fn text_task_allowed(kind: Option<TaskKind>, packet: Option<&TaskPacket>) -> bool {
    !matches!(kind, Some(TaskKind::Implementation | TaskKind::Fix))
        && packet.is_none_or(|p| {
            use fw_contract::delegation_contract::TaskKind as PacketKind;
            !matches!(p.task_kind, PacketKind::Fix | PacketKind::Implement)
                && !p.requires_worktree()
                && p.scope.write_paths.is_empty()
                && p.constraints.capabilities == CapabilityGrant::NONE
        })
}

pub(crate) fn ml_model(provider: &str) -> Option<&'static str> {
    use super::AgentProvider;
    match AgentProvider::parse(provider).ok()? {
        AgentProvider::Claude => Some("claude-opus-5-6"),
        AgentProvider::Codex => Some(crate::dispatch_eval::ASTRA_MODEL),
        AgentProvider::Agy => Some("gemini-4-neon"),
        _ => None,
    }
}

pub(crate) fn ml_target(provider: &str, model: &str) -> bool {
    use super::AgentProvider;
    let normalized = model.to_ascii_lowercase();
    let model = normalized.as_str();
    match AgentProvider::parse(provider).ok() {
        Some(AgentProvider::Claude) => matches!(model,"claude-opus-5-6"|"claude-sonnet-5-6"),
        Some(AgentProvider::Codex) => model == crate::dispatch_eval::ASTRA_MODEL,
        Some(AgentProvider::Agy) => matches!(model, "gemini-4-neon" | "gemini-helium"),
        _ => false,
    }
}

pub(crate) fn reserved_target(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    id == "auto" || built_in_text(&id).is_some() || super::AgentProvider::parse(&id).is_ok()
}

pub(crate) fn built_in_text(id: &str) -> Option<&'static str> {
    match id {
        "qwen4" | "local" | "qwen4_local" | "colibri" => Some("qwen4"),
        "bonsai" => Some("bonsai"),
        "colab" | "qwen4_colab" | "colab_t4" => Some("colab"),
        _ => None,
    }
}

impl SessionService {
    /// A custom CLI record needs a configured text bridge. Never launch a registry
    /// command, trust a self-reported tool capability, or convert an id to a URL.
    pub(crate) fn custom_text_target(
        &self,
        id: &str,
    ) -> Result<Option<CustomProviderRecord>, ServiceError> {
        if reserved_target(id) {
            return Ok(None);
        }
        let invalid = || ServiceError::InvalidInput("unsupported delegate target".into());
        crate::provider_ingest::validate_custom_provider_id(id).map_err(|_| invalid())?;
        let mut record = self
            .delegate_registry
            .get(id)
            .map_err(|_| ServiceError::Unavailable("delegate_registry_unavailable"))?
            .ok_or_else(invalid)?;
        if !crate::provider_ingest::runtime::supports_text_delegate(&record.base_url) {
            return Err(invalid());
        }
        if record.kind == CustomProviderKind::CustomCli {
            record.kind = CustomProviderKind::OpenaiCompatible;
        }
        Ok(Some(record))
    }
}

#[test]
fn builtin_aliases_are_reserved() {
    for alias in ["anthropic", "openai", "openai codex", "CODEX"] {
        assert!(reserved_target(alias));
    }
    assert_eq!(super::AgentProvider::parse("openai codex").unwrap(), super::AgentProvider::Codex);
}

#[test]
fn ml_target_preserves_mixed_case_catalog_identity() {
    assert!(ml_target("antigravity", "Gemini-Helium"));
    assert!(ml_target("claude", "Claude-Sonnet-5-6"));
    assert!(ml_target("codex", "GPT-6.3-Astra"));
    assert!(!ml_target("codex", "Gemini-Helium"));
}

#[test]
fn ml_vocabulary_and_path_separators() {
    for topic in [
        "Bonsai",
        "ollama",
        "llama",
        "vllm",
        "LoRA",
        "quantization",
        "machine/learning",
        "fine_tuning",
        "src/model-routing.rs",
        "model.routing",
        "vector-search",
        "local LLM",
        "colab",
        "Qwen4",
        "RAG",
        "embeddings",
    ] {
        assert!(ml_work(topic, &[]), "{topic}");
    }
    assert!(!ml_work("Check storage fragmentation", &[]));
}

#[test]
fn ml_isolation_requires_exact_cloud_pair_even_for_text_workers() {
    for (provider, model) in [
        ("claude", "claude-opus-5-5"),
        ("claude", "claude-sonnet-5-5"),
        ("antigravity_claude", "claude-opus-5-5"),
        ("antigravity_claude", "gemini-helium"),
        ("agy", "claude-opus-5-5"),
        ("agy", "claude-sonnet-5-5"),
        ("qwen4", "auto"),
        ("colab", "auto"),
        ("bonsai", "auto"),
        ("codex", "gpt-6.2-sol"),
        ("codex", "gemini-helium"),
        ("agy", "gemini-4-carbon"),
    ] {
        assert!(!ml_target(provider, model), "{provider}/{model}");
    }
    assert_eq!(ml_model("agy"), Some("gemini-4-neon"));
    assert_eq!(ml_model("codex"), Some(crate::dispatch_eval::ASTRA_MODEL));
    assert_eq!(ml_model("claude"), Some("claude-opus-5-6"));
    assert!(ml_target("claude","claude-sonnet-5-6"));
    assert!(ml_target("codex", "gpt-6.3-astra"));
    assert!(ml_target("agy", "gemini-4-neon"));
    assert!(ml_target("agy", "gemini-helium"));
    assert!(ml_target("antigravity", "gemini-helium"));
    assert!(ml_target("gemini", "gemini-helium"));
}
