//! A local, redacted record of the last panic. Nothing is sent anywhere: one text file, overwritten each time, in the
//! data folder this window already reads. Secrets and user names are removed before the first byte is written.

use std::fs::OpenOptions;
use std::io::Write;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::runner::{home_dir, process_env, skill_dir_candidate};
use crate::{is_dir_non_reparse, is_regular_non_reparse};

pub const PANIC_FILE: &str = "desktop-last-panic.txt";
/// Used when the data folder does not exist yet; the installer's own folder.
const FALLBACK_HOME_DIR: &str = crate::runner::LEGACY_HOME_SUBDIR;
/// Longest panic message kept, in characters.
const MAX_MESSAGE_CHARS: usize = 2_000;
/// Runs of token characters this long are treated as secrets (the daemon's shortest bearer token).
const SECRET_RUN_CHARS: usize = crate::daemon_client::MIN_TOKEN_LEN;
/// Home directories shorter than this (such as `/`) are never substituted.
const MIN_HOME_CHARS: usize = 4;
const REDACTED: &str = "[REDACTED]";
const HOME_PLACEHOLDER: &str = "<home>";
const USER_PLACEHOLDER: &str = "<user>";
/// Folders whose next path segment is a user name.
const USER_PARENTS: [&str; 2] = ["users", "home"];
/// `name=value` or `name: value` pairs whose value is hidden whatever its length.
const SECRET_NAMES: [&str; 5] = ["token", "secret", "password", "api_key", "apikey"];

/// Replace the panic hook. The default hook is not chained because it prints the raw message.
pub fn install() {
    std::panic::set_hook(Box::new(|info| record(info.payload(), info.location())));
}

fn record(payload: &(dyn std::any::Any + Send), location: Option<&Location<'_>>) {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("panic without a text message");
    let location = location.map(|at| format!("{}:{}", at.file(), at.line())).unwrap_or_default();
    let home = home_dir(&process_env);
    let report = render(message, &location, home.as_deref());
    // A closed stderr must not turn the report into a second panic.
    let _ = writeln!(std::io::stderr(), "{report}");
    let candidates =
        skill_dir_candidate(&process_env).into_iter().chain(home.map(|home| home.join(FALLBACK_HOME_DIR)));
    if let Some(dir) = existing_dir(candidates) {
        let _ = write_report(&dir, &report);
    }
}

/// Never create a folder here: a new data folder would change which one the daemon resolves.
fn existing_dir(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|dir| is_dir_non_reparse(dir))
}

fn render(message: &str, location: &str, home: Option<&Path>) -> String {
    let message: String = message.chars().take(MAX_MESSAGE_CHARS).collect();
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!(
        "version={}\nunix_seconds={at}\nlocation={}\nmessage={}\n",
        env!("CARGO_PKG_VERSION"),
        redact_paths(location, home),
        redact(&message, home),
    )
}

fn write_report(dir: &Path, report: &str) -> std::io::Result<()> {
    let target = dir.join(PANIC_FILE);
    if std::fs::symlink_metadata(&target).is_ok_and(|meta| !is_regular_non_reparse(&meta)) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&target)?.write_all(report.as_bytes())
}

/// Remove secrets and user names from free text.
pub fn redact(text: &str, home: Option<&Path>) -> String {
    redact_secrets(&redact_paths(text, home))
}

fn redact_paths(text: &str, home: Option<&Path>) -> String {
    let mut out = text.to_string();
    if let Some(home) = home.and_then(Path::to_str).filter(|home| home.len() >= MIN_HOME_CHARS) {
        for form in [home.to_string(), home.replace('\\', "/"), home.replace('/', "\\"), home.replace('\\', "\\\\")] {
            out = replace_ignoring_ascii_case(&out, &form, HOME_PLACEHOLDER);
        }
    }
    redact_user_segments(&out)
}

fn replace_ignoring_ascii_case(text: &str, needle: &str, with: &str) -> String {
    // ASCII lowercasing keeps every byte offset, so offsets found here index the original text.
    let (haystack, needle) = (text.to_ascii_lowercase(), needle.to_ascii_lowercase());
    let mut out = String::new();
    let mut from = 0;
    while let Some(found) = haystack[from..].find(&needle) {
        out.push_str(&text[from..from + found]);
        out.push_str(with);
        from += found + needle.len();
    }
    out.push_str(&text[from..]);
    out
}

/// Catches profiles other than the current one, e.g. `C:\Users\<name>` or `/home/<name>`.
fn redact_user_segments(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let is_separator = |c: char| c == '/' || c == '\\';
    let ends_name = |c: char| is_separator(c) || matches!(c, '"' | '\'' | ':' | '\n' | '\r');
    let mut out = String::new();
    let mut copied = 0;
    for (index, _) in text.char_indices() {
        if index < copied || !text[..index].ends_with(is_separator) {
            continue;
        }
        let Some(parent) = USER_PARENTS.iter().find(|parent| lower[index..].starts_with(*parent)) else {
            continue;
        };
        let after = index + parent.len();
        let separators = text[after..].len() - text[after..].trim_start_matches(is_separator).len();
        let start = after + separators;
        let length = text[start..].find(ends_name).unwrap_or(text.len() - start);
        if separators == 0 || length == 0 {
            continue;
        }
        out.push_str(&text[copied..start]);
        out.push_str(USER_PLACEHOLDER);
        copied = start + length;
    }
    out.push_str(&text[copied..]);
    out
}

fn redact_secrets(text: &str) -> String {
    let is_delimiter = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '&' | '?' | '(' | ')');
    let mut out = String::new();
    let mut hide_next = false;
    // Set after a secret name that stands alone, as in `"password":` or `password =`, until its separator.
    let mut pending_secret_key = false;
    for piece in text.split_inclusive(is_delimiter) {
        let word = piece.trim_end_matches(is_delimiter);
        let tail = &piece[word.len()..];
        // `\"` in a Debug-formatted string leaves a backslash on the word.
        let bare = word.trim_end_matches('\\');
        if bare.is_empty() || bare == ":" || bare == "=" {
            if !bare.is_empty() && std::mem::take(&mut pending_secret_key) {
                hide_next = true;
            }
            out.push_str(piece);
            continue;
        }
        let lower = word.to_ascii_lowercase();
        let name = lower.trim_end_matches([':', '=']);
        // `password =value`: the separator is stuck to the value.
        let joined = std::mem::take(&mut pending_secret_key) && word.len() > 1 && word.starts_with([':', '=']);
        if name.ends_with("bearer") || (name.len() < lower.len() && SECRET_NAMES.iter().any(|n| name.ends_with(n))) {
            hide_next = true;
            out.push_str(word);
        } else if hide_next {
            hide_next = false;
            out.push_str(REDACTED);
        } else if joined {
            out.push_str(&word[..1]);
            out.push_str(REDACTED);
        } else if let Some(at) = named_value_start(&lower) {
            out.push_str(&word[..at]);
            out.push_str(REDACTED);
        } else {
            let key = lower.trim_end_matches('\\');
            pending_secret_key = SECRET_NAMES.iter().any(|name| key.ends_with(name));
            out.push_str(&redact_long_runs(word));
        }
        out.push_str(tail);
    }
    out
}

/// Byte offset of the value in `name=value` or `name:value` when the name marks a secret.
fn named_value_start(lower: &str) -> Option<usize> {
    let at = lower.find(['=', ':'])?;
    let named = SECRET_NAMES.iter().any(|name| lower[..at].ends_with(name));
    (named && at + 1 < lower.len()).then_some(at + 1)
}

fn redact_long_runs(word: &str) -> String {
    let is_token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '=' | '.');
    let mut out = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        out.push_str(if run.len() >= SECRET_RUN_CHARS { REDACTED } else { run });
        run.clear();
    };
    for c in word.chars() {
        if is_token(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "k3Jd9fLq2PzX8mNv4RtY7wBc1HsG6aQe0UiO5pAs";

    #[test]
    fn redacts_bearer_tokens_and_named_secrets() {
        for text in [
            format!("Authorization: Bearer {TOKEN}"),
            format!("header was \"Bearer {TOKEN}\""),
            format!("bad token={TOKEN}&next"),
            format!("{{\"token\":\"{TOKEN}\"}}"),
            format!("loose {TOKEN} value"),
        ] {
            let out = redact(&text, None);
            assert!(!out.contains(TOKEN), "{out}");
            assert!(out.contains(REDACTED), "{out}");
        }
        assert_eq!(redact("Bearer short", None), format!("Bearer {REDACTED}"));
        assert_eq!(redact("password: hunter2", None), format!("password: {REDACTED}"));
        assert_eq!(redact("index out of bounds: the len is 3", None), "index out of bounds: the len is 3");
    }

    #[test]
    fn redacts_short_secrets_behind_a_standalone_separator() {
        for (text, expected) in [
            (r#"{"password":"hunter2"}"#, r#"{"password":"[REDACTED]"}"#),
            (r#"{"token":"short"}"#, r#"{"token":"[REDACTED]"}"#),
            (r#"{"password": "hunter2"}"#, r#"{"password": "[REDACTED]"}"#),
            ("password = hunter2", "password = [REDACTED]"),
            ("password =hunter2", "password =[REDACTED]"),
            (r#"{\"password\":\"hunter2\"}"#, r#"{\"password\":\"[REDACTED]"}"#),
        ] {
            assert_eq!(redact(text, None), expected);
        }
        assert_eq!(redact("the token was rejected: 401", None), "the token was rejected: 401");
    }

    #[test]
    fn redacts_the_home_folder_and_other_user_profiles() {
        let home = Path::new(r"D:\Profiles\Jane Doe");
        let out = redact(r"open d:\profiles\jane doe\.claude\x and D:/Profiles/Jane Doe/y failed", Some(home));
        assert!(!out.to_ascii_lowercase().contains("jane"), "{out}");
        for text in [r"C:\Users\example-user\file", "/home/example-user/file", "/Users/example-user/file", r#""C:\\Users\\example-user\\file""#] {
            let out = redact(text, None);
            assert!(!out.contains("example-user"), "{out}");
            assert!(out.contains(USER_PLACEHOLDER) && out.contains("file"), "{out}");
        }
    }

    #[test]
    fn the_written_file_holds_only_redacted_text() {
        let dir = std::env::temp_dir().join(format!("fw-crash-report-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let report = render(
            &format!("request with Bearer {TOKEN} failed at /home/example-user/x"),
            "/home/example-user/src/lib.rs:7",
            Some(Path::new("/home/example-user")),
        );
        write_report(&dir, &report).unwrap();
        let written = std::fs::read_to_string(dir.join(PANIC_FILE)).unwrap();
        assert!(!written.contains(TOKEN) && !written.contains("example-user"), "{written}");
        assert!(written.contains("location=<home>/src/lib.rs:7"), "{written}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_data_folder_is_not_created() {
        let missing = std::env::temp_dir().join("fw-crash-report-missing-folder");
        assert_eq!(existing_dir([missing.clone()]), None);
        assert!(!missing.exists());
    }
}
