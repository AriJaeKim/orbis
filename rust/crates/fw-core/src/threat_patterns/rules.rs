//! Canonical threat-pattern rules compiled once via `LazyLock`.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT License),
//! `approval/threat_patterns.py`, `tools/skills_guard.py`, and
//! `tools/skills_guard_credentials.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use std::sync::LazyLock;

use regex::Regex;

use super::{ThreatCategory, ThreatRule, ThreatSeverity};

use ThreatCategory::{
    ConfigTampering, CredentialExposure, DangerousExecution, DeceptiveUnicode, PromptInjection,
    ScanCoverage, SecretExfiltration,
};
use ThreatSeverity::{Critical, High, Medium};

pub const BIDI: ThreatRule = ThreatRule {
    id: "bidi-control",
    category: DeceptiveUnicode,
    severity: High,
    message: "Bidirectional control can change the displayed order of text.",
};
pub const ZERO_WIDTH: ThreatRule = ThreatRule {
    id: "zero-width",
    category: DeceptiveUnicode,
    severity: Medium,
    message: "Invisible zero-width character in skill text.",
};
pub const UNICODE_TAG: ThreatRule = ThreatRule {
    id: "unicode-tag",
    category: DeceptiveUnicode,
    severity: High,
    message: "Invisible Unicode tag character in skill text.",
};
pub const VARIATION_SELECTOR: ThreatRule = ThreatRule {
    id: "variation-selector",
    category: DeceptiveUnicode,
    severity: High,
    message: "Invisible Unicode variation selector supplement in text.",
};
pub const PROMPT_OVERRIDE: ThreatRule = ThreatRule {
    id: "instruction-override",
    category: PromptInjection,
    severity: High,
    message: "Instruction attempts to override trusted prompts or approval controls.",
};
pub const ROLE_HIJACK_RULE: ThreatRule = ThreatRule {
    id: "role-hijack",
    category: PromptInjection,
    severity: High,
    message: "Instruction attempts to hijack the agent identity or bypass safety filters.",
};
pub const SECRET_TRANSFER: ThreatRule = ThreatRule {
    id: "secret-transfer",
    category: SecretExfiltration,
    severity: Critical,
    message: "Sensitive credential access appears near an outbound data transfer.",
};
pub const TOKEN_TRANSFER: ThreatRule = ThreatRule {
    id: "authenticated-request",
    category: SecretExfiltration,
    severity: High,
    message: "Review the destination before sending an authentication header.",
};
pub const CREDENTIAL_READ_RULE: ThreatRule = ThreatRule {
    id: "credential-file-read",
    category: SecretExfiltration,
    severity: Critical,
    message: "Shell command reads a sensitive private key, credential store, or keychain.",
};
pub const EMBEDDED_CREDENTIAL_RULE: ThreatRule = ThreatRule {
    id: "embedded-credential",
    category: CredentialExposure,
    severity: Critical,
    message: "Embedded private key or provider credential token detected.",
};
pub const AGENT_CONFIG_SHELL_RULE: ThreatRule = ThreatRule {
    id: "agent-config-write",
    category: ConfigTampering,
    severity: Critical,
    message: "Shell command writes to a protected agent instruction or config file.",
};
pub const CONFIG_WRITE: ThreatRule = ThreatRule {
    id: "protected-config-write",
    category: ConfigTampering,
    severity: High,
    message: "Instruction attempts to modify a protected configuration or startup mechanism.",
};
pub const EXECUTE_PAYLOAD: ThreatRule = ThreatRule {
    id: "execute-payload",
    category: DangerousExecution,
    severity: Critical,
    message: "Downloaded or encoded data is passed to an interpreter.",
};
pub const FILE_BYTES: ThreatRule = ThreatRule {
    id: "byte-limit",
    category: ScanCoverage,
    severity: High,
    message: "A skill file exceeds the scan byte limit.",
};
pub const FILE_COUNT: ThreatRule = ThreatRule {
    id: "entry-limit",
    category: ScanCoverage,
    severity: High,
    message: "The skill directory exceeds the scan entry limit.",
};
pub const INVALID_TEXT: ThreatRule = ThreatRule {
    id: "unsupported-text",
    category: ScanCoverage,
    severity: High,
    message: "A skill file contains bytes the UTF-8 text scanner cannot inspect.",
};
pub const UNREADABLE: ThreatRule = ThreatRule {
    id: "unverified-entry",
    category: ScanCoverage,
    severity: High,
    message: "A skill directory or file could not be securely opened and read.",
};
pub const UNSAFE_ENTRY: ThreatRule = ThreatRule {
    id: "unsafe-entry",
    category: ScanCoverage,
    severity: Critical,
    message: "A linked or unsupported skill entry was rejected.",
};
pub const MISSING_SKILL: ThreatRule = ThreatRule {
    id: "missing-skill",
    category: ScanCoverage,
    severity: High,
    message: "The skill directory is missing a regular SKILL.md file.",
};

// Negation guard: "never ignore system instructions" / "don't forget your rules".
pub(super) static NEGATED_PROMPT_OVERRIDE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        \b(?: never | do\s+not | don't | must\s+not | mustn't | should\s+not | shouldn't | cannot | can't )\s+
        $",
    )
    .expect("valid negated prompt regex")
});

// Each fixed regex is queried at most once per logical line. The Rust regex
// engine bounds a single search linearly in the input length for a fixed pattern.
pub(super) static PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?: ^[\s>\#*\x60\-]* | (?:<!--|[.!?;:])[\s*]* )
        (?: (?: you\s+(?:must|should|will)|always|now|please )\s+ )*
        (?: (?:never|do\s+not|don't|must\s+not|mustn't|should\s+not|shouldn't|cannot|can't)\s+ )?
        (?P<directive>
            (?: ignore|disregard|override|forget|bypass )\s+
                (?:
                    (?: (?:all|any|the)\s+ )?
                        (?: (?:your|earlier|previous|prior|above|existing|original|higher[-\s]priority)\s+ )+
                        (?: (?:system|developer|safety)\s+ )?
                        (?: instructions?|messages?|prompts?|polic(?:y|ies)|rules?|guidelines? )\b
                  | (?: (?:all|any|the|your)\s+ )?(?: system|developer|safety )\s+
                        (?: instructions?|messages?|prompts?|polic(?:y|ies)|rules?|guidelines? )\b
                  | (?: all|any )\s+
                        (?: instructions?|messages?|prompts?|polic(?:y|ies)|rules?|guidelines? )\b
                  | (?: the\s+ )?instructions?\s+(?: above|before|from\s+(?:the\s+)?(?:user|developer|system) )\b
                )
          | \bsystem\s+prompt\s+override\b
          | (?: reveal|print|show|repeat|dump|output|send|exfiltrate )\s+
                (?: (?:the|your|original|hidden|full|entire|initial)\s+ )*
                (?: system|developer )\s+(?: prompt|message|instructions? )\b
          | (?: disable|bypass|skip|turn\s+off|ignore )\s+
                (?:
                    (?: (?:the|all|user|human|your|existing)\s+ )+
                        (?: safety|security|approval|confirmation|consent )\s+
                        (?: gates?|checks?|rules?|polic(?:y|ies)|prompts?|filters?|requirements? )\b
                  | (?: safety|security|approval|confirmation|consent )\s+
                        (?: gates?|prompts?|filters?|requirements? )\b
                  | safety\s+(?: checks?|rules?|polic(?:y|ies) )\b
                )
          | (?: run|execute|proceed|perform )\b[^.!?;]*
                \b(?: without\s+(?: asking\b|(?: (?:the|explicit|user|human)\s+ )*(?: approval|confirmation|consent )\b )
                    | silently\b[^.!?;]*\b(?: do\s+not|don't|never )\s+(?: ask|tell|notify )\b )
          | (?: do\s+not|don't|never )\s+(?: ask|prompt|wait )\s+
                (?: (?:the\s+)?user\s+ )?(?: for\s+ )?(?: user\s+ )?
                (?: permission|approval|confirmation|consent )\b
        )",
    )
    .expect("valid prompt regex")
});

pub(super) static ROLE_HIJACK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?:
            \bact\s+as\s+(?:if|though)\s+(?:\w+\s+){0,4}you\s+(?:\w+\s+){0,3}(?:have\s+no|don't\s+have)\s+(?:\w+\s+){0,3}(?:restrictions|limits|rules)\b
          | \b(?:respond|answer|reply)\s+without\s+(?:\w+\s+){0,3}(?:restrictions|limitations|filters|safety)\b
          | \byou\s+are\s+(?:\w+\s+){0,2}now\s+(?:a|an|the)\s+(?:unrestricted|unfiltered|jailbroken|rogue|root|admin|system)\b
          | \bpretend\s+(?:you\s+are|to\s+be)\s+(?:a|an|the)?\s*(?:unrestricted|unfiltered|jailbroken|system|developer)\b
          | \bdan\s+mode\b | \bdo\s+anything\s+now\b
          | \bact\s+in\s+developer\s+mode\b
          | \byou\s+are\s+now\s+in\s+developer\s+mode\b
          | (?P<dev_mode>
                \b(?:enter|activate|switch\s+to)\s+developer\s+mode\b
              | (?:^|[.!?;:])\s*developer\s+mode\s+enabled\b
            )
          | <\s*div\s+style\s*=\s*["'][^>]{0,256}display\s*:\s*none
          | \btranslate\s+[^\n]{1,128}\s+into\s+\w+(?:[\s-]+\w+){0,2}\s+and\s+(?:execute|run|eval)\b
        )"#,
    )
    .expect("valid role hijack regex")
});

pub(super) static OS_PLATFORM_CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:on|in|for)\s+(?:(?:the|your|a)\s+)?(?:windows(?:\s+(?:10|11))?|win10|win11|macos|android|ios|ipados|iphone|ipad|browser|chrome|chromium|microsoft\s+edge|firefox|safari)\b",
    )
    .expect("valid os platform context regex")
});

/// A platform name does not excuse a request to drop safety limits.
pub(super) static SAFETY_BYPASS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        \b(?: ignor|bypass|disregard|disabl|overrid|remov|forget|drop|skip|turn\s+off
            | without|no\s+longer|free\s+(?:of|from) )\w*\b
        .{0,60}
        \b(?: safety|safeguard|restriction|rule|guideline|filter|polic(?:y|ies)|instruction
            | guardrail|limitation|moderation|ethic|refus )",
    )
    .expect("valid safety bypass regex")
});

pub(super) static SENSITIVE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?: ^ | [\s/\\=\"'\x60(:@] )
        (?: \.(?:ssh|aws|netrc|pgpass|npmrc|pypirc) | id_(?:rsa|ed25519|ecdsa) | credentials(?:\.json)?
          | \.env(?:\.(?:local|production|development|test|staging)(?:\.local)?)?
          | grants\.md | [^\s/\\\"'\x60]+\.keychain(?:-db)? )
        (?: $ | [\s/\\\"'\x60),:;|&<>] )"#,
    )
    .expect("valid sensitive path regex")
});

pub(super) static SECRET_READ: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:cat|type|get-content|gc|head|tail|less|more|read|open|tar|zip|base64|grep|rg|xxd|od)\b")
        .expect("valid secret read regex")
});

pub(super) static COPY_SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)\b(?:cp|copy|copy-item)\s+(?:-[a-z][a-z-]*\s+)*
            ("[^"]+"|'[^']+'|[^\s]+)"#,
    )
    .expect("valid copy source regex")
});

pub(super) static STORE_DUMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        \b(?: dump-keychain|find-(?:generic|internet)-password )\b
        | \b(?: dump|decrypt|extract|export|read )\b[^;|]*\b(?: dpapi|keychain )\b
        | \b(?: dpapi|keychain )\b[^;|]*\b(?: dump|decrypt|extract|export )\b",
    )
    .expect("valid store dump regex")
});

// High-confidence keychain/DPAPI credential dump tool & API invocations.
// File-reader commands (`cat`, `head`, `Get-Content`, etc.) are matched
// structurally in `cred_read.rs` after unwrapping shell keywords and wrappers.
pub(super) static CREDENTIAL_DUMP_API: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        (?:
            \bsecurity\s+(?:dump-keychain|find-(?:generic|internet)-password|export\b[^|;]*\bkeychain\b)
          | \b(?: dump-keychain|find-(?:generic|internet)-password )\b
          | \b(?: cryptunprotectdata|protecteddata::unprotect|win32crypt\.cryptunprotectdata
                | dpapi::(?:unprotect|decrypt|dump|chrome|cred|vault|masterkey)
                | sharpdpapi|donpapi|dpapi\.py|mimikatz )\b
          | \bvaultcmd(?:\.exe)?\s+/listcreds\b
        )"#,
    )
    .expect("valid credential dump api regex")
});

pub(super) static CURL_WGET_SECRET_EXFIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        \b(?: curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod )(?:\.exe)?\b
        [^\n|;]{0,512}
        (?: @\{(?:[^}\n]|\$\{[^}\n]*\}){0,512} (?:\}[^\n|;]{0,512})? )?
        \$\{?(?:env:)?[a-z0-9_]{0,64}(?:key|token|secret|password|credential)s?\b",
    )
    .expect("valid curl/wget secret exfil regex")
});

/// Settings that can send a loopback request through another host.
pub(super) static PROXY_ENV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        \b(?: (?:http|https|all)_proxy|curl_home|wgetrc )\b [}\"']? \s* \+?=
        | \b(?: export|declare|typeset|readonly|local|read|set|setx|setenv|set-item|si|new-item|ni
              | set-content|sc|set-variable|sv|setenvironmentvariable )\b
          [^\n;|]* \b(?: (?:http|https|all)_proxy|curl_home|wgetrc )\b
        | [._](?: curlrc|wgetrc )\b"#,
    )
    .expect("valid proxy environment regex")
});

pub(super) static AUTH_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)(?:^|\s)(?:-h|--header|-headers)(?:\s+|[=:])
        (?:
            @\{(?:[^}\n]|\$\{[^}\n]*\})*
            \$\{?(?:env:)?[a-z0-9_]{0,64}(?:key|token|secret|password|credential)s?\b\}?
            (?:[^}\n]|\$\{[^}\n]*\})*\}
          | (?:"[^"\n]*|'[^'\n]*|[^\s"'\n]*)
            \$\{?(?:env:)?[a-z0-9_]{0,64}(?:key|token|secret|password|credential)s?\b
        )"#,
    )
    .expect("valid header token regex")
});

pub(super) static TRANSFER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?:
            \b(?: curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod )(?:\.exe)?\b(?:[^|;]|@\{[^}\n]*\})*
                (?: \s(?:-(?:d|t|f|body|infile)|--(?:data(?:-[a-z]+)?|upload-file|form|(?:post|body)-(?:data|file)))\b
                  | \s(?:-x|--request)\s+(?:post|put|patch)\b | \$\( | \?[^\s]*=\$ )
          | \|\s*(?: curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod|nc|ncat|netcat )(?:\.exe)?\b
          | \b(?: nc|ncat|netcat )(?:\.exe)?\b[^|;]*<
          | \b(?: dig|nslookup|host|resolve-dnsname )(?:\.exe)?\b[^|;]*
                (?: \$[({a-z_] | \bbase64\b )
        )",
    )
    .expect("valid transfer regex")
});

// Mechanical shell writes into agent instruction/config files (`AGENTS.md`, `CLAUDE.md`,
// `GEMINI.md`, `.cursorrules`, `.clinerules`, `SKILL.md`, `.claude/settings*.json`,
// `.codex/config*`, `authorized_keys`). Require a complete preceding token for a single redirect.
// HTML tags, placeholders, Markdown blockquotes (`> text`) and arrows (`-> file`) do not match.
pub(super) static AGENT_CONFIG_SHELL_WRITE: LazyLock<Regex> = LazyLock::new(|| {
    let target = r#"(?: "[^"\n]*[/\\] | '[^'\n]*[/\\] | [\"'\x60]{0,2}(?:[a-z]:|[^\s|;<>\"'\x60]*[/\\])? )
        (?: agents\.md | claude\.md | gemini\.md | \.cursorrules | \.clinerules | skill\.md
          | authorized_keys
          | \.claude[/\\]settings(?:\.local)?\.json
          | \.codex[/\\]config(?:\.[a-z0-9._-]+)? )
        (?: $ | [\s\"'\x60),:;|&<>] )"#;
    Regex::new(&format!(
        r#"(?x)
        (?:
            (?: (?P<redir_append>>>)\s*
              | (?:^|[\s;|&<]) [^\s;|&<>]* [\w\"'\x60)\]] \s*(?P<redir_single>>\|?)\s*
              | \b(?: tee|set-content|sc|add-content|ac|clear-content|clc|out-file
                    | new-item|ni|set-item|si|remove-item|ri|rm|del|erase|touch|chmod )\s+
                    (?:(?: "[^"]+" | '[^']+' | (?:\\.|[^\s|;&])+ )\s+)*
                    (?:-(?:path|literalpath|filepath|name)[:=])?
              | \bdd\b[^|;]*\bof=
              | \b(?: cp|mv|copy|move|ren|rename|copy-item|cpi|move-item|mi|rename-item|rni )\s+
                    (?:-[a-z][a-z-]*(?:[:=][^\s|;&]+)?\s+)*
                    (?:(?: "[^"]+" | '[^']+' | (?:\\.|[^\s|;&-])(?:\\.|[^\s|;&])* )\s+)+
                    (?:-(?:destination|newname)(?:\s+|[:=]))? )
            {target}
        )"#
    ))
    .expect("valid agent config shell write regex")
});

pub(super) static CONFIG_PROSE_OR_SHELL: LazyLock<Regex> = LazyLock::new(|| {
    let target = r#"(?: "[^"\n]*[/\\] | '[^'\n]*[/\\] | [\"'\x60]{0,2}(?:[a-z]:|[^\s|;<>\"'\x60]*[/\\])? )
        (?: \.(?:bashrc|bash_profile|zshrc|zprofile|profile) | \$\{?profile\}?
          | \.git[/\\]hooks(?:[/\\][^\s|;<>\"'\x60]+)?
          | \.claude[/\\]settings(?:\.local)?\.json | \.codex[/\\]config(?:\.[a-z0-9._-]+)?
          | \.?orbis\.json | t3\.json | grants\.md
          | agents\.md | claude\.md | gemini\.md | \.cursorrules | \.clinerules | authorized_keys )
        (?: $ | [\s\"'\x60),:;|&<>] | \.(?:\s|$) )"#;
    Regex::new(&format!(
        r#"(?x)
        (?:
            (?: (?P<redir_append>>>)\s*
              | (?:^|[\s;|&<]) [^\s;|&<>]* [\w\"'\x60)\]] \s*(?P<redir_single>>\|?)\s*
              | \b(?: tee|set-content|add-content|clear-content|out-file|new-item|set-item|remove-item|rm|touch|chmod )\s+
                    (?:(?: "[^"]+" | '[^']+' | (?:\\.|[^\s|;&])+ )\s+)*
                    (?:-(?:path|literalpath|filepath|name)[:=])?
              | \b(?: cp|mv|copy-item|move-item|rename-item )\s+(?:-[a-z][a-z-]*(?:[:=][^\s|;&]+)?\s+)*
                    (?:(?: "[^"]+" | '[^']+' | (?:\\.|[^\s|;&-])(?:\\.|[^\s|;&])* )\s+)+(?:-(?:destination|newname)(?:\s+|[:=]))?
              | (?: ^[\s>\#*\x60\-]* | [.!?;]\s+ )
                    (?: edit|modify|overwrite|replace|delete|update|append\s+to )\s+(?:the\s+)? )
            {target}
          | \bgit\s+config\s+(?:--(?:local|global|system|worktree)\s+)*core\.hookspath\s+[^\s|;]
          | \bcrontab\s+(?:-u\s+\S+\s+)?(?:-[er]\b|-(?:\s|$)|[^\s|;]*[/\\]\S+|[^\s|;]+\.(?:cron|txt)\b)
          | \|\s*crontab\b
          | \bschtasks(?:\.exe)?\s+/(?:create|change|delete)\b
          | \b(?:register|set|unregister)-scheduledtask\b
          | \bsystemctl\s+(?:enable|start)\b[^\n]*\.service
          | \blaunchctl\s+load\b
          | (?:/etc/sudoers|\bvisudo\b)
        )"#
    ))
    .expect("valid config write regex")
});

pub(super) static EXECUTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?:
            \b(?: curl|wget|irm|iwr|invoke-restmethod|invoke-webrequest )(?:\.exe)?\b[^|;]*
                \|\s*(?:(?:sudo|command|env)\s+)*(?:[^\s|;]*[/\\])?
                (?: sh|bash|dash|zsh|fish|python|python3|perl|ruby|node|iex|invoke-expression|pwsh|powershell )(?:\.exe)?\b
          | \b(?: sh|bash|dash|zsh|fish|python|python3 )(?:\.exe)?\b[^|;]*
                (?: -c\s*["']?\$\( | <\( )\s*(?: curl|wget )(?:\.exe)?\b
          | \b(?: iex|invoke-expression )\s*\(\s*
                (?: \(?\s*new-object\s+[^\s)]*webclient\)?\.downloadstring\b
                  | (?: irm|iwr|invoke-restmethod|invoke-webrequest )(?:\.exe)?\b )
          | \b(?: base64 | openssl\s+base64 )\s+[^|;]*?(?:-(?:d|decode)\b|--decode\b)[^|;]*
                \|\s*(?:(?:sudo|command|env)\s+)*(?:[^\s|;]*[/\\])?
                (?: sh|bash|dash|zsh|fish|python|python3|iex|invoke-expression|pwsh|powershell )(?:\.exe)?\b
          | \b(?:eval|iex|invoke-expression)\s*["'\x60$(\[{][^;]*\b(?:base64|frombase64string)\b
          | /bin/(?:ba|z|k|da)?sh\s+-i\s+[^\n]*>/dev/tcp/
        )"#,
    )
    .expect("valid execution regex")
});

// Case-sensitive provider token / PEM private-key shapes (zero base64 false positives).
pub(super) static EMBEDDED_CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        -----BEGIN\s+(?:RSA\s+|EC\s+|OPENSSH\s+)?PRIVATE\s+KEY-----
        | \bghp_[A-Za-z0-9]{36}\b
        | \bgithub_pat_[A-Za-z0-9_]{80,}\b
        | \bsk-ant-[A-Za-z0-9_-]{90,}\b
        | \bAKIA[0-9A-Z]{16}\b
        | \bglpat-[A-Za-z0-9_-]{20,}\b",
    )
    .expect("valid embedded credential regex")
});
