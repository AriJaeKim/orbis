//! Detect context independently of task kind. An explicit false never masks other signals.
use super::DispatchEvalRequest;

impl DispatchEvalRequest {
    pub(crate) fn has_ml_context(&self) -> bool {
        self.touches_ml == Some(true)
            || self.paths().iter().any(|path| marker(path))
            || self.prompt_context.as_deref().is_some_and(marker)
    }

    pub(crate) fn excludes_claude_endpoint(&self, provider: &str) -> bool {
        ["claude", "claudeagent", "anthropic"]
            .iter()
            .any(|name| provider.trim().eq_ignore_ascii_case(name))
            && self.has_ml_context()
    }

    // Also inspect the actual prompt without copying it into routing metadata.
    pub(crate) fn inspect_prompt(&mut self, prompt: &str) {
        if marker(prompt) {
            self.touches_ml = Some(true);
        }
    }
}

fn marker(text: &str) -> bool {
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
    matches_marker(&normalized)
        || (normalized.len() != text.len() && matches_marker(&text.to_ascii_lowercase()))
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
                | "llms"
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
                | "machinelearning"
        ) || word.starts_with("qwen")
            || matches!(
                (prev, word),
                ("machine", "learning")
                    | ("model", "routing" | "router")
                    | ("fine", "tune" | "tuning" | "tuned")
            )
        {
            return true;
        }
        prev = word;
    }
    false
}
