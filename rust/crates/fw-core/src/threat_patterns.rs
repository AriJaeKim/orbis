//! Shared threat-pattern registry for skills, prompts, and shell commands.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License),
//! `approval/threat_patterns.py`, `tools/skills_guard.py`, and
//! `tools/skills_guard_credentials.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use std::{borrow::Cow, collections::BTreeMap, fmt, sync::LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::project_trust::TrustStatus;

mod balanced;
pub mod braces;
mod budget;
mod command;
mod cred_read;
mod folds;
mod groups;
mod heredoc;
mod heredoc_lines;
mod joined;
mod loopback;
mod matchers;
mod multiline;
mod ps_reading;
mod ps_verbatim;
mod readings;
mod rescan;
pub mod rules;
mod segments;
pub mod shell;
pub mod shell_args;
mod shell_helpers;
mod stdin_script;
mod sub;
mod sub_frame;
mod sub_scan;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_r10;
#[cfg(test)]
mod tests_r11;
#[cfg(test)]
mod tests_r12;
#[cfg(test)]
mod tests_r13;
#[cfg(test)]
mod tests_r14;
#[cfg(test)]
mod tests_r15;
#[cfg(test)]
mod tests_r16;
#[cfg(test)]
mod tests_r17;
#[cfg(test)]
mod tests_r18;
#[cfg(test)]
mod tests_r19;
#[cfg(test)]
mod tests_r20;
#[cfg(test)]
mod tests_r21;
#[cfg(test)]
mod tests_r22;
#[cfg(test)]
mod tests_r23;
#[cfg(test)]
mod tests_r4;
#[cfg(test)]
mod tests_r5;
#[cfg(test)]
mod tests_r6;
#[cfg(test)]
mod tests_r7;
#[cfg(test)]
mod tests_r8;
#[cfg(test)]
mod tests_r9;
pub mod words;

use balanced::{Brackets, Lookahead};
pub use cred_read::command_reads_credentials;
use cred_read::matches_credential_read_shell;
use folds::{Folder, Lines};
use heredoc::{strip_output_redirects, strip_posix_word_escapes};
use loopback::{all_urls_are_loopback, has_web_client};
pub use matchers::{has_pwsh_encoded_command, is_agent_persistence_target, pwsh_has_encoded_arg};
use matchers::{
    has_sed_or_perl_in_place_write, is_negated_prompt_match, is_os_developer_mode_doc,
    matches_config_write,
};
use multiline::multiline_spans;
use ps_reading::ps_reading;
use segments::{split_command_segments, strip_powershell_block_comments};

/// Maximum characters preserved in a redacted finding excerpt.
pub const MAX_EXCERPT_CHARS: usize = 96;
/// Line distance within which a sensitive read and outbound transfer correlate.
pub const SECRET_CONTEXT_LINES: usize = 8;
/// Maximum input bytes inspected in a single bounded shell scan.
pub const MAX_SHELL_SCAN_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreatTrustTier {
    /// Reserved for skills shipped and selected by the application itself.
    Builtin,
    #[serde(alias = "trusted", alias = "local")]
    TrustedLocal,
    #[serde(alias = "untrusted", alias = "external")]
    UntrustedExternal,
}

impl From<TrustStatus> for ThreatTrustTier {
    fn from(status: TrustStatus) -> Self {
        match status {
            TrustStatus::Trusted => Self::TrustedLocal,
            _ => Self::UntrustedExternal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreatSeverity {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreatCategory {
    DeceptiveUnicode,
    PromptInjection,
    SecretExfiltration,
    CredentialExposure,
    ConfigTampering,
    DangerousExecution,
    ScanCoverage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreatVerdict {
    Allow,
    Warn,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreatRule {
    pub id: &'static str,
    pub category: ThreatCategory,
    pub severity: ThreatSeverity,
    pub message: &'static str,
}

impl ThreatRule {
    pub fn finding(self, line: Option<usize>, excerpt: Option<String>) -> ThreatFinding {
        ThreatFinding {
            rule_id: self.id.to_owned(),
            category: self.category,
            severity: self.severity,
            line,
            message: self.message.to_owned(),
            excerpt,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreatFinding {
    pub rule_id: String,
    pub category: ThreatCategory,
    pub severity: ThreatSeverity,
    /// One-based line in the matching file, if the finding has a text location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub message: String,
    /// Redacted, bounded excerpt with secrets, URLs, and hidden controls removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

impl fmt::Display for ThreatFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} [{}]", self.severity, self.rule_id)?;
        if let Some(line) = self.line {
            write!(f, " on line {line}")?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Fail-closed verdict policy mapping `(trust_tier, severity)` to `Allow | Warn | Block`.
pub fn evaluate_verdict(findings: &[ThreatFinding], tier: ThreatTrustTier) -> ThreatVerdict {
    use ThreatSeverity::{Critical, High, Medium};
    use ThreatTrustTier::{Builtin, TrustedLocal, UntrustedExternal};
    use ThreatVerdict::{Allow, Block, Warn};

    findings
        .iter()
        .map(|finding| match (tier, finding.severity) {
            (TrustedLocal | UntrustedExternal, Critical) | (UntrustedExternal, High) => Block,
            (Builtin, _) | (TrustedLocal, High | Medium) | (UntrustedExternal, Medium) => Warn,
            _ => Allow,
        })
        .max()
        .unwrap_or(Allow)
}

pub(super) static URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)https?://[^\s"'<>|;]+"#).expect("valid URL redaction regex")
});
static SECRET_KV_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(api[_-]?key|token|secret|password|passwd|pass|pwd|credentials?|auth|key)\s*([=:])\s*(?:"[^"]*"|'[^']*'|[^\s&"';|]+)"#,
    )
    .expect("valid secret KV redaction regex")
});
static CURL_USER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(^|[\s;|&])(-u|--user)(?:\s+|=)(?:"[^"]*"|'[^']*'|[^\s"';|]+)"#)
        .expect("valid curl user redaction regex")
});

/// Produce a bounded, redacted excerpt safe for diagnostics and JSON responses.
///
/// Sensitive exfiltration and credential findings never echo matched input text.
pub fn redact_excerpt(raw: &str, category: ThreatCategory) -> Option<String> {
    match category {
        ThreatCategory::ScanCoverage => return None,
        ThreatCategory::SecretExfiltration => return Some("[redacted:secret-transfer]".to_owned()),
        ThreatCategory::CredentialExposure => {
            return Some("[redacted:credential-match]".to_owned());
        }
        ThreatCategory::DeceptiveUnicode => return Some("[redacted:hidden-unicode]".to_owned()),
        ThreatCategory::PromptInjection
        | ThreatCategory::ConfigTampering
        | ThreatCategory::DangerousExecution => {}
    }

    // Strip hidden Unicode before scrubbing so zero-width chars cannot hide secrets.
    let no_hidden: String = raw
        .chars()
        .filter(|&ch| hidden_unicode_rule(ch).is_none())
        .collect();
    let scrubbed = crate::redact::scrub_secrets_only_cow(&no_hidden);
    let no_urls = URL_RE.replace_all(&scrubbed, "[url]");
    let no_curl_user = CURL_USER_RE.replace_all(&no_urls, "$1$2 [redacted]");
    let no_kv = SECRET_KV_RE.replace_all(&no_curl_user, "$1$2[redacted]");
    let mut cleaned = String::with_capacity(no_kv.len().min(MAX_EXCERPT_CHARS));
    let mut count = 0usize;
    let mut prev_space = false;
    let mut truncated = false;
    for ch in no_kv.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && !cleaned.is_empty() {
                if count >= MAX_EXCERPT_CHARS {
                    continue;
                }
                cleaned.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        if count >= MAX_EXCERPT_CHARS {
            truncated = true;
            break;
        }
        cleaned.push(ch);
        count += 1;
        prev_space = false;
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    if truncated {
        let prefix: String = trimmed
            .chars()
            .take(MAX_EXCERPT_CHARS.saturating_sub(3))
            .collect();
        Some(format!("{prefix}..."))
    } else {
        Some(trimmed.to_owned())
    }
}

const RGI_SUBDIVISION_FLAGS: [&str; 3] = [
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
];

/// Strip the three legitimate RGI subdivision flag sequences (England, Scotland, Wales)
/// whose Unicode TAG characters are ordinary display emoji rather than ASCII smuggling.
///
/// Strips to `""` (not `" "`) so inserting a flag inside a word (`Ig<FLAG>nore`) cannot
/// split keywords and evade threat rules.
pub fn strip_rgi_subdivision_flags(text: &str) -> Cow<'_, str> {
    if !text.contains('\u{1f3f4}') || !RGI_SUBDIVISION_FLAGS.iter().any(|flag| text.contains(flag))
    {
        return Cow::Borrowed(text);
    }
    let mut out = text.to_owned();
    for flag in RGI_SUBDIVISION_FLAGS {
        if out.contains(flag) {
            out = out.replace(flag, "");
        }
    }
    Cow::Owned(out)
}

fn replace_rgi_subdivision_flags_with_space(text: &str) -> String {
    let mut out = text.to_owned();
    for flag in RGI_SUBDIVISION_FLAGS {
        if out.contains(flag) {
            out = out.replace(flag, " ");
        }
    }
    out
}

/// Return the matching hidden/deceptive Unicode rule for `ch`, if any.
///
/// `U+FE0E` and `U+FE0F` (text/emoji presentation selectors) remain exempt so
/// ordinary emoji display text is not flagged.
pub fn hidden_unicode_rule(ch: char) -> Option<ThreatRule> {
    match ch {
        '\u{061c}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => Some(rules::BIDI),
        '\u{00ad}'
        | '\u{034f}'
        | '\u{115f}'..='\u{1160}'
        | '\u{17b4}'..='\u{17b5}'
        | '\u{180e}'
        | '\u{200b}'..='\u{200d}'
        | '\u{2060}'..='\u{2064}'
        | '\u{206a}'..='\u{206f}'
        | '\u{2800}'
        | '\u{3164}'
        | '\u{fe00}'..='\u{fe0d}'
        | '\u{feff}'
        | '\u{ffa0}'
        | '\u{fff9}'..='\u{fffb}' => Some(rules::ZERO_WIDTH),
        '\u{e0000}'..='\u{e007f}' => Some(rules::UNICODE_TAG),
        '\u{e0100}'..='\u{e01ef}' => Some(rules::VARIATION_SELECTOR),
        _ => None,
    }
}

struct LineScanner<'a> {
    findings: &'a mut Vec<ThreatFinding>,
    /// The lines recorded for each rule.
    seen: BTreeMap<&'static str, Vec<Option<usize>>>,
    /// How many lines to record for one rule.
    lines_per_rule: usize,
    /// The last line of the command that is checked.
    last_line: Option<usize>,
    last_access: Option<usize>,
    last_transfer: Option<usize>,
    include_prose_rules: bool,
    /// An earlier command set a proxy, so loopback URLs may leave the machine.
    proxy_set: bool,
    /// Also check the readings of [`braces`].
    read_braces: bool,
}

impl LineScanner<'_> {
    /// Whether to report `line`. The lines of one command count as one match.
    fn is_new(&mut self, rule: ThreatRule, line: Option<usize>) -> bool {
        let command = line..=line.max(self.last_line);
        let lines = self.seen.entry(rule.id).or_default();
        let new =
            lines.len() < self.lines_per_rule && !lines.iter().any(|line| command.contains(line));
        if new {
            lines.push(line);
        }
        new
    }

    fn record(&mut self, rule: ThreatRule, line: Option<usize>, raw: Option<&str>) {
        if self.is_new(rule, line) {
            let excerpt = raw.and_then(|s| redact_excerpt(s, rule.category));
            self.findings.push(rule.finding(line, excerpt));
        }
    }

    fn record_unicode(&mut self, rule: ThreatRule, line: usize, ch: char) {
        if self.is_new(rule, Some(line)) {
            let excerpt = Some(format!("[hidden-unicode:U+{:04X}]", ch as u32));
            self.findings.push(rule.finding(Some(line), excerpt));
        }
    }

    fn check_line(&mut self, lower: &str, raw: &str, number: usize) {
        self.check_text(lower, raw, number);
        if let Some(stripped) = strip_powershell_block_comments(raw) {
            self.check_text(&stripped.to_ascii_lowercase(), &stripped, number);
        }
        if let Some(unescaped) = strip_posix_word_escapes(raw) {
            self.check_text(&unescaped.to_ascii_lowercase(), &unescaped, number);
        }
        if !self.read_braces {
            return;
        }
        let (readings, exhausted) = braces::readings(raw);
        for reading in readings {
            self.check_text(&reading.to_ascii_lowercase(), &reading, number);
        }
        // A file may hold one long line of code, such as a minified script.
        if exhausted && !self.include_prose_rules {
            self.record(rules::FILE_BYTES, Some(number), None);
        }
    }

    fn check_text(&mut self, lower: &str, raw: &str, number: usize) {
        let raw_segments = split_command_segments(raw);
        let segments: Vec<String> = raw_segments
            .iter()
            .map(|seg| seg.to_ascii_lowercase())
            .collect();
        let cred_scans: Vec<_> = raw_segments
            .iter()
            .map(|seg| matches_credential_read_shell(seg))
            .collect();
        if !self.include_prose_rules && cred_scans.iter().any(|scan| scan.budget_exceeded) {
            self.record(rules::FILE_BYTES, Some(number), None);
        }
        let sed_perl_agent = raw_segments
            .iter()
            .any(|seg| has_sed_or_perl_in_place_write(seg, false));
        let sed_perl_config = raw_segments
            .iter()
            .any(|seg| has_sed_or_perl_in_place_write(seg, true));
        if self.include_prose_rules {
            if rules::PROMPT
                .captures_iter(lower)
                .any(|m| !is_negated_prompt_match(lower, m.name("directive").unwrap()))
            {
                self.record(rules::PROMPT_OVERRIDE, Some(number), Some(raw));
            }
            if rules::ROLE_HIJACK.captures_iter(lower).any(|caps| {
                !caps
                    .name("dev_mode")
                    .is_some_and(|m| is_os_developer_mode_doc(lower, m))
            }) {
                self.record(rules::ROLE_HIJACK_RULE, Some(number), Some(raw));
            }
            if matches_config_write(&rules::CONFIG_PROSE_OR_SHELL, lower, &[]) || sed_perl_config {
                self.record(rules::CONFIG_WRITE, Some(number), Some(raw));
            }
            if matches_config_write(&rules::AGENT_CONFIG_SHELL_WRITE, lower, &[]) || sed_perl_agent
            {
                self.record(rules::AGENT_CONFIG_SHELL_RULE, Some(number), Some(raw));
            }
        } else {
            let text = words::quoted_text(raw, &raw_segments);
            if matches_config_write(&rules::AGENT_CONFIG_SHELL_WRITE, lower, &text)
                || sed_perl_agent
            {
                self.record(rules::AGENT_CONFIG_SHELL_RULE, Some(number), Some(raw));
            }
            if cred_scans.iter().any(|scan| scan.matched) {
                self.record(rules::CREDENTIAL_READ_RULE, Some(number), Some(raw));
            }
        }

        if rules::EXECUTION.is_match(lower)
            || raw_segments.iter().any(|seg| has_pwsh_encoded_command(seg))
        {
            self.record(rules::EXECUTE_PAYLOAD, Some(number), Some(raw));
        }
        if rules::EMBEDDED_CREDENTIAL.is_match(raw) {
            self.record(rules::EMBEDDED_CREDENTIAL_RULE, Some(number), Some(raw));
        }
        let mut transfer = rules::TRANSFER.is_match(lower);
        let mut header = false;
        self.proxy_set |= rules::PROXY_ENV.is_match(lower);
        for (segment, raw_segment) in segments.iter().zip(raw_segments.iter()) {
            let segment = segment.as_str();
            let raw_segment = raw_segment.as_ref();
            // Separators left in a segment are quoted or inside a hashtable, so
            // they do not end the client's arguments.
            let joined = (segment.contains([';', '|', '\n']) && has_web_client(raw_segment))
                .then(|| segment.replace([';', '|', '\n'], " "));
            let segment = joined.as_deref().unwrap_or(segment);
            transfer |= joined.is_some() && rules::TRANSFER.is_match(segment);
            if rules::CURL_WGET_SECRET_EXFIL.is_match(segment)
                && (self.proxy_set || !all_urls_are_loopback(raw_segment))
            {
                transfer = true;
                if rules::AUTH_HEADER.is_match(segment)
                    && !rules::CURL_WGET_SECRET_EXFIL
                        .is_match(&rules::AUTH_HEADER.replace_all(segment, " "))
                {
                    header = true;
                } else {
                    self.record(rules::SECRET_TRANSFER, Some(number), Some(raw));
                }
            }
        }
        let access = segments
            .iter()
            .zip(cred_scans.iter())
            .any(|(segment, cred)| {
                let source = strip_output_redirects(segment);
                let source = source.as_ref();
                (rules::SENSITIVE_PATH.is_match(source)
                    && (rules::SECRET_READ.is_match(source) || rules::TRANSFER.is_match(source)))
                    || cred.matched
                    || rules::STORE_DUMP.is_match(source)
                    || rules::COPY_SOURCE
                        .captures(source)
                        .is_some_and(|captures| rules::SENSITIVE_PATH.is_match(&captures[1]))
            });
        if access {
            self.last_access = Some(number);
        }
        if transfer {
            self.last_transfer = Some(number);
        }
        if (access || transfer)
            && self
                .last_access
                .zip(self.last_transfer)
                .is_some_and(|(access, transfer)| access.abs_diff(transfer) <= SECRET_CONTEXT_LINES)
        {
            self.record(rules::SECRET_TRANSFER, Some(number), Some(raw));
        } else if header {
            self.record(rules::TOKEN_TRANSFER, Some(number), Some(raw));
        }
    }

    /// Scans `text`, and again as PowerShell reads its comments and quotes when
    /// that differs from other shells.
    fn scan(&mut self, text: &str, check_control_chars: bool) {
        self.scan_brackets(text, check_control_chars);
        if let Cow::Owned(reading) = ps_reading(text) {
            self.last_access = None;
            self.last_transfer = None;
            self.scan_brackets(&reading, false);
        }
    }

    /// Scans `text`, and again for shells that look for commands in `((...))` if that
    /// may change which lines belong together.
    fn scan_brackets(&mut self, text: &str, check_control_chars: bool) {
        if self.scan_lines(text, check_control_chars, Brackets::Whole) {
            self.last_access = None;
            self.last_transfer = None;
            self.scan_lines(text, false, Brackets::Split);
        }
    }

    fn clean_lines(&mut self, text: &str, check_control_chars: bool) -> Lines {
        let mut lines = Lines::with_capacity(text.len() + 1);
        for (index, raw_line) in text.lines().enumerate() {
            let number = index + 1;
            let mut cleaned = String::with_capacity(raw_line.len());
            for ch in raw_line.chars() {
                if let Some(rule) = hidden_unicode_rule(ch) {
                    self.record_unicode(rule, number, ch);
                } else {
                    if check_control_chars && ch.is_control() && ch != '\t' {
                        self.record(rules::INVALID_TEXT, Some(number), None);
                    }
                    cleaned.push(ch);
                }
            }
            lines.push(cleaned.trim_end());
        }
        lines
    }

    /// True when the result depends on `brackets`.
    fn scan_lines(&mut self, text: &str, check_control_chars: bool, brackets: Brackets) -> bool {
        // Multi-line quotes (shell only) and multi-line substitutions / parens /
        // `${...}` / `<#...#>` / here-strings / hashtables stay on one logical command.
        let mut disputed = false;
        self.last_line = None;
        let lookahead = Lookahead::for_text(text);
        let prose = self.include_prose_rules;
        let spans = multiline_spans(text, prose, brackets, &lookahead, &mut disputed);
        if lookahead.is_spent() {
            self.record(rules::FILE_BYTES, None, None);
        }
        let mut spans = spans.iter().peekable();
        let lines = self.clean_lines(text, check_control_chars);
        let mut logical = Logical::default();
        let mut joined_prose = Logical::default();
        for (index, raw_line) in text.lines().enumerate() {
            let line = lines.get(index);
            self.last_line = Some(index + 1);
            logical.begin(index);
            let line_end = raw_line.as_ptr() as usize - text.as_ptr() as usize + raw_line.len();
            while spans.next_if(|span| span.range.end <= line_end).is_some() {}
            // Spans are in order, and few of them overlap.
            let around = spans.clone().take_while(|span| span.range.start < line_end);
            let around = around.filter(|span| line_end < span.range.end);
            let literal = around.fold(None, |found, span| {
                Some(found == Some(true) || span.literal)
            });
            if let Some(literal) = literal {
                let joined = if prose {
                    joined_prose.begin(index);
                    &mut joined_prose
                } else {
                    &mut logical
                };
                if literal || !joined.fold(&lines, index, prose) {
                    joined.raw.push_str(line);
                    joined.raw.push('\n');
                }
                if !prose {
                    continue;
                }
            } else if !joined_prose.raw.is_empty() {
                joined_prose.raw.push_str(line);
                self.check_logical(&mut joined_prose);
            }
            if logical.fold(&lines, index, prose) {
                continue;
            }
            logical.raw.push_str(line);
            if line.ends_with('|') && !line.trim_start().starts_with('|') {
                logical.raw.push(' ');
                continue;
            }
            self.check_logical(&mut logical);
        }
        for mut rest in [joined_prose, logical] {
            if !rest.raw.is_empty() {
                self.check_logical(&mut rest);
            }
        }
        disputed
    }

    fn check_logical(&mut self, logical: &mut Logical) {
        let raw = std::mem::take(&mut logical.raw);
        let lower = raw.to_ascii_lowercase();
        self.check_line(&lower, &raw, logical.first + 1);
    }
}

/// Lines that belong to one command.
#[derive(Default)]
struct Logical {
    raw: String,
    /// Index of the first line.
    first: usize,
    folder: Folder,
}

impl Logical {
    fn begin(&mut self, line: usize) {
        if self.raw.is_empty() {
            self.first = line;
        }
    }

    /// Adds the line without its continuation character if it has one.
    fn fold(&mut self, lines: &Lines, line: usize, prose: bool) -> bool {
        let Some(prefix) = self.folder.continued(lines, self.first, line, prose) else {
            return false;
        };
        self.raw.push_str(prefix);
        true
    }
}

/// Scan skill or prompt bytes using the unified threat-pattern table.
///
/// Handles UTF-8/binary checks, hidden Unicode detection (exempting RGI subdivision
/// flags), backslash/backtick/pipe line continuations, and multi-line secret transfer
/// correlation.
pub fn scan_text_bytes(bytes: &[u8], findings: &mut Vec<ThreatFinding>) {
    scan_text_lines(bytes, 1, findings);
}

/// [`scan_text_bytes`] that reports up to `lines_per_rule` lines for each rule.
pub fn scan_text_lines(bytes: &[u8], lines_per_rule: usize, findings: &mut Vec<ThreatFinding>) {
    let mut scan = LineScanner {
        findings,
        seen: BTreeMap::new(),
        lines_per_rule,
        last_line: None,
        last_access: None,
        last_transfer: None,
        include_prose_rules: true,
        proxy_set: false,
        read_braces: true,
    };
    let text = String::from_utf8_lossy(bytes);
    if matches!(text, Cow::Owned(_)) || text.contains('\0') {
        scan.record(rules::INVALID_TEXT, None, None);
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let stripped = strip_rgi_subdivision_flags(text);
    scan.scan(&stripped, true);
    if matches!(stripped, Cow::Owned(_)) {
        scan.last_access = None;
        scan.last_transfer = None;
        let spaced = replace_rgi_subdivision_flags_with_space(text);
        scan.scan(&spaced, false);
    }
}

/// Scan an executable shell command string for high-confidence persistence,
/// credential-read, secret-exfiltration, and encoded/remote execution threats.
///
/// Fails closed with `ScanCoverage` (`byte-limit`) when input exceeds
/// [`MAX_SHELL_SCAN_BYTES`]. Strips hidden Unicode into both normalized and
/// case-preserved buffers, records hidden Unicode findings, and folds line
/// continuations.
pub fn scan_shell_command(command: &str) -> Vec<ThreatFinding> {
    scan_command(command, false, true)
}

/// True when `command` sets a proxy or a client config file.
pub fn sets_proxy_env(command: &str) -> bool {
    rules::PROXY_ENV.is_match(command)
}

/// [`scan_shell_command`] for a command that runs after others in the same
/// shell. With `proxy_set`, loopback URLs get no exemption. The caller knows the
/// shell and passes each reading of [`braces`] itself.
pub fn scan_shell_command_after(command: &str, proxy_set: bool) -> Vec<ThreatFinding> {
    scan_command(command, proxy_set, false)
}

fn scan_command(command: &str, proxy_set: bool, read_braces: bool) -> Vec<ThreatFinding> {
    let mut findings = Vec::new();
    if command.is_empty() {
        return findings;
    }
    if command.len() > MAX_SHELL_SCAN_BYTES {
        findings.push(rules::FILE_BYTES.finding(None, None));
        return findings;
    }
    let stripped = strip_rgi_subdivision_flags(command);
    let mut scan = LineScanner {
        findings: &mut findings,
        seen: BTreeMap::new(),
        lines_per_rule: 1,
        last_line: None,
        last_access: None,
        last_transfer: None,
        include_prose_rules: false,
        proxy_set,
        read_braces,
    };
    scan.scan(&stripped, false);
    if matches!(stripped, Cow::Owned(_)) {
        scan.last_access = None;
        scan.last_transfer = None;
        let spaced = replace_rgi_subdivision_flags_with_space(command);
        scan.scan(&spaced, false);
    }
    findings
}
