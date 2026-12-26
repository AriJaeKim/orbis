use std::path::PathBuf;
pub(crate) enum Auth {
    ExplicitAgy,
    StandaloneAgy(PathBuf),
    T3 {
        home: PathBuf,
        source: PathBuf,
        provider: &'static str,
    },
}
pub(crate) fn provider_name_aliases(provider: &str) -> &'static [&'static str] {
    match provider {
        "claude" | "anthropic" => &["claude", "anthropic"],
        "codex" | "openai" => &["codex", "openai"],
        "antigravity" | "gemini" | "agy" => &["antigravity", "gemini", "agy"],
        "bonsai" => &["bonsai"],
        "qwen4" | "qwen4_local" => &["qwen4", "qwen4_local", "local"],
        "local" => &["local", "qwen4", "qwen4_local", "bonsai"],
        "colab" | "qwen4_colab" => &["colab", "qwen4_colab"],
        _ => &[],
    }
}
