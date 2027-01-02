// SPDX-License-Identifier: Apache-2.0
//
// Derived from plugins/security-guidance/hooks/patterns.py in
// anthropics/claude-plugins-official, Apache License 2.0.
// Changes: ported to Rust regexes without lookaround, shortened the advice, narrowed some
// matches, and left out torch_unsafe_load and the cryptography rules. See NOTICE.

//! Dangerous-code rules for the write security scan.
use crate::guards::{Checked, Failure};
use fw_core::privacy_bloom::{
    normalize_rel_path, KeyedBloomFilter, PrivacyFilterKey, DEFAULT_FIXTURE_REL_PATH,
    DEFAULT_KEY_REL_PATH, ENV_PRIVACY_BLOOM_FILE, ENV_PRIVACY_FILTER_KEY,
    ENV_PRIVACY_FILTER_KEY_FILE,
};
use regex::Regex;
use std::path::{Path, PathBuf};

/// Longest argument list or line tail read after a match when a rule depends on its arguments.
const MAX_CALL_BYTES: usize = 2048;

const JS: &[&str] = &[
    ".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs", ".mts", ".cts", ".vue", ".svelte",
];
const PYTHON: &[&str] = &[".py", ".pyi", ".ipynb"];
const DOCS: &[&str] = &[".md", ".mdx", ".txt", ".rst", ".json", ".yaml", ".yml"];

#[derive(Clone, Copy)]
enum Files {
    Any,
    Only(&'static [&'static str]),
    Except(&'static [&'static str]),
    Workflows,
}

impl Files {
    fn covers(self, path: &str) -> bool {
        let path = path.replace('\\', "/").to_lowercase();
        let ends = |list: &[&str]| list.iter().any(|ext| path.ends_with(ext));
        match self {
            Files::Any => true,
            Files::Only(list) => ends(list),
            Files::Except(list) => !ends(list),
            Files::Workflows => {
                (path.starts_with(".github/workflows/") || path.contains("/.github/workflows/"))
                    && ends(&[".yml", ".yaml"])
            }
        }
    }
}

#[derive(Clone, Copy)]
enum When {
    Always,
    /// The matched call has an argument like this.
    CallHas(&'static str),
    CallLacks(&'static str),
    /// The rest of the line, from the start of the match, does not look like this.
    RestLacks(&'static str),
    LineLacks(&'static str),
    MatchLacks(&'static str),
}

/// Literals, the regex, and its condition. A match always holds one of the literals,
/// so text without any of them compiles and reads no regex.
struct Check(&'static [&'static str], &'static str, When);

pub struct Rule {
    pub id: &'static str,
    pub advice: &'static str,
    files: Files,
    checks: &'static [Check],
}

fn regex(pattern: &str) -> Checked<Regex> {
    Regex::new(pattern).map_err(|_| Failure::Invalid)
}

/// Comment syntax of the code that a rule is about. `//` divides in Python, and `#` starts
/// a private name in JavaScript, so neither can be read without knowing the language.
#[derive(Clone, Copy, PartialEq)]
enum Comments {
    Hash,
    Slash,
}

/// Length of the comment at the start of `rest`, up to its line break or closing mark.
fn comment(rest: &[u8], comments: Comments) -> Option<usize> {
    if comments == Comments::Slash && rest.starts_with(b"/*") {
        let close = rest[2..].windows(2).position(|pair| pair == b"*/");
        return Some(close.map_or(rest.len(), |at| at + 4));
    }
    let line = match comments {
        Comments::Hash => rest.starts_with(b"#"),
        Comments::Slash => rest.starts_with(b"//"),
    };
    line.then(|| rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len()))
}

/// Text from the last `(` of a match to its closing bracket, within a byte limit.
/// Brackets inside quoted strings and comments do not count.
fn call(text: &str, open: usize, comments: Comments) -> &str {
    let bytes = &text.as_bytes()[open..];
    let limit = bytes.len().min(MAX_CALL_BYTES);
    let mut depth = 0usize;
    // The open quote mark, and whether it is a Python triple quote.
    let mut quote: Option<(u8, bool)> = None;
    let mut i = 0;
    while i < limit {
        let b = bytes[i];
        let triple = bytes[i..].starts_with(&[b; 3]);
        i += 1;
        if let Some((mark, long)) = quote {
            if b == b'\\' {
                i += 1;
            } else if b == mark && (triple || !long) {
                i += if long { 2 } else { 0 };
                quote = None;
            } else if b == b'\n' && mark != b'`' && !long {
                // Not a string after all, such as an apostrophe in a comment.
                quote = None;
            }
            continue;
        }
        // `\/` belongs to a regular expression.
        let escaped = i > 1 && bytes[i - 2] == b'\\';
        if let Some(length) = comment(&bytes[i - 1..limit], comments).filter(|_| !escaped) {
            i += length - 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => {
                let long = triple && b != b'`';
                i += if long { 2 } else { 0 };
                quote = Some((b, long));
            }
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return &text[open..open + i];
                }
            }
            _ => {}
        }
    }
    let mut end = open + limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[open..end]
}

impl Rule {
    /// One-based lines of `text` that this rule matches, in order.
    pub(super) fn lines(&self, path: &str, text: &str) -> Checked<Vec<usize>> {
        let mut lines = Vec::new();
        if !self.files.covers(path) {
            return Ok(lines);
        }
        let comments = match self.files {
            Files::Only(JS) => Comments::Slash,
            _ => Comments::Hash,
        };
        for Check(needs, pattern, when) in self.checks {
            if !needs.iter().any(|literal| text.contains(literal)) {
                continue;
            }
            let pattern = regex(pattern)?;
            let mut hits = pattern.find_iter(text).peekable();
            if hits.peek().is_none() {
                continue;
            }
            let condition = match when {
                When::Always => None,
                When::CallHas(p)
                | When::CallLacks(p)
                | When::RestLacks(p)
                | When::LineLacks(p)
                | When::MatchLacks(p) => Some(regex(p)?),
            };
            let end_of_line =
                |from: usize| text[from..].find('\n').map_or(text.len(), |i| from + i);
            // Bounds of the current line, moved forward so the whole text is read once.
            let (mut line, mut line_start, mut line_end) = (1, 0, end_of_line(0));
            for hit in hits {
                let start = hit.start();
                while start > line_end {
                    line += 1;
                    line_start = line_end + 1;
                    line_end = end_of_line(line_start);
                }
                if lines.last() == Some(&line) {
                    continue;
                }
                let rest = &text[start..line_end];
                let applies = condition.as_ref().is_none_or(|c| match when {
                    When::CallHas(_) => c.is_match(call(text, hit.end() - 1, comments)),
                    When::CallLacks(_) => !c.is_match(call(text, hit.end() - 1, comments)),
                    When::RestLacks(_) => rest.len() > MAX_CALL_BYTES || !c.is_match(rest),
                    When::MatchLacks(_) => !c.is_match(hit.as_str()),
                    _ => !c.is_match(&text[line_start..line_end]),
                });
                if applies {
                    lines.push(line);
                }
            }
        }
        lines.sort_unstable();
        lines.dedup();
        Ok(lines)
    }
}

const PICKLE: &str = "Loading pickled data runs code from it. Use JSON or a schema-checked format for data you do not control.";
const YAML: &str = "This YAML loader can run Python code. Use yaml.safe_load().";
const HTML: &str =
    "Writing HTML can run injected scripts. Use textContent, or clean the value with DOMPurify.";

pub const RULE_COUNT: usize = 24;

#[rustfmt::skip]
pub const RULES: [Rule; RULE_COUNT] = [
    Rule {
        id: "github_actions_workflow",
        advice: "An outsider can control this value. Pass it through env and quote the variable in the script.",
        files: Files::Workflows,
        checks: &[Check(
            &["${{"],
            concat!(
                r"\$\{\{[^}\n]*github\.(?:head_ref\b|event\.",
                r"(?:(?:issue|discussion)\.(?:title|body)|pull_request\.(?:title|body|head\.(?:ref|label|repo\.default_branch))|",
                r"(?:comment|review|review_comment)\.body|",
                r"pages\b[^}\n]*page_name|",
                r"commits\b[^}\n]*(?:message|author\.(?:email|name))|",
                r"head_commit\.(?:message|author\.(?:email|name))|",
                r"client_payload\b))",
            ),
            // An uppercase key is an environment variable, which is the safe way to pass it.
            When::LineLacks(r"^\s*(?:-\s+)?[A-Z_][A-Z0-9_]*\s*:"),
        )],
    },
    Rule {
        id: "child_process_exec",
        advice: "exec() runs a shell, so input can inject commands. Use execFile() or spawn() with an argument array.",
        files: Files::Only(JS),
        checks: &[
            Check(&["exec(", "execSync(", "child_process.exec"], r"(?m)(?:^|[^A-Za-z0-9_.\n])exec\(|\bexecSync\(|\bchild_process\.exec\b", When::Always),
            Check(&["execFile"], r"\bexecFile(?:Sync)?\(", When::CallHas(r#"\bshell\s*:\s*(?:true|["'`])|["'`/\\](?:(?:ba|z|da|k|fi)?sh|cmd|powershell|pwsh)(?:\.exe)?["'`]"#)),
        ],
    },
    Rule {
        id: "new_function_injection",
        advice: "new Function() runs text as code. Use a property lookup or a safe expression parser.",
        files: Files::Only(JS),
        checks: &[Check(&["Function"], r"\bnew\s+Function\b", When::Always)],
    },
    Rule {
        id: "eval_injection",
        advice: "eval() runs text as code. Parse data with JSON.parse() or ast.literal_eval().",
        files: Files::Except(DOCS),
        checks: &[Check(
            &["eval("],
            r"(?m)(?:^|[^A-Za-z0-9_.\n])eval\(",
            // Playwright and Puppeteer $eval(selector, function) takes a function, not text.
            When::RestLacks(r#"^\$eval\(\s*(?:"[^"\\]*"|'[^'\\]*'|`[^`$\\]*`)\s*,\s*(?:async\b\s*)?(?:function\b|\([^()]*\)\s*=>|[\w$]+\s*=>)"#),
        )],
    },
    Rule {
        id: "react_dangerously_set_html",
        advice: HTML,
        files: Files::Only(JS),
        checks: &[Check(&["dangerouslySetInnerHTML"], r"dangerouslySetInnerHTML", When::Always)],
    },
    Rule {
        id: "document_write_xss",
        advice: "document.write() can run injected scripts. Use createElement() and appendChild().",
        files: Files::Only(JS),
        checks: &[Check(&["document.write"], r"\bdocument\.write(?:ln)?\b", When::Always)],
    },
    Rule {
        id: "innerHTML_xss",
        advice: HTML,
        files: Files::Only(JS),
        checks: &[Check(
            &[".innerHTML"],
            r"\.innerHTML\s*\+?=(?:[^=]|$)",
            // A whole string literal, or a plain sanitizer call, puts no outside text in the page.
            When::RestLacks(r#"^\.innerHTML\s*=\s*(?:"[^"\\]*"|'[^'\\]*'|`[^`$\\]*`|DOMPurify\.sanitize\([\w$.\[\]]+\))\s*;?\s*$"#),
        )],
    },
    Rule {
        id: "pickle_deserialization",
        advice: PICKLE,
        files: Files::Only(PYTHON),
        checks: &[Check(&["pickle.", "pkl_load("], r"\b_?pickle\.(?:loads?|Unpickler)\b|\bpkl_load\(", When::Always)],
    },
    Rule {
        id: "os_system_injection",
        advice: "os.system() runs a shell, so input can inject commands. Use subprocess.run() with a list.",
        files: Files::Only(PYTHON),
        checks: &[Check(&["system"], r"\bos\.system\s*\(|\bfrom\s+os\s+import\s+system\b", When::Always)],
    },
    Rule {
        id: "python_subprocess_shell",
        advice: "shell=True lets input inject commands. Pass the arguments as a list without a shell.",
        files: Files::Any,
        checks: &[Check(
            &["subprocess."],
            r"\bsubprocess\.(?:run|call|Popen|check_output|check_call)\(",
            When::CallHas(r"\bshell\s*=\s*True\b"),
        )],
    },
    Rule {
        id: "go_exec_shell_injection",
        advice: "Starting a shell lets input inject commands. Run the program directly with separate arguments.",
        files: Files::Any,
        checks: &[Check(&["exec.Command"], r#"\bexec\.Command(?:Context)?\((?:\s*\w+\s*,)?\s*"(?:/bin/)?(?:ba)?sh""#, When::Always)],
    },
    Rule {
        id: "unsafe_yaml_load",
        advice: YAML,
        files: Files::Any,
        checks: &[Check(&["yaml.load"], r"\byaml\.load\s*\(", When::CallLacks(r"\bC?SafeLoader\b"))],
    },
    Rule {
        id: "node_createcipher_no_iv",
        advice: "createCipher() derives a weak key and has no IV. Use createCipheriv() and createDecipheriv().",
        files: Files::Any,
        checks: &[Check(&["crypto.create"], r"\bcrypto\.create(?:Cipher|Decipher)\b", When::Always)],
    },
    Rule {
        id: "aes_ecb_mode",
        advice: "ECB mode shows patterns in the data. Use AES-256-GCM.",
        files: Files::Any,
        checks: &[Check(&["AES.MODE_ECB", "modes.ECB", "-ecb"], r#"\bAES\.MODE_ECB\b|\bmodes\.ECB\s*\(|["']aes-\d+-ecb["']"#, When::Always)],
    },
    Rule {
        id: "tls_verification_disabled",
        advice: "This turns off certificate checks. Add the certificate authority to the trust store instead.",
        files: Files::Any,
        checks: &[Check(
            &["verify", "rejectUnauthorized", "InsecureSkipVerify", "NODE_TLS_REJECT_UNAUTHORIZED", "_create_unverified_context", "check_hostname"],
            concat!(
                r#"\bverify\s*=\s*False\b|\brejectUnauthorized["']?\s*:\s*false\b|\bInsecureSkipVerify\s*:\s*true\b|"#,
                r#"\bNODE_TLS_REJECT_UNAUTHORIZED["']?\]?\s*[=:]\s*["']?0|\bssl\._create_unverified_context\b|\bcheck_hostname\s*=\s*False\b"#,
            ),
            When::Always,
        )],
    },
    Rule {
        id: "marshal_loads",
        advice: PICKLE,
        files: Files::Any,
        checks: &[Check(&["marshal.load"], r"\bmarshal\.loads?\s*\(", When::Always)],
    },
    Rule {
        id: "shelve_open",
        advice: PICKLE,
        files: Files::Any,
        checks: &[Check(&["shelve.open"], r"\bshelve\.open\s*\(", When::Always)],
    },
    Rule {
        id: "xml_unsafe_parse",
        advice: "This XML parser accepts entity attacks. Use defusedxml.",
        files: Files::Any,
        checks: &[Check(
            &["ElementTree.", "ET.", "minidom.", "xml.sax."],
            r"\b(?:ElementTree|ET)\.(?:parse|fromstring|XML)\s*\(|\bminidom\.(?:parse|parseString)\s*\(|\bxml\.sax\.(?:parse|make_parser)\b",
            When::Always,
        )],
    },
    Rule {
        id: "pickle_variants_load",
        advice: PICKLE,
        files: Files::Any,
        checks: &[Check(&["cPickle.load", "cloudpickle.load", "dill.load"], r"\b(?:cPickle|cloudpickle|dill)\.loads?\s*\(", When::Always)],
    },
    Rule {
        id: "outerHTML_xss",
        advice: HTML,
        files: Files::Only(JS),
        checks: &[Check(&[".outerHTML"], r"\.outerHTML\s*\+?=(?:[^=]|$)", When::Always)],
    },
    Rule {
        id: "insertAdjacentHTML_xss",
        advice: HTML,
        files: Files::Only(JS),
        checks: &[Check(&[".insertAdjacentHTML("], r"\.insertAdjacentHTML\(", When::Always)],
    },
    Rule {
        id: "script_src_without_sri",
        advice: "An outside script has no integrity check. Add integrity and crossorigin attributes.",
        files: Files::Any,
        checks: &[Check(
            &["<script"],
            r#"<script\s[^>]{0,400}\bsrc\s*=\s*["'](?:https?:)?//[^"'>]{1,300}["'][^>]{0,400}>"#,
            When::MatchLacks(r"\bintegrity\s*="),
        )],
    },
    Rule {
        id: "yaml_unsafe_load_variants",
        advice: YAML,
        files: Files::Any,
        checks: &[Check(&["yaml.unsafe_load", ".yaml_unsafe_load"], r"(?:\byaml\.unsafe_load|\.yaml_unsafe_load)\s*\(", When::Always)],
    },
    Rule {
        id: "pickle_wrapper_load",
        advice: PICKLE,
        files: Files::Any,
        checks: &[
            Check(&["joblib.load", ".read_pickle", ".cloudpickle_load"], r"\bjoblib\.load\s*\(|\b(?:pd|pandas)\.read_pickle\s*\(|\.cloudpickle_load\s*\(", When::Always),
            Check(&["np.load", "numpy.load"], r"\b(?:np|numpy)\.load\s*\(", When::CallHas(r"\ballow_pickle\s*=\s*True\b")),
        ],
    },
];

/// Dynamic shell-policy findings share the existing write warning format.
pub(super) const SUPPLY_CHAIN: Rule = Rule {
    id: "unsafe_install_command",
    advice: "Review the lifecycle or hook command before running it. Verify downloads before execution.",
    files: Files::Any,
    checks: &[],
};

/// Static rule metadata for keyed-MAC Bloom privacy findings.
///
/// Kept outside `RULES` (`RULE_COUNT = 24`) so the 24 static SAST rules exposed by
/// `/v1/hooks/write-scan` stay stable while `write_security_scan::scan()` runs this
/// keyed-Bloom DLP check on every write target.
pub(super) const PRIVACY_BLOOM_RULE: Rule = Rule {
    id: "keyed_privacy_bloom",
    advice: "Text matches a keyed local privacy filter entry. Remove private identifiers before writing.",
    files: Files::Any,
    checks: &[],
};

const MAX_FIXTURE_ANCESTOR_HOPS: usize = 8;

pub(super) fn require_bloom_enabled(env_get: &impl Fn(&str) -> Option<String>) -> bool {
    fw_core::privacy_bloom::require_bloom_with(env_get)
}

fn resolve_bloom_fixture_path(
    cwd: Option<&str>,
    env_get: &impl Fn(&str) -> Option<String>,
) -> (Option<PathBuf>, bool, Option<PathBuf>) {
    if let Some(raw) = env_get(ENV_PRIVACY_BLOOM_FILE) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            let repo_root = derive_repo_root_from_fixture(&p);
            return (Some(p), true, repo_root);
        }
    }
    let mut cursor = cwd.map(Path::new);
    for _ in 0..=MAX_FIXTURE_ANCESTOR_HOPS {
        let Some(dir) = cursor else {
            break;
        };
        let candidate = dir.join(DEFAULT_FIXTURE_REL_PATH);
        if candidate.is_file() {
            return (Some(candidate), false, Some(dir.to_path_buf()));
        }
        cursor = dir.parent();
    }
    (None, false, None)
}

fn derive_repo_root_from_fixture(fixture: &Path) -> Option<PathBuf> {
    let norm = fixture.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    norm.ends_with(DEFAULT_FIXTURE_REL_PATH)
        .then(|| fixture.parent()?.parent()?.parent().map(Path::to_path_buf))
        .flatten()
}

fn load_key_with_env(
    env_get: &impl Fn(&str) -> Option<String>,
) -> Result<Option<PrivacyFilterKey>, Failure> {
    if let Some(raw) = env_get(ENV_PRIVACY_FILTER_KEY) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PrivacyFilterKey::parse(trimmed)
                .map(Some)
                .map_err(|_| Failure::Invalid);
        }
    }
    if let Some(path_str) = env_get(ENV_PRIVACY_FILTER_KEY_FILE) {
        let trimmed = path_str.trim();
        if !trimmed.is_empty() {
            return PrivacyFilterKey::from_file(Path::new(trimmed))
                .map(Some)
                .map_err(|_| Failure::Invalid);
        }
    }
    let home = env_get("HOME")
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env_get("USERPROFILE").filter(|v| !v.trim().is_empty()));
    if let Some(home) = home {
        let default_path = PathBuf::from(home).join(DEFAULT_KEY_REL_PATH);
        if default_path.is_file() {
            return PrivacyFilterKey::from_file(&default_path)
                .map(Some)
                .map_err(|_| Failure::Invalid);
        }
    }
    Ok(None)
}

/// Relativize `target_path` against the repo root (or `cwd`) so per-file `allowlist_macs`
/// match real `Write`/`Edit` tool calls carrying absolute paths.
fn relativize_target_path(target_path: &str, cwd: Option<&str>, repo_root: Option<&Path>) -> String {
    let target_norm = super::normalized_path(target_path, cwd);
    let base_candidates = [
        repo_root.and_then(|r| r.to_str()).and_then(|s| super::normalized_path(s, None)),
        cwd.and_then(|s| super::normalized_path(s, None)),
    ];
    if let Some(abs_target) = target_norm.as_deref() {
        let norm_target = abs_target.replace('\\', "/");
        for base in base_candidates.into_iter().flatten() {
            let norm_base = base.replace('\\', "/");
            let trimmed_base = norm_base.trim_end_matches('/');
            if cfg!(windows) {
                let lt = norm_target.to_ascii_lowercase();
                let lb = format!("{}/", trimmed_base.to_ascii_lowercase());
                if lt.starts_with(&lb) {
                    return normalize_rel_path(&norm_target[lb.len()..]);
                }
            } else {
                let prefix = format!("{trimmed_base}/");
                if let Some(rel) = norm_target.strip_prefix(&prefix) {
                    return normalize_rel_path(rel);
                }
            }
        }
    }
    normalize_rel_path(target_path)
}

/// Scan a write target against the configured keyed-MAC Bloom fixture.
/// Fails closed when `FW_PRIVACY_REQUIRE_BLOOM=1`, when `FW_PRIVACY_BLOOM_FILE` is
/// explicitly set and missing/invalid, or when a loaded key/fixture is corrupt or mismatched.
/// Skips cleanly in unrelated repos (no fixture above `cwd`) when neither `FW_PRIVACY_REQUIRE_BLOOM`
/// nor `FW_PRIVACY_BLOOM_FILE` is set.
pub(super) fn scan_target_privacy_bloom_with_env(
    path: &str,
    text: &str,
    cwd: Option<&str>,
    env_get: &impl Fn(&str) -> Option<String>,
) -> Checked<Vec<usize>> {
    let required = require_bloom_enabled(env_get);
    let (fixture, explicit_fixture, repo_root) = resolve_bloom_fixture_path(cwd, env_get);

    if explicit_fixture {
        let Some(ref fixture_path) = fixture else {
            return Err(Failure::Invalid);
        };
        if !fixture_path.is_file() {
            return Err(Failure::Invalid);
        }
    }

    let Some(fixture_path) = fixture else {
        if required {
            return Err(Failure::Invalid);
        }
        return Ok(Vec::new());
    };
    let Some(key) = load_key_with_env(env_get)? else {
        if required {
            return Err(Failure::Invalid);
        }
        return Ok(Vec::new());
    };
    let bloom = KeyedBloomFilter::from_file(&fixture_path).map_err(|_| Failure::Invalid)?;
    bloom
        .validate_for_key(&key, required)
        .map_err(|_| Failure::Invalid)?;
    let rel_path = relativize_target_path(path, cwd, repo_root.as_deref());
    Ok(bloom.matching_lines(&key, text, Some(&rel_path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One sample for each alternative of a check's regex.
    #[rustfmt::skip]
    const SAMPLES: &[(&str, usize, &[&str])] = &[
        ("github_actions_workflow", 0, &["${{ github.head_ref }}", "${{ github.event.issue.title }}"]),
        ("child_process_exec", 0, &["exec(x)", "cp.execSync(x)", "child_process.exec"]),
        ("child_process_exec", 1, &["execFile(x)", "execFileSync(x)"]),
        ("new_function_injection", 0, &["new \n Function(x)"]),
        ("eval_injection", 0, &["eval(x)"]),
        ("react_dangerously_set_html", 0, &["dangerouslySetInnerHTML"]),
        ("document_write_xss", 0, &["document.write(x)", "document.writeln(x)"]),
        ("innerHTML_xss", 0, &[".innerHTML = x", ".innerHTML+=x"]),
        ("pickle_deserialization", 0, &["pickle.load(f)", "_pickle.loads(x)", "pickle.Unpickler(f)", "pkl_load(f)"]),
        ("os_system_injection", 0, &["os.system (x)", "from  os  import  system"]),
        ("python_subprocess_shell", 0, &["subprocess.run(", "subprocess.call(", "subprocess.Popen(", "subprocess.check_output(", "subprocess.check_call("]),
        ("go_exec_shell_injection", 0, &[r#"exec.Command("sh""#, r#"exec.CommandContext(ctx, "/bin/bash""#]),
        ("unsafe_yaml_load", 0, &["yaml.load (f)"]),
        ("node_createcipher_no_iv", 0, &["crypto.createCipher(", "crypto.createDecipher("]),
        ("aes_ecb_mode", 0, &["AES.MODE_ECB", "modes.ECB ()", "'aes-256-ecb'"]),
        ("tls_verification_disabled", 0, &[
            "verify = False", r#""rejectUnauthorized": false"#, "InsecureSkipVerify: true",
            "env['NODE_TLS_REJECT_UNAUTHORIZED']='0'", "ssl._create_unverified_context",
            "check_hostname = False",
        ]),
        ("marshal_loads", 0, &["marshal.load(f)", "marshal.loads(x)"]),
        ("shelve_open", 0, &["shelve.open(p)"]),
        ("xml_unsafe_parse", 0, &[
            "ElementTree.parse(p)", "ET.fromstring(x)", "ET.XML(x)", "minidom.parseString(x)",
            "xml.sax.parse", "xml.sax.make_parser",
        ]),
        ("pickle_variants_load", 0, &["cPickle.load(f)", "cloudpickle.loads(x)", "dill.load(f)"]),
        ("outerHTML_xss", 0, &[".outerHTML = x"]),
        ("insertAdjacentHTML_xss", 0, &[".insertAdjacentHTML("]),
        ("script_src_without_sri", 0, &[r#"<script defer src="//cdn.example/x.js">"#]),
        ("yaml_unsafe_load_variants", 0, &["yaml.unsafe_load(f)", "x.yaml_unsafe_load(f)"]),
        ("pickle_wrapper_load", 0, &["joblib.load(f)", "pd.read_pickle(p)", "pandas.read_pickle(p)", "x.cloudpickle_load(f)"]),
        ("pickle_wrapper_load", 1, &["np.load(f)", "numpy.load(f)"]),
    ];

    #[test]
    fn every_static_regex_compiles_and_no_literal_hides_a_match() {
        let mut checks = 0;
        for rule in &RULES {
            for (index, Check(needs, pattern, when)) in rule.checks.iter().enumerate() {
                checks += 1;
                // The literals are exact, so a case-insensitive pattern would need other ones.
                assert!(!pattern.contains("(?i"), "{}", rule.id);
                let compiled = regex(pattern).ok().unwrap();
                match when {
                    When::Always => {}
                    When::CallHas(p)
                    | When::CallLacks(p)
                    | When::RestLacks(p)
                    | When::LineLacks(p)
                    | When::MatchLacks(p) => assert!(regex(p).is_ok(), "{}", rule.id),
                }
                let (_, _, samples) = SAMPLES
                    .iter()
                    .find(|(id, at, _)| *id == rule.id && *at == index)
                    .unwrap();
                for sample in *samples {
                    let found = compiled.find(sample).unwrap().as_str();
                    assert!(needs.iter().any(|n| found.contains(n)), "{sample}");
                }
                for needle in *needs {
                    assert!(samples.iter().any(|s| s.contains(needle)), "{needle}");
                }
            }
        }
        assert_eq!(checks, SAMPLES.len());
    }
}
