//! Detect context independently of task kind. An explicit false never masks other signals.
use super::DispatchEvalRequest;
use crate::native_harness::ChatMessage;

impl ChatMessage {
    pub(crate) fn has_ml_context(&self) -> bool {
        handoff_has_ml(&self.content, self.verified_handoff && self.generated_snapshot)
    }
}

/// Only the fixed hook notice and a known local provider label are routing-neutral.
/// Inspect the rest, including any new bookmark appended after the excerpt.
pub(crate) fn handoff_has_ml(text: &str, generated: bool) -> bool {
    if generated && let Some((provider, metadata, body)) = snapshot_fields(text) {
        return (!crate::auto_router::is_local_provider(provider) && marker(provider))
            || marker(metadata) || marker(body);
    }
    marker(text)
}

/// Scan the entire assembled packet, exempting at most one exact, already
/// classified snapshot. Copies in task text, rules or other turns still count.
pub(crate) fn packet_has_ml(text: &str, clean_snapshot: Option<&str>) -> bool {
    if let Some((before, after)) = clean_snapshot.and_then(|s| text.split_once(s)) {
        marker(before) || marker(after)
    } else {
        marker(text)
    }
}

pub(crate) fn snapshot_fields(text: &str) -> Option<(&str, &str, &str)> {
    use fw_hooks::handoff_snapshot::MARKER;
    let header = text.strip_prefix(MARKER)?.strip_prefix(concat!(
        "\n# Handoff snapshot\n\n",
        "Automatic zero-LLM snapshot written by Fleet Watch at an idle Stop. ",
        "A handoff the agent writes itself replaces it.\n\n- Written: ",
    ))?;
    let (written, rest) = header.split_once('\n')?;
    let stamp = chrono::DateTime::parse_from_rfc3339(written).ok()?;
    if stamp.format("%Y-%m-%dT%H:%M:%SZ").to_string() != written || stamp.offset().local_minus_utc() != 0 {
        return None;
    }
    let (provider, rest) = rest.strip_prefix("- Provider: ")?.split_once('\n')?;
    let (metadata, body) = rest.split_once("\n\n## Last assistant message (excerpt)\n\n")?;
    let mut lines = metadata.split('\n');
    let valid = |s: &str| !s.is_empty() && s.trim() == s && !s.contains('\r');
    for label in ["- Session: ", "- Thread: ", "- Working directory: "] {
        if !valid(lines.next()?.strip_prefix(label)?) {
            return None;
        }
    }
    (valid(provider) && lines.next().is_none() && body.starts_with('>')).then_some((provider, metadata, body))
}

impl DispatchEvalRequest {
    /// Merge validated packet scope before risk, confirmation and model selection.
    pub(crate) fn inspect_packet(&mut self, packet: &fw_contract::delegation_contract::TaskPacket) {
        let paths = self.touched_paths.get_or_insert_default();
        for path in &packet.scope.write_paths {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
        self.inspect_prompt(&packet.objective);
        self.inspect_prompt(&packet.task_id);
        for field in packet.scope.project.iter().chain(&packet.acceptance).chain(&packet.evidence_refs) {
            self.inspect_prompt(field);
        }
    }

    pub(crate) fn has_ml_context(&self) -> bool {
        self.touches_ml == Some(true)
            || self.paths().iter().any(|path| marker(path))
            || self.prompt_context.as_deref().is_some_and(marker)
    }

    pub(crate) fn excludes_claude_target(&self, provider: &str, model: Option<&str>) -> bool {
        self.excludes_claude_endpoint(provider)
            && !crate::runner::targets::ml_target(provider, model.unwrap_or_default())
    }

    pub(crate) fn excludes_claude_endpoint(&self, provider: &str) -> bool {
        is_claude_identifier(provider) && self.has_ml_context()
    }

    pub(crate) fn inspect_recorded_prompt(&mut self, prompt: &str, history: &[ChatMessage]) {
        let snapshot = history.iter().find(|m| m.verified_handoff && m.generated_snapshot);
        if history.iter().any(ChatMessage::has_ml_context)
            || packet_has_ml(prompt, snapshot.map(|m| m.content.as_str()))
        {
            self.touches_ml = Some(true);
        }
    }

    // Also inspect the actual prompt without copying it into routing metadata.
    pub(crate) fn inspect_prompt(&mut self, prompt: &str) {
        if marker(prompt) {
            self.touches_ml = Some(true);
        }
    }
}

pub(crate) fn is_claude_identifier(text: &str) -> bool {
    [text.to_ascii_lowercase(), normalize_identifier(text)]
        .iter()
        .flat_map(|s| s.split(|c: char| !c.is_ascii_alphabetic()))
        .any(|word| {
            matches!(
                word,
                "claude"
                    | "claudeagent"
                    | "claudecode"
                    | "anthropic"
                    | "opus"
                    | "sonnet"
                    | "haiku"
                    | "fable"
            )
        })
}

pub(crate) fn marker(text: &str) -> bool {
    let normalized = normalize_identifier(text);
    matches_marker(&normalized)
        || (normalized.len() != text.len() && matches_marker(&text.to_ascii_lowercase()))
}

pub(crate) fn normalize_identifier(text: &str) -> String {
    // Split punctuation and identifier boundaries. Substrings like "storage" and
    // "html" must not be treated as RAG or ML.
    let mut normalized = String::with_capacity(text.len());
    let mut previous = ' ';
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_uppercase()
            && (previous.is_ascii_lowercase()
                || (previous.is_ascii_uppercase()
                    && chars.peek().is_some_and(char::is_ascii_lowercase)
                    // A final 's' pluralizes LLMs. In MLUsage it belongs to Usage.
                    && (chars.peek() != Some(&'s')
                        || chars.clone().nth(1).is_some_and(|c| c.is_ascii_alphabetic()))))
        {
            normalized.push(' ');
        }
        normalized.push(ch.to_ascii_lowercase());
        previous = ch;
    }
    normalized
}

fn matches_marker(normalized: &str) -> bool {
    let mut prev = "";
    for word in normalized
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
    {
        if matches!(
            word,
            "ml" | "mls"
                | "rag"
                | "colab"
                | "llm"
                | "llms" | "localllm" | "localllms" | "modelroutingtasks"
                | "embedding"
                | "embeddings"
                | "weights"
                | "finetune"
                | "finetuned"
                | "finetuning"
                | "training"
                | "tokenizer"
                | "tokenizers"
                | "inference"
                | "modelrouting"
                | "modelrouter"
                | "modelcalibration"
                | "machinelearning"
                | "huggingface" | "pytorch" | "onnx" | "gguf" | "gliclass"
                | "bonsai" | "ollama" | "vllm" | "lora" | "qlora"
                | "quantization" | "quantisation" | "quantize" | "quantized"
                | "tensorflow" | "transformers" | "reranker" | "rerankers" | "reranking"
                | "tokenization"
        ) || word.starts_with("qwen")
            || word.starts_with("llama")
            || word.contains("gliclass")
            || matches!(
                (prev, word),
                ("machine" | "deep", "learning")
                    | ("vector", "search" | "searches" | "database" | "databases")
                    | ("neural", "network" | "networks")
                    | ("hugging", "face")
                    | ("gli", "class")
                    | ("retrieval", "augmented")
                    | (
                        "model",
                        "routing"
                            | "router"
                            | "drift"
                            | "weights"
                            | "training"
                            | "inference"
                            | "calibration"
                    )
                    | ("fine", "tune" | "tuning" | "tuned")
            )
        {
            return true;
        }
        prev = word;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_model_identifiers_do_not_exclude_claude_while_ml_bigrams_do() {
        for ordinary in [
            "ViewModel",
            "src/models/user.rs",
            "model_id",
            "update UserModel schema",
            "refactor models directory",
            "model fine-grained locking",
        ] {
            assert!(!marker(ordinary), "false positive ML marker for {ordinary}");
            let req = DispatchEvalRequest::inferred("implementation", &[ordinary.to_owned()]);
            assert!(
                !req.excludes_claude_endpoint("claude"),
                "ordinary code {ordinary} must not exclude Claude"
            );
        }

        for ml_term in [
            "model_routing",
            "modelRouting",
            "model router",
            "model drift",
            "model weights",
            "model training",
            "fine tuning",
            "model finetuning",
            "model inference",
            "model calibration",
            "model_calibration",
            "modelCalibration",
            "modelcalibration",
        ] {
            assert!(marker(ml_term), "expected ML marker for {ml_term}");
            let mut req = DispatchEvalRequest::inferred("implementation", &[]);
            req.prompt_context = Some(ml_term.to_owned());
            assert!(
                req.excludes_claude_endpoint("claude"),
                "ML context {ml_term} must exclude Claude"
            );
        }
        assert!(
            marker(crate::calibration::OUTPUT_CONTRACT),
            "calibration OUTPUT_CONTRACT must trigger ML isolation"
        );
    }
}
