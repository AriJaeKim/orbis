use super::{MAX_CLI_ARGV_PROMPT_BYTES, MAX_PROMPT_BODY_BYTES, PromptError};
use std::process::Command;

/// Inspect the chosen transport after formatting history, images and provider flags.
/// A .cmd shim or explicit API profile carries the prompt separately on stdin.
pub(super) fn validate(cmd: &Command, stdin: Option<&str>) -> Result<(), PromptError> {
    let oversized = || PromptError::InvalidInput("prompt_too_large".into());
    if stdin.is_some_and(|s| s.len() > MAX_PROMPT_BODY_BYTES) {
        return Err(oversized());
    }
    let mut units = cmd.get_program().to_string_lossy().encode_utf16().count() + 3;
    for arg in cmd.get_args() {
        let arg = arg.to_string_lossy();
        if arg.len() > MAX_CLI_ARGV_PROMPT_BYTES {
            return Err(oversized());
        }
        // Allow a separator and quotes. Windows doubles backslashes before
        // embedded and closing quotes and escapes each literal quote.
        units += 3 + arg.encode_utf16().count();
        let mut slashes = 0;
        for byte in arg.bytes() {
            if byte == b'"' {
                units += slashes + 1;
            }
            slashes = if byte == b'\\' { slashes + 1 } else { 0 };
        }
        units += slashes;
    }
    if units > 32_767 {
        return Err(oversized());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_rules_enriched_prompt_obeys_selected_transport() {
        let mut prompt = "a".repeat(30_000);
        let rules = serde_json::json!({"rules":[{"enabled":true,"text":"Check formatting"}]});
        prompt.push_str(&crate::project_rules::section(&rules));
        let cmd = &mut Command::new("claude");
        cmd.arg("-p");
        assert!(validate(cmd, Some(&prompt)).is_ok());
        assert!(validate(cmd, Some(&"a".repeat(MAX_PROMPT_BODY_BYTES + 1))).is_err());
        assert!(validate(cmd.arg(prompt), None).is_err());
        assert!(validate(Command::new("agy").arg("\"".repeat(17_000)), None).is_err());
    }
}
