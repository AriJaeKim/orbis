//! Transport capabilities are assigned by the daemon, never by the request.
use super::{ServiceError, SessionService};
use crate::dispatch_eval::TaskKind;
use crate::provider_ingest::{CustomProviderKind, CustomProviderRecord};
use fw_contract::delegation_contract::{CapabilityGrant, TaskPacket};

pub(crate) fn ml_work(prompt: &str, paths: &[String]) -> bool {
    std::iter::once(prompt)
        .chain(paths.iter().map(String::as_str))
        .any(|value| {
            let lower = value.to_ascii_lowercase();
            let words: Vec<_> = lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|word| !word.is_empty())
                .collect();
            let normalized = words.join(" ");
            words.iter().any(|&part| {
                matches!(
                    part,
                    "ml" | "llm"
                        | "llms"
                        | "colab"
                        | "rag"
                        | "embedding"
                        | "embeddings"
                        | "inference"
                        | "finetuning"
                        | "finetune"
                        | "huggingface"
                        | "pytorch"
                        | "onnx"
                        | "gguf"
                        | "bonsai"
                        | "ollama"
                        | "llama"
                        | "vllm"
                        | "lora"
                        | "qlora"
                        | "quantization"
                        | "quantisation"
                        | "quantize"
                        | "quantized"
                        | "tensorflow"
                        | "transformers"
                        | "reranker"
                        | "reranking"
                        | "tokenization"
                        | "tokenizer"
                        | "tokenizers"
                        | "model"
                        | "models"
                ) || part.starts_with("qwen")
                    || part.starts_with("llama")
            }) || [
                "machine learning",
                "fine tun",
                "vector search",
                "vector database",
                "neural network",
                "deep learning",
                "hugging face",
                "retrieval augmented",
            ]
            .iter()
            .any(|marker| normalized.contains(marker))
        })
}

pub(crate) fn delegate_ml_work(
    prompt: &str,
    paths: &[String],
    packet: Option<&TaskPacket>,
) -> bool {
    ml_work(prompt, paths)
        || packet.is_some_and(|p| {
            ml_work(&p.objective, &p.scope.write_paths) || ml_work("", &p.evidence_refs)
        })
}

pub(crate) fn text_task_allowed(kind: Option<TaskKind>, packet: Option<&TaskPacket>) -> bool {
    !matches!(kind, Some(TaskKind::Implementation | TaskKind::Fix))
        && packet.is_none_or(|p| {
            !p.requires_worktree()
                && p.scope.write_paths.is_empty()
                && p.constraints.capabilities == CapabilityGrant::NONE
        })
}

pub(crate) fn ml_target(provider: &str, model: &str) -> bool {
    use super::AgentProvider;
    matches!(
        (AgentProvider::parse(provider), model),
        (Ok(AgentProvider::Codex), crate::dispatch_eval::ASTRA_MODEL)
            | (Ok(AgentProvider::Agy), "gemini-4-neon")
    )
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
